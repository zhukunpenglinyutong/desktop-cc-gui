import "./timeline-test-harness";
import { useFilesStore } from "@/features/files/store";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { formatDuration } from "./format-duration";
import * as clipboard from "@/lib/clipboard";
import { TimelineTail } from "./TimelineTail";
import { usageBreakdown } from "./usage-breakdown";
import { MessageRow, MessageTimeline, resolveForkAnchors } from "./MessageTimeline";
import { buildBotBlock } from "./agent-block";
import { useChatStore } from "../store";
import { useBotStore } from "@/features/bots/bot-store";
import type { BotConfig, Message } from "@/lib/ipc";
import { applyStreamParts, EMPTY_SESSION, runRouting, settleLiveRows, untrackRun } from "../store/stream";
import { handleEngineEvents, settledRuns } from "../store/engine-events";

describe("formatDuration", () => {
  it("returns null for null, undefined, 0, or negative values", () => {
    expect(formatDuration(null)).toBeNull();
    expect(formatDuration(undefined)).toBeNull();
    expect(formatDuration(0)).toBeNull();
    expect(formatDuration(-100)).toBeNull();
  });

  it("formats seconds under 60 with 1 decimal place", () => {
    expect(formatDuration(500)).toBe("0.5s");
    expect(formatDuration(12340)).toBe("12.3s");
    expect(formatDuration(59900)).toBe("59.9s");
  });

  it("formats minutes and seconds for values >= 60s and < 1h", () => {
    expect(formatDuration(60000)).toBe("1m");
    expect(formatDuration(84000)).toBe("1m24s");
    expect(formatDuration(125000)).toBe("2m5s");
  });

  it("formats hours and minutes for values >= 1h", () => {
    expect(formatDuration(3600000)).toBe("1h");
    expect(formatDuration(3720000)).toBe("1h2m");
    expect(formatDuration(7380000)).toBe("2h3m");
  });
});

describe("user bubble copy affordance", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  function userMessage(text: string): Message {
    return { seq: 1, role: "user", text, ts: null };
  }

  it("opens a quoted file range from a historical user message", async () => {
    const openFile = vi.spyOn(useFilesStore.getState(), "openFile").mockResolvedValue(undefined);
    try {
      await act(async () => {
        root.render(<MessageRow message={userMessage("./src/有 空格.ts#L2-L4\n> selected code")} workspacePath="/ws" turnFinal />);
      });
      const link = Array.from(container.querySelectorAll("button"))
        .find((button) => button.textContent === "./src/有 空格.ts#L2-L4");
      expect(link).toBeDefined();
      await act(async () => link!.click());
      expect(openFile).toHaveBeenCalledWith("/ws/src/有 空格.ts", { from: 2, to: 4 });
      expect(container.textContent).toContain("> selected code");
    } finally {
      openFile.mockRestore();
    }
  });

  it("renders the copy button as a footer after the bubble, not at its left edge", async () => {
    await act(async () => {
      root.render(
        <MessageRow message={userMessage("hello")} workspacePath="/ws" turnFinal />,
      );
    });
    // The user row's only button is the copy affordance (short text does not
    // trigger CollapsibleMessage's expand toggle). aria-label is localized,
    // so don't match on its value.
    const button = container.querySelector<HTMLButtonElement>("button");
    expect(button).not.toBeNull();
    expect(button!.getAttribute("aria-label")).toBeTruthy();
    const bubble = container.querySelector<HTMLDivElement>(".bg-bubble-user");
    expect(bubble).not.toBeNull();
    // Footer placement: the button follows the bubble in document order and
    // is not nested inside it (the old layout sat it in a left side-slot).
    expect(bubble!.compareDocumentPosition(button!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(bubble!.contains(button)).toBe(false);
  });

  it("reveals the user bubble copy button on hover and on keyboard focus", async () => {
    await act(async () => {
      root.render(
        <MessageRow message={userMessage("hello")} workspacePath="/ws" turnFinal />,
      );
    });
    const button = container.querySelector<HTMLButtonElement>("button")!;
    // 用户气泡刻意**不常驻**操作行：hover 才显形，`focus-visible` 一并点亮，
    // 键盘 Tab 到时看得见。分叉入口不在这一侧（只出现在助手回复下方）。
    expect(button.className).toContain("opacity-0");
    expect(button.className).toContain("group-hover:opacity-100");
    expect(button.className).toContain("focus-visible:opacity-100");
    // 焦点环只走 focus-visible（ui-ux-spec §3）。
    expect(button.className).toContain("focus-visible:ring-2");
  });

  it("keeps long unbroken user content inside the conversation width", async () => {
    await act(async () => {
      root.render(
        <MessageRow message={userMessage("x".repeat(2_000))} workspacePath="/ws" turnFinal />,
      );
    });
    const bubble = container.querySelector<HTMLDivElement>(".bg-bubble-user")!;
    expect(bubble.className).toContain("w-fit");
    expect(bubble.className).toContain("max-w-[72%]");
    expect(bubble.className).toContain("max-md:max-w-[85%]");
    expect(bubble.className).toContain("[overflow-wrap:anywhere]");
    expect(bubble.parentElement?.className).toContain("min-w-0");
    expect(bubble.parentElement?.className).toContain("w-full");
    expect(bubble.firstElementChild?.className).toContain("max-w-full");
  });

  it("omits the button for a whitespace-only message", async () => {
    await act(async () => {
      root.render(
        <MessageRow message={userMessage("   ")} workspacePath="/ws" turnFinal />,
      );
    });
    expect(container.querySelector("button")).toBeNull();
  });

  /// The readout is the first thing that shows a huge prompt side (cache-heavy
  /// turns run into the millions), and it used to stop at "k": 1.5M tokens
  /// rendered as "1503.9k". It shares `formatTokens` now, so the unit rolls.
  it("rolls the per-message token readout past k into M", async () => {
    const heavy: Message = {
      seq: 2,
      role: "assistant",
      text: "done",
      ts: null,
      usage: { input: 1_503_900, output: 2_200 },
    };
    await act(async () => {
      root.render(<MessageRow message={heavy} workspacePath="/ws" turnFinal />);
    });
    const shown = container.textContent ?? "";
    expect(shown).toContain("↑1.5M");
    expect(shown).toContain("↓2.2k");
  });
});

/** design §4.3.1：**助手回复**的操作区里复制常驻、分叉悬停 / 获焦才显形，
 *  元信息默认走 hover（可在设置中切为常驻）；分支图标用 GitFork 而不是 GitBranch（状态栏 git 切换器
 *  已占用后者）。用户气泡不常驻、也没有分叉入口（见 user bubble copy affordance）。 */
describe("assistant message actions", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    useChatStore.setState({ alwaysShowReplyDetails: false });
  });

  const reply: Message = { seq: 2, role: "assistant", text: "答案", ts: null };

  it.each([true, false])("copies one intact interleaved Markdown document (separate flushes: %s)", async separate => {
    const chunks = [
      { kind: "delta", runId: "A", text: "**你好" },
      { kind: "delta", runId: "B", text: "answer B" },
      { kind: "delta", runId: "A", text: "🙂**" },
    ] as const;
    const messages = settleLiveRows(separate
      ? chunks.reduce<Message[]>((rows, part) => applyStreamParts(rows, [part], null), [])
      : applyStreamParts([], [...chunks], null));
    const copy = vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
    try {
      await act(async () => root.render(
        <MessageTimeline session={{ ...EMPTY_SESSION, messages }} streaming={false} onLoadEarlier={() => {}} workspacePath="/ws" />,
      ));
      const buttons = container.querySelectorAll<HTMLButtonElement>(".message-copy-btn");
      expect(buttons).toHaveLength(2);
      expect(container.querySelector("strong")?.textContent).toBe("你好🙂");
      await act(async () => buttons[0].click());
      expect(copy).toHaveBeenCalledExactlyOnceWith("**你好🙂**");
    } finally {
      copy.mockRestore();
    }
  });

  it("shows only this turn's spend in the tail while keeping the occupancy gauge", async () => {
    const usage = { input_tokens: 100, output_tokens: 20, model_context_window: 1000 };
    const render = (turnUsage: unknown) => act(async () => root.render(
      <TimelineTail session={{ ...EMPTY_SESSION, streaming: true, usage, turnUsage }}
        items={[]} activeSessionKey={null} visible />,
    ));
    await render({ input_tokens: 80, output_tokens: 10 });
    expect(container.textContent).toContain("↑80 ↓10");
    await render({ input_tokens: 0, output_tokens: 0 });
    expect(container.textContent).toContain("↑0 ↓0");
    await render(null);
    expect(container.textContent).not.toMatch(/[↑↓]/);
    expect(usageBreakdown(usage, 1000)?.pct).toBe(12);
  });

  it("renders a confirmed zero cache hit and hides missing or contradictory history readings", async () => {
    for (const [usage, expected] of [
      [{ input_tokens: 100, cached_input_tokens: 0 }, true],
      [{ input_tokens: 100 }, false],
      [{ input_tokens: 0, cached_input_tokens: 40 }, false],
    ] as const) {
      await act(async () => root.render(
        <MessageRow message={{ ...reply, usage: { ...usage, output_tokens: 20 } }} workspacePath="/ws" turnFinal />,
      ));
      expect(container.textContent).toContain("↓20");
      if (expected) expect(container.textContent).toContain("缓存 0% · 0");
      else expect(container.textContent).not.toContain("缓存");
    }
  });

  it("shows per-turn generation speed and cache hit metrics in the reply footer", async () => {
    await act(async () => {
      root.render(
        <MessageRow
          message={{
            ...reply,
            usage: { input_tokens: 400, output_tokens: 300, cache_read_input_tokens: 600 },
            generationMs: 1500,
            cacheReadReported: true,
          }}
          workspacePath="/ws"
          turnFinal
        />,
      );
    });
    expect(container.textContent).toContain("生成 200 tok/s");
    expect(container.textContent).toContain("缓存 60% · 600");
  });

  it("keeps a settled historical reply's metrics visible when the next turn starts", async () => {
    await act(async () => {
      root.render(
        <MessageRow
          message={{
            ...reply,
            // A prior live marker can remain on a historical row while the
            // session is already streaming a later turn.
            live: true,
            usage: { input_tokens: 400, output_tokens: 300, cache_read_input_tokens: 600 },
            generationMs: 1500,
            cacheReadReported: true,
          }}
          workspacePath="/ws"
          turnFinal
          turnLive
          turnStartSeq={3}
        />,
      );
    });
    expect(container.textContent).toContain("生成 200 tok/s");
    expect(container.textContent).toContain("缓存 60% · 600");
  });

  it("hides metrics for the unsettled reply in the current turn", async () => {
    await act(async () => {
      root.render(
        <MessageRow
          message={{
            ...reply,
            usage: { input_tokens: 400, output_tokens: 300, cache_read_input_tokens: 600 },
            generationMs: 1500,
            cacheReadReported: true,
          }}
          workspacePath="/ws"
          turnFinal
          turnLive
          turnStartSeq={2}
        />,
      );
    });
    expect(container.textContent).not.toContain("生成 200 tok/s");
    expect(container.textContent).not.toContain("缓存 60% · 600");
  });

  it("omits an epoch outside the Date range without losing valid metrics", async () => {
    await act(async () => {
      root.render(<MessageRow message={{
        ...reply, ts: "9223372036854775807", usage: { output_tokens: 30 }, generationMs: 300,
      }} workspacePath="/ws" turnFinal />);
    });
    expect(container.textContent).toContain("100 tok/s");
    expect(container.textContent).not.toMatch(/NaN|Infinity/);
  });

  it("keeps a long provider/model identifier wrap-safe alongside both badges", async () => {
    const model = "tenant/" + "x".repeat(180);
    await act(async () => {
      root.render(<MessageRow message={{
        ...reply, model, generationMs: 300,
        usage: { input_tokens: 100, cache_read_input_tokens: 100, output_tokens: 30 },
      }} workspacePath="/ws" turnFinal />);
    });
    const footer = container.querySelector('[class*="overflow-wrap:anywhere"]');
    expect(footer?.classList.contains("max-w-full")).toBe(true);
    expect(footer?.textContent).toContain("↑200 ↓30");
    expect(footer?.textContent).toContain("100 tok/s");
    expect(footer?.textContent).toContain("50%");
    expect(footer?.textContent).toContain("x".repeat(180));
  });

  it("hides unsupported metrics instead of presenting fabricated zeros", async () => {
    await act(async () => {
      root.render(
        <MessageRow
          message={{ ...reply, usage: { input_tokens: 400, output_tokens: 300 }, cacheReadReported: false }}
          workspacePath="/ws"
          turnFinal
        />,
      );
    });
    expect(container.textContent).not.toContain("tok/s");
    expect(container.textContent).not.toContain("缓存");
  });

  it.each([false, true])("keeps observed tool pauses separate from history (history=%s)", async (history) => {
    const key = "codex/observer";
    // Terminal tombstones outlive routing cleanup; each case is a distinct run.
    const event = { engine: "codex", sessionId: "observer", runId: `remote-turn-${history}` };
    const previous = useChatStore.getState();
    const messages = history ? [
      { seq: 1, role: "user", text: "问题", ts: null },
      { ...reply, model: "old-model" },
    ] : [];
    const deps = {
      set: useChatStore.setState, get: useChatStore.getState,
      drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
    };
    const render = async (streaming = true) => {
      const session = deps.get().bySession[key];
      expect(session.streaming).toBe(streaming);
      await act(async () => root.render(
        <MessageTimeline session={session} streaming={streaming} onLoadEarlier={() => {}} workspacePath="/ws" />,
      ));
      return [...container.querySelectorAll(".group.flex.flex-col.text-left")];
    };
    try {
      useChatStore.setState({
        bySession: { [key]: { ...EMPTY_SESSION, messages, activeModel: "new-model" } },
        alwaysShowReplyDetails: true,
      });
      handleEngineEvents([{ ...event, seq: 1, kind: "message", data: { role: "tool", text: "Read" } }], deps);
      if (history) expect((await render())[0].textContent).toContain("old-model");
      handleEngineEvents([
        { ...event, seq: 2, kind: "delta", data: "查看日志🙂" },
        { ...event, seq: 3, kind: "message", data: { role: "tool", text: "Read" } },
      ], deps);
      const rows = await render();
      expect(rows).toHaveLength(history ? 2 : 1);
      if (history) expect(rows[0].textContent).toContain("old-model");
      const current = rows.at(-1)!;
      expect(current.textContent).toContain("查看日志🙂");
      expect(current.textContent).not.toContain("new-model");
      expect(current.querySelector(".message-copy-btn")).toHaveProperty("disabled", true);
      expect(current.querySelector(".message-fork-btn")).toBeNull();
      handleEngineEvents([
        { ...event, seq: 4, kind: "message", data: { role: "assistant", text: "查完了" } },
        { ...event, seq: 5, kind: "done", data: { usage: null } },
      ], deps);
      const completed = await render(false);
      expect(completed.at(-2)?.textContent).not.toContain("new-model");
      expect(completed.at(-1)?.textContent).toContain("new-model");
      if (history) expect(completed[0].textContent).toContain("old-model");
      handleEngineEvents([
        { ...event, seq: 6, kind: "turn_resumed", data: null },
        { ...event, seq: 7, kind: "message", data: { role: "assistant", text: "再检查" } },
      ], deps);
      const resumed = await render();
      expect(resumed.at(-2)?.textContent).toContain("new-model");
      expect(resumed.at(-1)?.textContent).not.toContain("new-model");
    } finally {
      settledRuns.delete(event.runId);
      runRouting.delete(event.runId);
      untrackRun(event.runId);
      act(() => useChatStore.setState(previous));
    }
  });

  it("keeps copy visible and offers a fork entry that is not GitBranch", async () => {
    await act(async () => {
      root.render(
        <MessageRow
          message={reply}
          workspacePath="/ws"
          turnFinal
          forkAnchor={resolveForkAnchors([{ seq: 1, role: "user", text: "问题", ts: null }, reply]).get(reply) ?? null}
        />,
      );
    });
    // 按稳定的 class 钩子选，不按 i18n 之后的 aria-label 文案（切语言就变）。
    const copy = container.querySelector<HTMLButtonElement>(".message-copy-btn");
    expect(copy).not.toBeNull();
    expect(copy!.className).not.toContain("opacity-0");
    const fork = container.querySelector<HTMLButtonElement>(".message-fork-btn");
    expect(fork).not.toBeNull();
    // 分叉不常驻：悬停消息或键盘 Tab 到按钮才显形（复制仍然常驻）。
    expect(fork!.className).toContain("opacity-0");
    expect(fork!.className).toContain("group-hover:opacity-100");
    expect(fork!.className).toContain("focus-visible:opacity-100");
    // GitFork 是「两上节点 + 汇合线 + 一下节点」；GitBranch 是一条竖线 + 弧线。
    // 断言靠在场的那条 GitFork 专属路径上，避免两个图标被换用而测试察觉不到。
    expect(fork!.querySelector('path[d="M12 12v3"]')).not.toBeNull();
    expect(fork!.querySelector("line")).toBeNull();
  });

  it("keeps history actions usable while only the current turn streams", async () => {
    // 真机反馈：回复途中，**历史轮**的复制/分叉也被一起禁用了（`turnLive` 是会话级
    // 标志）。正确语义是只有「当前正在输出的这一轮」不可操作。
    const renderRow = async (seq: number) => {
      await act(async () => {
        root.render(
          <MessageRow
            message={{ ...reply, seq }}
            workspacePath="/ws"
            turnFinal={false}
            turnLive
            turnStartSeq={5}
            forkAnchor={{ text: "问题", seq: 1, tail: 0 }}
          />,
        );
      });
      return container.querySelector<HTMLButtonElement>(".message-copy-btn")!;
    };

    // 历史轮（seq < 当前轮起点）：可用。
    expect((await renderRow(2)).disabled).toBe(false);
    // 当前轮（seq ≥ 起点）：禁用。
    expect((await renderRow(7)).disabled).toBe(true);
  });

  it("disables copy and fork together while the turn streams", async () => {
    // 规范（ui-ux-spec §3）：流式期间「复制 + 分叉」一起禁用。复制单独漏掉的话，
    // 回复还在增长时点复制只能拿到半句话，而且会立刻显示「已复制」——
    // 一个明确的成功反馈配上不完整的内容。
    await act(async () => {
      root.render(
        <MessageRow
          message={{ ...reply, live: true }}
          workspacePath="/ws"
          turnFinal={false}
          forkAnchor={{ text: "问题", seq: 1, tail: 0 }}
        />,
      );
    });
    const copy = container.querySelector<HTMLButtonElement>(".message-copy-btn");
    expect(copy).not.toBeNull();
    expect(copy!.disabled).toBe(true);
    expect(copy!.className).toContain("disabled:cursor-not-allowed");
    // 分叉按钮的流式禁用由 `fork entry through the real row build` 里的
    // 「keeps the entry present but disabled while the turn streams」覆盖；
    // 这里不重复断言，避免受本用例未激活会话（engine 原因优先于 live）影响。
  });

  it("hides the fork entry when the turn's user message is not loaded", async () => {
    // 只有助手行、没有本轮提问：宁可不给入口，也不猜分叉位置。
    await act(async () => {
      root.render(
        <MessageRow message={reply} workspacePath="/ws" turnFinal forkAnchor={resolveForkAnchors([reply]).get(reply) ?? null} />,
      );
    });
    expect(container.querySelector(".message-fork-btn")).toBeNull();
    expect(container.querySelector(".message-copy-btn")).not.toBeNull();
  });

  it("shows the meta readout only on a turn-final reply", async () => {
    await act(async () => {
      root.render(
        <MessageRow
          message={{ ...reply, ts: "2026-10-21T12:00:00.000Z" }}
          workspacePath="/ws"
          turnFinal={false}
          forkAnchor={{ text: "问题", seq: 1, tail: 0 }}
        />,
      );
    });
    // 未定稿的行仍给操作入口（按钮常驻），但不给元信息（时间/用量/模型）。
    expect(container.querySelector(".message-copy-btn")).not.toBeNull();
    expect(container.textContent ?? "").not.toContain("·");
  });

  it("reveals the meta readout on hover by default and keeps it visible when alwaysShowMeta is on", async () => {
    const settled: Message = {
      ...reply,
      ts: "2026-10-21T12:00:00.000Z",
      model: "gemini-4-neon",
      effort: "high",
    };
    const findMeta = () =>
      Array.from(container.querySelectorAll("span")).find((s) =>
        (s.textContent ?? "").includes("gemini-4-neon"),
      );

    await act(async () => {
      root.render(
        <MessageRow message={settled} workspacePath="/ws" turnFinal forkAnchor={null} />,
      );
    });
    const hoverMeta = findMeta();
    expect(hoverMeta).toBeDefined();
    expect(hoverMeta!.className).toContain("opacity-0");
    expect(hoverMeta!.className).toContain("group-hover:opacity-100");

    await act(async () => {
      root.render(
        <MessageRow
          message={settled}
          workspacePath="/ws"
          turnFinal
          alwaysShowMeta
          forkAnchor={null}
        />,
      );
    });
    const pinnedMeta = findMeta();
    expect(pinnedMeta).toBeDefined();
    expect(pinnedMeta!.className).not.toContain("opacity-0");
  });

  it("keeps a completed turn's meta visible while a follow-up turn streams", async () => {
    useChatStore.setState({ alwaysShowReplyDetails: true });
    const renderTimeline = async (messages: Message[], streaming: boolean) => {
      await act(async () => {
        root.render(
          <MessageTimeline
            session={{ ...EMPTY_SESSION, messages, streaming }}
            streaming={streaming}
            onLoadEarlier={() => {}}
            workspacePath="/ws"
          />,
        );
      });
    };
    // 在对应助手消息的 `.group` 行内查找 MessageMeta，避免命中尾部 AgentThinking
    // 状态行里的实时模型标签。
    const findRowMeta = (replyText: string, model: string) => {
      const row = Array.from(container.querySelectorAll<HTMLElement>(".group")).find((el) =>
        (el.textContent ?? "").includes(replyText),
      );
      expect(row).toBeDefined();
      return Array.from(row!.querySelectorAll("span")).find((s) =>
        (s.textContent ?? "").includes(model),
      );
    };

    const turn1: Message[] = [
      { seq: 1, role: "user", text: "第一句", ts: null },
      {
        seq: 2,
        role: "assistant",
        text: "第一条回复",
        ts: "2026-10-21T12:00:00.000Z",
        model: "model-turn-1",
      },
    ];

    // 第二句开始流式生成：第一条已完成回复的明细必须留着，正在生成的第二条先不显示。
    await renderTimeline(
      [
        ...turn1,
        { seq: 3, role: "user", text: "第二句", ts: null },
        {
          seq: 4,
          role: "assistant",
          text: "正在写第二条…",
          ts: "2026-10-21T12:01:00.000Z",
          model: "model-turn-2",
          live: true,
        },
      ],
      true,
    );
    const firstDuringStream = findRowMeta("第一条回复", "model-turn-1");
    expect(firstDuringStream).toBeDefined();
    expect(firstDuringStream!.className).not.toContain("opacity-0");
    expect(findRowMeta("正在写第二条…", "model-turn-2")).toBeUndefined();

    // 第二条刚输出一段、本轮仍在继续（live=false 但 streaming=true）时同样只留第一条。
    await renderTimeline(
      [
        ...turn1,
        { seq: 3, role: "user", text: "第二句", ts: null },
        {
          seq: 4,
          role: "assistant",
          text: "先看下日志",
          ts: "2026-10-21T12:01:00.000Z",
          model: "model-turn-2",
        },
      ],
      true,
    );
    expect(findRowMeta("第一条回复", "model-turn-1")).toBeDefined();
    expect(findRowMeta("先看下日志", "model-turn-2")).toBeUndefined();

    // 第二条写完：两条回复的明细都常驻显示。
    await renderTimeline(
      [
        ...turn1,
        { seq: 3, role: "user", text: "第二句", ts: null },
        {
          seq: 4,
          role: "assistant",
          text: "第二条完成",
          ts: "2026-10-21T12:01:30.000Z",
          model: "model-turn-2",
        },
      ],
      false,
    );
    expect(findRowMeta("第一条回复", "model-turn-1")!.className).not.toContain("opacity-0");
    expect(findRowMeta("第二条完成", "model-turn-2")!.className).not.toContain("opacity-0");

    // 切回默认关闭：已挂载的时间线即时切回 hover 显形。
    await act(async () => useChatStore.setState({ alwaysShowReplyDetails: false }));
    expect(findRowMeta("第一条回复", "model-turn-1")!.className).toContain("opacity-0");
    expect(findRowMeta("第二条完成", "model-turn-2")!.className).toContain("opacity-0");
  });
});

describe("user bubble agent badge", () => {
  let container: HTMLDivElement;
  let root: Root;
  const realGetContext = HTMLCanvasElement.prototype.getContext;

  beforeEach(() => {
    // jsdom has no 2D context. The engine skips its loop when getContext
    // returns null, but jsdom would also log the missing implementation.
    HTMLCanvasElement.prototype.getContext = (() =>
      null) as typeof HTMLCanvasElement.prototype.getContext;
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    HTMLCanvasElement.prototype.getContext = realGetContext;
    useBotStore.setState({ bots: [], builtInAgents: [], builtInDivisions: [], loaded: false });
  });

  function bot(overrides: Partial<BotConfig> = {}): BotConfig {
    return {
      id: "bot-1",
      slug: "reviewer",
      name: "CCGUI PR审查工程师",
      title: null,
      description: null,
      avatar: { type: "generated", foldShape: "shield", eyes: "angry", hue: 0, saturation: 78 },
      soul: "",
      instructions: "",
      capabilities: { skills: [], tools: [], mcpServers: [] },
      runtime: { kind: "direct", model: null, cwd: null, extraArgs: [], permissionMode: "ask" },
      memory: {
        enabled: true,
        writeApproval: false,
        memoryCharLimit: 2200,
        reviewEnabled: true,
        reviewEveryNTurns: 5,
      },
      source: "custom",
      builtinId: null,
      pinned: false,
      hidden: false,
      schemaVersion: 1,
      createdAt: 0,
      updatedAt: 0,
      ...overrides,
    };
  }

  /** A committed user turn: the bare prompt followed by the frozen block
   *  sendPrompt appends. */
  function messageWithBlock(input: { name?: string; icon?: string; botId?: string }): Message {
    return {
      seq: 1,
      role: "user",
      text: `https://github.com/zhukunpenglinyutong/jetbrains-cc-gui/pull/1895\n\n${buildBotBlock({
        name: input.name ?? "CCGUI PR审查工程师",
        icon: input.icon ?? "",
        botId: input.botId ?? "bot-1",
        body: "你是评审工程师。",
      })}`,
      ts: null,
    };
  }

  async function renderBadge(message: Message) {
    await act(async () => {
      root.render(<MessageRow message={message} workspacePath="/ws" turnFinal />);
    });
    return container.querySelector<HTMLElement>(".text-caption-1-regular");
  }

  it("renders the bot's paper avatar next to the frozen name", async () => {
    useBotStore.setState({ bots: [bot()], loaded: true });
    const badge = await renderBadge(messageWithBlock({}));
    expect(badge?.textContent).toContain("CCGUI PR审查工程师");
    const avatar = badge?.querySelector<HTMLElement>('[data-testid="bot-avatar"]');
    expect(avatar?.dataset.avatarType).toBe("generated");
    expect(avatar?.querySelector("canvas")).not.toBeNull();
  });

  it("follows the live bot when its avatar was edited after the send", async () => {
    useBotStore.setState({ bots: [bot({ avatar: { type: "emoji", value: "🧐" } })], loaded: true });
    const badge = await renderBadge(messageWithBlock({}));
    const avatar = badge?.querySelector<HTMLElement>('[data-testid="bot-avatar"]');
    expect(avatar?.dataset.avatarType).toBe("emoji");
    expect(avatar?.textContent).toBe("🧐");
  });

  it("keeps the recorded emoji when the bot no longer exists", async () => {
    const badge = await renderBadge(messageWithBlock({ icon: "🔍", botId: "deleted" }));
    const avatar = badge?.querySelector<HTMLElement>('[data-testid="bot-avatar"]');
    expect(avatar?.dataset.avatarType).toBe("emoji");
    expect(avatar?.textContent).toBe("🔍");
  });

  it("falls back to a deterministic paper avatar when only an id was recorded", async () => {
    const badge = await renderBadge(messageWithBlock({ botId: "deleted" }));
    const avatar = badge?.querySelector<HTMLElement>('[data-testid="bot-avatar"]');
    expect(avatar?.dataset.avatarType).toBe("generated");
    const label = avatar?.querySelector("canvas")?.getAttribute("aria-label");
    expect(label).toBeTruthy();
    // Same message, same face: the fallback seed is the recorded id, not a
    // random pick that repaints on every mount.
    await renderBadge(messageWithBlock({ botId: "deleted" }));
    expect(
      container.querySelector("canvas")?.getAttribute("aria-label"),
    ).toBe(label);
  });
});
