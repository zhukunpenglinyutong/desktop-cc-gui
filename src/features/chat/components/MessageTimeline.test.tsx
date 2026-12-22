import { useFilesStore } from "@/features/files/store";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { formatDuration } from "./format-duration";
import { MessageRow, MessageTimeline, resolveForkAnchors } from "./MessageTimeline";
import { buildBotBlock } from "./agent-block";
import { useChatStore } from "../store";
import { useBotStore } from "@/features/bots/bot-store";
import type { BotConfig, Message } from "@/lib/ipc";
import { EMPTY_SESSION, runRouting, untrackRun, type SessionState } from "../store/stream";
import { handleEngineEvents, settledRuns } from "../store/engine-events";
import { SessionScope } from "../split/session-scope";
import { sha256Hex } from "@/lib/sha256";
import i18n from "@/lib/i18n";
import { COMPACT_SUMMARY_ROLE } from "../internal-rows";

const searchHarness = vi.hoisted(() => ({
  itemKey: undefined as undefined | ((index: number) => string | number),
  handlers: new Map<string, () => void>(),
  scrollToIndex: vi.fn(),
  scrollMatchIntoView: vi.fn(),
}));

// Word-level scrolling is a no-op in jsdom (no layout); count the calls.
vi.mock("./timeline-search", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./timeline-search")>();
  return {
    ...actual,
    scrollMatchIntoView: (...args: Parameters<typeof actual.scrollMatchIntoView>) =>
      searchHarness.scrollMatchIntoView(...args),
  };
});

vi.mock("@/features/shortcuts/runtime", () => ({
  registerShortcutHandler: (name: string, handler: () => void) => {
    searchHarness.handlers.set(name, handler);
    return () => searchHarness.handlers.delete(name);
  },
}));

vi.mock("@tanstack/react-virtual", () => ({
  useVirtualizer: (options: { count: number; getItemKey: (index: number) => string | number }) => {
    searchHarness.itemKey = options.getItemKey;
    return {
      getVirtualItems: () => Array.from({ length: options.count }, (_, index) => ({ index, key: options.getItemKey(index), start: index * 72 })),
      getTotalSize: () => options.count * 72,
      measureElement: () => {},
      scrollToIndex: searchHarness.scrollToIndex,
    };
  },
}));

// React's act() environment flag — same setup as Markdown.test.tsx.
const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

// jsdom has no ResizeObserver (CollapsibleMessage measures with it); stub
// it the same way CollapsibleMessage.test.tsx does.
class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
vi.stubGlobal("ResizeObserver", ResizeObserverStub);
vi.stubGlobal("IntersectionObserver", ResizeObserverStub);

describe("timeline search within bounded process history", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    searchHarness.scrollToIndex.mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  async function renderTimeline(extraMatches = false) {
    const messages: Message[] = Array.from({ length: 500 }, (_, index) => ({
      seq: index + 1,
      role: "tool",
      text: `工具 ${index} ${[0, 80, 499].includes(index) ? "目标🙂" : "普通"}${extraMatches && index === 0 ? " 目标🙂" : ""}`,
      ts: null,
    }));
    if (extraMatches) messages.unshift({ seq: 0, role: "user", text: "目标🙂", ts: null });
    await act(async () => {
      root.render(<MessageTimeline session={{ ...EMPTY_SESSION, messages }} streaming={false} onLoadEarlier={() => {}} workspacePath="/ws" />);
    });
  }

  async function click(label: string) {
    const button = [...container.querySelectorAll<HTMLButtonElement>("button")].find((element) => element.getAttribute("aria-label") === label || element.textContent === label);
    expect(button, label).toBeTruthy();
    await act(async () => button!.click());
  }

  async function search(query: string) {
    if (!container.querySelector('[role="search"] input')) await act(async () => searchHarness.handlers.get("chatSearch")!());
    const input = container.querySelector<HTMLInputElement>('[role="search"] input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, query);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  it("reuses virtual measurements while search and rendering see the current reply", async () => {
    const prompt: Message = { seq: 1, role: "user", text: "继续", ts: null };
    async function render(text: string, live: boolean) {
      const messages = [prompt, { seq: 2, role: "assistant", text, ts: null, live }];
      await act(async () => {
        root.render(<MessageTimeline session={{ ...EMPTY_SESSION, messages }} streaming={live} onLoadEarlier={() => {}} workspacePath="/ws" />);
      });
    }
    await render("开头", true);
    const itemKey = searchHarness.itemKey!;
    expect(itemKey(1)).toBe(2);
    await search("新内容");
    await render("开头新内容🙂", true);
    expect(container.textContent).toContain("1/1");
    expect(searchHarness.itemKey).toBe(itemKey);
    await render("开头新内容🙂新内容", false);
    expect(container.textContent).toContain("1/2");
    expect(container.querySelector(".prose-chat")?.textContent).toContain("开头新内容🙂新内容");
  });

  it("opens a manually collapsed group and navigates matches across its pages", async () => {
    await renderTimeline();
    await click("工具调用 500 次");
    await search("目标🙂");
    expect(container.querySelector("button[aria-expanded]")!.getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).toContain("工具 0 目标🙂");
    expect(container.textContent).toContain("1/3");
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("工具 80 目标🙂");
    expect(container.textContent).toContain("2/3");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("工具 499 目标🙂");
    await click(i18n.t("files.editorSearch.previousMatch"));
    expect(container.textContent).toContain("工具 80 目标🙂");
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
  });

  it("reopens the same single hit after a manual collapse and handles a changed query", async () => {
    await renderTimeline();
    await search("工具 80 目标🙂");
    expect(container.textContent).toContain("工具 80 目标🙂");
    await click("工具调用 500 次");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.querySelector("button[aria-expanded]")!.getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).toContain("工具 80 目标🙂");
    await search("工具 0 目标🙂");
    expect(container.textContent).toContain("工具 0 目标🙂");
    await click(i18n.t("files.editorSearch.close"));
    await search("工具 499 目标🙂");
    expect(container.textContent).toContain("工具 499 目标🙂");
  });

  it("closes the find panel on Escape even when focus is outside it", async () => {
    await renderTimeline();
    await search("目标🙂");
    expect(container.querySelector('[role="search"]')).not.toBeNull();
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
    });
    expect(container.querySelector('[role="search"]')).toBeNull();
  });

  it("maps occurrences rather than item counts after matches in an earlier row", async () => {
    await renderTimeline(true);
    await search("目标🙂");
    expect(container.textContent).toContain("1/5");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("2/5");
    expect(container.textContent).toContain("工具 0 目标🙂 目标🙂");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("3/5");
    expect(container.textContent).toContain("工具 0 目标🙂 目标🙂");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("4/5");
    expect(container.textContent).toContain("工具 80 目标🙂");
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
  });
});

describe("timeline search word scrolling", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    searchHarness.scrollMatchIntoView.mockClear();
    class FakeHighlight {
      priority = 0;
      ranges: Range[];
      constructor(...ranges: Range[]) {
        this.ranges = ranges;
      }
    }
    vi.stubGlobal("CSS", { highlights: new Map() });
    vi.stubGlobal("Highlight", FakeHighlight);
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
    vi.stubGlobal("ResizeObserver", ResizeObserverStub);
    vi.stubGlobal("IntersectionObserver", ResizeObserverStub);
  });

  const nextFrames = () => act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 60));
  });

  async function click(label: string) {
    const button = container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
    expect(button, label).toBeTruthy();
    await act(async () => button!.click());
    await nextFrames();
  }

  it("scrolls back to an earlier word after a row it could only locate by row", async () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "foo first", ts: null },
      // The link URL holds a "foo" the rendered bubble does not show, so this
      // row's DOM count (1) disagrees with the data count (2).
      { seq: 2, role: "assistant", text: "See [docs](https://x.dev/foo) then foo", ts: null },
    ];
    await act(async () => {
      root.render(<MessageTimeline session={{ ...EMPTY_SESSION, messages }} streaming={false} onLoadEarlier={() => {}} workspacePath="/ws" />);
    });
    await act(async () => searchHarness.handlers.get("chatSearch")!());
    const input = container.querySelector<HTMLInputElement>('[role="search"] input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "foo");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await nextFrames();
    expect(container.textContent).toContain("1/3");
    expect(searchHarness.scrollMatchIntoView).toHaveBeenCalledTimes(1);

    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("2/3");
    // Row-level only: no word is guessed in the mismatched row.
    expect(searchHarness.scrollMatchIntoView).toHaveBeenCalledTimes(1);

    await click(i18n.t("files.editorSearch.previousMatch"));
    expect(container.textContent).toContain("1/3");
    expect(searchHarness.scrollMatchIntoView).toHaveBeenCalledTimes(2);
  });
});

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

  it.each([false, true])("keeps observed tool pauses separate from history (history=%s)", async (history) => {
    const key = "codex/observer";
    const event = { engine: "codex", sessionId: "observer", runId: "remote-turn" };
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

/** 分叉入口走**真实的 buildRows 路径**（不是手传 turnFinal）：可见性只看
 *  「这条消息能否当分叉锚点」。
 *
 *  入口**只出现在助手回复下方**（用户气泡没有分叉按钮）。`turnFinal` 只由
 *  buildRows 的收尾扫描打给助手行（timeline-rows.ts），所以它不能当闸门：
 *  想分叉的那条回复未必是本轮最后一段。可见性与可用性也分开：不可用只置灰并
 *  说明，不隐藏（design §4.3.1）。 */
describe("fork entry through the real row build", () => {
  let container: HTMLDivElement;
  let root: Root;
  const TAB = { engine: "claude", sessionId: "s-1", workspacePath: "/ws" };
  const realForkSession = useChatStore.getState().forkSession;
  const conversation: Message[] = [
    { seq: 1, role: "user", text: "你好，你是谁", ts: null },
    { seq: 2, role: "assistant", text: "你好，我是 Claude。", ts: null },
  ];

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    useChatStore.setState({
      active: TAB,
      sessions: [{ ...TAB, title: "甲会话" } as never],
      forkingByKey: {},
    });
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState({
      active: null,
      sessions: [],
      forkingByKey: {},
      forkSession: realForkSession,
    });
  });

  function spyOnFork() {
    const forkSession = vi.fn(
      async (
        _engine: string,
        _sessionId: string,
        _workspacePath: string,
        _anchor?: { userTextSha256: string; seqHint?: number; tailOccurrence?: number } | null,
      ) => {},
    );
    useChatStore.setState({ forkSession });
    return forkSession;
  }

  async function renderTimeline(streaming = false, messages = conversation) {
    await act(async () => {
      root.render(
        <MessageTimeline
          session={{ ...EMPTY_SESSION, messages }}
          streaming={streaming}
          onLoadEarlier={() => {}}
          workspacePath="/ws"
        />,
      );
    });
  }

  /** 分叉入口**只出现在助手回复下方**（用户气泡没有入口），且**一轮只有一颗**
   *  （该轮最后一个助手分段）：整条时间线里 `.message-fork-btn` 应恰好一个。 */
  function replyForkButton(): HTMLButtonElement {
    const buttons = container.querySelectorAll<HTMLButtonElement>(".message-fork-btn");
    expect(buttons.length).toBe(1);
    return buttons[0];
  }

  it("keeps one fork entry per request across a compaction and the hidden nudge", async () => {
    // 真机反馈：Claude 重载后，压缩前那个回答的分叉入口消失了。
    // 转写录：① 提问 → ② 回答 → ③ 压缩摘要 → ④ 宿主补发的续接提示（不渲染）→ ⑤ 续答。
    // ④ 被 buildRows 过滤掉了，但它是新一次请求；`resolveForkAnchors` 又是按
    // 原始用户行分段的，所以两个回答必须各留一颗入口（分别对应 ① 和 ④）。
    const forkSession = spyOnFork();
    const nudge = i18n.t("chat.autoCompactResume");
    const transcript: Message[] = [
      { seq: 1, role: "user", text: "先看第一件事", ts: null },
      { seq: 2, role: "assistant", text: "第一件事做完了。", ts: null },
      {
        seq: 3,
        role: COMPACT_SUMMARY_ROLE,
        text: "This session is being continued from a previous conversation that ran out of context.",
        ts: null,
      },
      { seq: 4, role: "user", text: nudge, ts: null },
      { seq: 5, role: "assistant", text: "接着做第二件事。", ts: null },
    ];
    await renderTimeline(false, transcript);

    const buttons = container.querySelectorAll<HTMLButtonElement>(".message-fork-btn");
    expect(buttons).toHaveLength(2);
    await act(async () => buttons[0].click());
    await act(async () => buttons[1].click());
    // 压缩前那颗回到 ①，续答那颗回到隐藏的 ④——而不是只剩 ④ 一个锚点。
    expect(forkSession).toHaveBeenNthCalledWith(1, "claude", "s-1", "/ws", {
      userTextSha256: sha256Hex("先看第一件事"),
      seqHint: 1,
      tailOccurrence: 0,
    });
    expect(forkSession).toHaveBeenNthCalledWith(2, "claude", "s-1", "/ws", {
      userTextSha256: sha256Hex(nudge),
      seqHint: 4,
      tailOccurrence: 0,
    });
  });

  it("keeps the pre-compaction entry when the nudge never got a reply", async () => {
    // 只有 ④、没有 ⑤：压缩前那个回答仍是它那一轮的收尾，入口不能被吞。
    const transcript: Message[] = [
      { seq: 1, role: "user", text: "先看第一件事", ts: null },
      { seq: 2, role: "assistant", text: "第一件事做完了。", ts: null },
      { seq: 3, role: COMPACT_SUMMARY_ROLE, text: "", ts: null },
      { seq: 4, role: "user", text: i18n.t("chat.autoCompactResume"), ts: null },
    ];
    await renderTimeline(false, transcript);

    const buttons = container.querySelectorAll<HTMLButtonElement>(".message-fork-btn");
    expect(buttons).toHaveLength(1);
    expect(buttons[0].closest<HTMLElement>(".group")?.textContent ?? "").toContain(
      "第一件事做完了。",
    );
  });

  it("offers the fork entry on the assistant reply and forks at that turn", async () => {
    const forkSession = spyOnFork();
    await renderTimeline();

    const fork = replyForkButton();
    expect(fork.disabled).toBe(false);
    expect(fork.getAttribute("aria-disabled")).toBeNull();

    await act(async () => fork.click());
    // 点用户提问这一轮 = 从「这一轮结束」分叉，锚点就是这条用户消息的原文
    // （resolveForkAnchors 的契约：用户行包含它自己）。
    expect(forkSession).toHaveBeenCalledTimes(1);
    expect(forkSession).toHaveBeenCalledWith("claude", "s-1", "/ws", {
      userTextSha256: sha256Hex("你好，你是谁"),
      seqHint: 1,
      // 从尾部数的同文本序号：这条之后没有同样的文本 ⇒ 0。
      tailOccurrence: 0,
    });
  });

  it("forks the correct repeated prompt after streaming and settling a replacement row", async () => {
    const forkSession = spyOnFork();
    const prefix = [...conversation, { ...conversation[0], seq: 3 }];
    const tail = { ...conversation[1], seq: 4, live: true };
    await renderTimeline(true, [...prefix, tail]);
    await renderTimeline(true, [...prefix, { ...tail, text: "继续作答" }]);
    await renderTimeline(false, [...prefix, { ...tail, text: "继续作答🙂", live: false }]);
    const buttons = container.querySelectorAll<HTMLButtonElement>(".message-fork-btn");
    expect(buttons).toHaveLength(2);
    for (const button of buttons) await act(async () => button.click());
    expect(forkSession.mock.calls.map(call => call[3])).toEqual([
      { userTextSha256: sha256Hex(conversation[0].text), seqHint: 1, tailOccurrence: 1 },
      { userTextSha256: sha256Hex(conversation[0].text), seqHint: 3, tailOccurrence: 0 },
    ]);
  });

  it("offers exactly one fork entry per turn, on its final assistant segment", async () => {
    // 真机反馈：一句话被工具调用拆成几段时，每段下方都挂一颗分叉图标，密集到
    // 无法阅读；而各段解析出来的是**同一个**锚点，重复的只是同一个操作。
    const split: Message[] = [
      { seq: 1, role: "user", text: "排一下这个问题", ts: null },
      { seq: 2, role: "assistant", text: "先看一下日志", ts: null },
      { seq: 3, role: "tool", text: "Read", ts: null },
      { seq: 4, role: "assistant", text: "定位到了", ts: null },
    ];
    await renderTimeline(false, split);

    const buttons = container.querySelectorAll<HTMLButtonElement>(".message-fork-btn");
    expect(buttons).toHaveLength(1);
    // 入口跟着回合末尾走，而不是每个被工具调用拆开的分段各一颗。
    const row = buttons[0].closest<HTMLElement>(".group");
    expect(row?.textContent ?? "").toContain("定位到了");
    expect(row?.textContent ?? "").not.toContain("先看一下日志");
    // 复制不受影响：两个助手分段 + 用户气泡（各一颗）都仍在。
    expect(container.querySelectorAll(".message-copy-btn")).toHaveLength(3);
  });

  it("keeps the entry present but disabled while the turn streams", async () => {
    const forkSession = spyOnFork();
    await renderTimeline(true);

    const fork = replyForkButton();
    // 流式期间**保留占位 + 禁用**而非隐藏（ui-ux-spec §3）：隐藏会在回复结束
    // 时凭空多出一行。这类禁用原因自明，用原生 disabled 即可。
    expect(fork.disabled).toBe(true);
    expect(fork.className).toContain("disabled:cursor-not-allowed");
    await act(async () => fork.click());
    expect(forkSession).not.toHaveBeenCalled();
    // 时间线里只有回复那一颗入口；用户气泡没有分叉按钮。
    expect(container.querySelectorAll(".message-fork-btn")).toHaveLength(1);
  });

  it("greys a remote session's entry with the reason, and never forks", async () => {
    const forkSession = spyOnFork();
    useChatStore.setState({ sessions: [{ ...TAB, remote: true } as never] });
    await renderTimeline();

    const fork = replyForkButton();
    // 解释性禁用走 aria-disabled + 点击守卫：原生 disabled 收不到 hover /
    // focus，挂在 title 上的原因就读不到（ui-ux-spec §3）。
    expect(fork.getAttribute("aria-disabled")).toBe("true");
    expect(fork.disabled).toBe(false);
    expect(fork.getAttribute("title")).toBe(i18n.t("chat.forkUnavailableRemote"));
    await act(async () => fork.click());
    expect(forkSession).not.toHaveBeenCalled();
  });

  it("greys the entry for an engine outside the backend allow-list", async () => {
    const forkSession = spyOnFork();
    useChatStore.setState({
      active: { engine: "kimi", sessionId: "s-1", workspacePath: "/ws" },
      sessions: [
        { engine: "kimi", sessionId: "s-1", workspacePath: "/ws" } as never,
      ],
    });
    await renderTimeline();

    const fork = replyForkButton();
    expect(fork.getAttribute("aria-disabled")).toBe("true");
    expect(fork.getAttribute("title")).toBe(i18n.t("chat.forkUnavailableEngine"));
    await act(async () => fork.click());
    expect(forkSession).not.toHaveBeenCalled();
  });

  it("marks the entry busy with the wait cursor while a fork is in flight", async () => {
    const forkSession = spyOnFork();
    useChatStore.setState({ forkingByKey: { "claude/s-1": true } });
    await renderTimeline();

    const fork = replyForkButton();
    // 「进行中」与「前提不满足」是两种禁用（ui-ux-spec §3）：等待态用
    // cursor-wait，不能拿它表达"你还没准备好前提"。
    expect(fork.disabled).toBe(true);
    expect(fork.className).toContain("disabled:cursor-wait");
    await act(async () => fork.click());
    expect(forkSession).not.toHaveBeenCalled();
  });
});

describe("settled response check record", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  function settledMessage(): Message {
    return {
      seq: 2,
      role: "assistant",
      text: "ok",
      ts: null,
      model: "gpt-6-astra",
      effort: "max",
      responseCheck: {
        requested: { model: "gpt-6-astra", effort: "max" },
        served: { model: "gpt-5.6-luna", effort: "low" },
      },
    };
  }

  it("keeps the check available after the turn ends", async () => {
    await act(async () => {
      root.render(
        <MessageRow message={settledMessage()} workspacePath="/ws" turnFinal />,
      );
    });
    const badge = container.querySelector<HTMLButtonElement>(
      'button[aria-label^="响应校验"]',
    );
    expect(badge).not.toBeNull();
    expect(badge!.getAttribute("aria-label")).toBe("响应校验：与响应不一致");
    // Hover-revealed together with the rest of the meta row.
    expect(container.textContent).toContain("模型 gpt-6-astra");
  });

  it("shows no badge for a message with no recorded check", async () => {
    await act(async () => {
      root.render(
        <MessageRow
          message={{ seq: 2, role: "assistant", text: "ok", ts: null, model: "gpt-6-astra" }}
          workspacePath="/ws"
          turnFinal
        />,
      );
    });
    expect(container.querySelector('button[aria-label^="响应校验"]')).toBeNull();
  });

  it("keeps the footer on the reply when a card is the newest row", async () => {
    // A denied tool leaves a grant card after the reply; the card renders its
    // own chrome and must not steal the footer slot from the assistant row.
    const messages: Message[] = [
      { seq: 1, role: "user", text: "go", ts: null },
      {
        seq: 2,
        role: "assistant",
        text: "ok",
        ts: null,
        model: "gpt-6-astra",
        responseCheck: {
          requested: { model: "gpt-6-astra", effort: "max" },
          served: { model: "gpt-6-astra", effort: "max" },
        },
      },
      {
        seq: 3,
        role: "grant",
        text: "",
        ts: null,
        path: "S:\\ws\\package.json",
        grant: { status: "pending", dir: "S:\\ws" },
      },
    ];
    await act(async () => {
      root.render(
        <MessageTimeline
          session={{ ...EMPTY_SESSION, messages }}
          streaming={false}
          onLoadEarlier={() => {}}
          workspacePath="/ws"
        />,
      );
    });
    const badge = container.querySelector<HTMLButtonElement>(
      'button[aria-label^="响应校验"]',
    );
    expect(badge).not.toBeNull();
    expect(badge!.getAttribute("aria-label")).toBe("响应校验：与响应一致");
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

describe("host compaction rows", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  async function renderCompacting(
    messages: Message[],
    compaction: SessionState["compaction"],
    streaming: boolean,
  ) {
    await act(async () => {
      root.render(
        <MessageTimeline
          session={{ ...EMPTY_SESSION, messages, compaction }}
          streaming={streaming}
          onLoadEarlier={() => {}}
          workspacePath="/ws"
        />,
      );
    });
  }

  const hintText = () => `< ${i18n.t("chat.compactingContext")} >`;
  const curtains = () => container.querySelectorAll('[data-testid="compaction-curtain"]');

  it("keeps the compaction as one grey line in place and drops the resume nudge", async () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "读一下那个文件", ts: null },
      { seq: 2, role: "user", text: "/compact", ts: null },
      { seq: 3, role: "user", text: i18n.t("chat.autoCompactResume"), ts: null },
      { seq: 4, role: "assistant", text: "文件已经读完了。", ts: null },
    ];
    // Settled: no compaction running, which is exactly when the line has to
    // stay — it is the transcript's only record of the compaction.
    await renderCompacting(messages, null, false);

    expect(container.textContent).toContain("读一下那个文件");
    // The rows stay in the store (compact-turn detection reads them) and are
    // handled at render time — including on a history page reloaded from the
    // engine's transcript, where only the texts identify them.
    expect(container.textContent).not.toContain("/compact");
    expect(container.textContent).not.toContain(i18n.t("chat.autoCompactResume"));

    expect(curtains().length).toBe(1);
    const line = curtains()[0];
    expect(line.textContent).toBe("< 已请求压缩上下文 >");
    expect(line.querySelector("span")?.className).toContain("text-text-tertiary");
    expect(line.className).toContain("justify-end");
  });

  it("does not double the line while a host compaction runs", async () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "继续", ts: null },
      { seq: 2, role: "user", text: "/compact", ts: null },
    ];
    await renderCompacting(messages, { automatic: false, startedAt: 1 }, true);
    // The row already shows it; the tail must stay quiet instead of adding a
    // second line or the ordinary thinking indicator.
    expect(curtains().length).toBe(1);
    expect(container.textContent).not.toContain(i18n.t("chat.thinking"));
  });

  it("mounts the line at the tail for an engine compaction, then returns to the indicator", async () => {
    const messages: Message[] = [{ seq: 1, role: "user", text: "继续", ts: null }];
    await renderCompacting(messages, { automatic: true, startedAt: 1 }, true);
    expect(curtains().length).toBe(1);
    expect(container.textContent).not.toContain(i18n.t("chat.thinking"));

    await renderCompacting(messages, null, true);
    expect(curtains().length).toBe(0);
    expect(container.textContent).toContain(i18n.t("chat.thinking"));
  });

  // A reloaded session re-parses the engine transcript, where Claude Code's
  // compaction summary is a `user` turn the CLI labels with its own role
  // (issue #1603). It is host bookkeeping: one grey line, never a bubble.
  const SUMMARY_TEXT =
    "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.";

  it("renders a reloaded compaction summary as one grey line, not a user bubble", async () => {
    await renderCompacting(
      [
        { seq: 1, role: "__compact_summary__", text: SUMMARY_TEXT, ts: null },
        { seq: 2, role: "assistant", text: "继续之前的任务。", ts: null },
      ],
      null,
      false,
    );

    expect(curtains().length).toBe(1);
    expect(curtains()[0].textContent).toBe(`< ${i18n.t("chat.compactedContext")} >`);
    expect(container.textContent).not.toContain(SUMMARY_TEXT);
  });

  it("folds a compaction command and its own summary into one finished line", async () => {
    // The pre-#1623 shape: `/compact` went out as an ordinary message, so the
    // transcript keeps the command row *and* the summary of that same
    // compaction. The user row stays in the store — fork cuts count it — but
    // the timeline draws one line, and it is past tense: the compaction is over.
    const messages: Message[] = [
      { seq: 1, role: "user", text: "继续", ts: null },
      { seq: 2, role: "user", text: "/compact", ts: null },
      { seq: 3, role: "__compact_summary__", compactCommandSeq: 2, text: SUMMARY_TEXT, ts: null },
      { seq: 4, role: "assistant", text: "接着做。", ts: null },
    ];
    await renderCompacting(messages, null, false);

    expect(curtains().length).toBe(1);
    expect(curtains()[0].textContent).toBe(`< ${i18n.t("chat.compactedContext")} >`);
    expect(container.textContent).not.toContain(SUMMARY_TEXT);
    expect(container.textContent).not.toContain(i18n.t("chat.compactingContext"));
    expect(container.textContent).toContain("接着做。");
    expect(messages).toHaveLength(4);
  });

  it("distinguishes a live command, an unconfirmed request and its own completion", async () => {
    const old: Message = { seq: 1, role: "user", text: "/compact", ts: null };
    const current: Message = { ...old, seq: 2 };
    const messages = [old, current];
    const labels = () => Array.from(curtains(), line => line.textContent);
    const requested = "< 已请求压缩上下文 >";
    const finished = "< 已压缩上下文 >";
    await renderCompacting(messages, { automatic: false, startedAt: 1 }, true);
    expect(labels()).toEqual([requested, hintText()]);
    await renderCompacting(messages, null, false);
    expect(labels()).toEqual([requested, requested]);
    const marker: Message = { seq: 3, role: COMPACT_SUMMARY_ROLE, text: SUMMARY_TEXT, ts: null };
    await renderCompacting([...messages, marker], null, false);
    expect(labels()).toEqual([requested, requested, finished]);
    await renderCompacting([...messages, { ...marker, compactCommandSeq: 2 }], null, false);
    expect(labels()).toEqual([requested, finished]);
    await renderCompacting(messages, null, false);
    expect(labels()).toEqual([requested, requested]);
  });

  it("keeps the later completion separate across a hidden resume request", async () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "/compact", ts: null },
      { seq: 2, role: "user", text: i18n.t("chat.autoCompactResume"), ts: null },
      { seq: 3, role: COMPACT_SUMMARY_ROLE, text: SUMMARY_TEXT, ts: null },
    ];
    await renderCompacting(messages, null, false);
    expect(Array.from(curtains(), line => line.textContent)).toEqual([
      "< 已请求压缩上下文 >", "< 已压缩上下文 >",
    ]);
    expect(container.textContent).not.toContain(SUMMARY_TEXT);
    expect(container.textContent).not.toContain(i18n.t("chat.autoCompactResume"));
  });

  // The role is the identity: a user message that merely quotes the header is
  // still user text, and older CLIs without the marker stay untreated. No
  // string sniffing, so a paste can never be swallowed.
  it("keeps a user message that quotes the summary header as a bubble", async () => {
    await renderCompacting(
      [{ seq: 1, role: "user", text: SUMMARY_TEXT, ts: null }],
      null,
      false,
    );

    expect(curtains().length).toBe(0);
    expect(container.textContent).toContain(SUMMARY_TEXT);
  });

  it("keeps the run-activity trigger mounted when an engine compaction starts", async () => {
    const messages: Message[] = [{ seq: 1, role: "user", text: "继续", ts: null }];
    const trigger = () =>
      container.querySelector(`[role="button"][aria-label="${i18n.t("chat.runActivity.open")}"]`);
    await renderCompacting(messages, null, true);
    const before = trigger();
    expect(before?.textContent).toContain(i18n.t("chat.thinking"));

    // Same node, so an open "current progress" panel stays open and can show
    // the compaction phase instead of closing under the user.
    await renderCompacting(messages, { automatic: true, startedAt: 1 }, true);
    expect(trigger()).toBe(before);
    expect(before?.contains(curtains()[0])).toBe(true);
    expect(before?.className).toContain("ml-auto");
  });
});

describe("chat column width (宽幕布)", () => {
  // The 750px cap reads the column width preset, falling back to 750px.
  const NARROW = "max-w-[var(--chat-column-max-width,750px)]";
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    useChatStore.setState({ wideLayout: false });
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState({ wideLayout: false });
  });

  async function render(wide: boolean) {
    useChatStore.setState({ wideLayout: wide });
    await act(async () => {
      root.render(
        <MessageTimeline
          session={{
            ...EMPTY_SESSION,
            messages: [{ seq: 1, role: "user", text: "hi", ts: null }],
          }}
          streaming={false}
          onLoadEarlier={() => {}}
          workspacePath="/ws"
        />,
      );
    });
    return container.querySelector<HTMLElement>("[data-virtual-inner]")!;
  }

  it("keeps the centered 750px column by default", async () => {
    const inner = await render(false);
    expect(inner.className).toContain("mx-auto");
    expect(inner.className).toContain(NARROW);
  });

  it("drops the cap while 宽幕布 is on, and restores it when switched off", async () => {
    const inner = await render(true);
    expect(inner.className).toContain("w-full");
    expect(inner.className).not.toContain(NARROW);

    // Live toggle: the mounted timeline follows the store slice.
    await act(async () => useChatStore.setState({ wideLayout: false }));
    expect(inner.className).toContain(NARROW);
  });
});

describe("Codex process disclosure", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    useChatStore.setState({ thinkingAutoCollapse: true });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState({ thinkingAutoCollapse: true });
  });

  async function renderTimeline(messages: Message[], streaming: boolean, engine = "codex") {
    await act(async () => {
      root.render(
        <SessionScope session={{ engine, sessionId: "process-session", workspacePath: "/ws" }}>
          <MessageTimeline
            session={{ ...EMPTY_SESSION, messages, streaming }}
            streaming={streaming}
            onLoadEarlier={() => {}}
            workspacePath="/ws"
          />
        </SessionScope>,
      );
    });
  }

  function visibleText() {
    const copy = container.cloneNode(true) as HTMLDivElement;
    copy.querySelectorAll('[aria-hidden="true"]').forEach((element) => element.remove());
    return copy.textContent ?? "";
  }

  const citation = [
    "<oai-mem-citation>",
    "<citation_entries>",
    "MEMORY.md:302-302|note=[installer binary verification]",
    "</citation_entries>",
    "<rollout_ids>",
    "4fea259a-1b05-4aea-9f78-bbf659fa6e9e",
    "</rollout_ids>",
    "</oai-mem-citation>",
  ].join("\n");

  it("opens the original Codex summary and sources from one paired compaction line", async () => {
    await renderTimeline([
      { seq: 1, role: "user", text: "/compact", ts: null },
      { seq: 2, role: COMPACT_SUMMARY_ROLE, compactCommandSeq: 1, text: `已整理报表。\n\n${citation}`, ts: null },
    ], false);
    const lines = container.querySelectorAll('[data-testid="compaction-curtain"]');
    expect(lines).toHaveLength(1);
    expect(lines[0].textContent).toContain("已压缩上下文");
    expect(visibleText()).not.toContain("已整理报表。");
    const button = lines[0].closest("button")!;
    await act(async () => button.click());
    expect(visibleText()).toContain("已整理报表。");
    expect(visibleText()).not.toContain("oai-mem-citation");
    const sources = [...container.querySelectorAll("button")].find(element => element.textContent?.includes("记忆引用"))!;
    await act(async () => sources.click());
    expect(visibleText()).toContain("MEMORY.md");
    await act(async () => button.click());
    expect(visibleText()).not.toContain("已整理报表。");
  });

  it("keeps Codex memory references collapsed until the user expands them", async () => {
    const text = `已完成修复。\n\n${citation}`;
    await renderTimeline([
      { seq: 1, role: "user", text: "请修复", ts: null },
      { seq: 2, role: "assistant", text, ts: null, assistantPhase: "final_answer" },
    ], false);

    const button = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .find((element) => element.textContent?.includes("记忆引用"));
    expect(button).toBeDefined();
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).toContain("已完成修复。");
    expect(visibleText()).not.toContain("MEMORY.md:302-302");
    expect(visibleText()).not.toContain("oai-mem-citation");

    await act(async () => button!.click());
    expect(button?.getAttribute("aria-expanded")).toBe("true");
    expect(visibleText()).toContain("MEMORY.md");
    expect(visibleText()).toContain("302");
    expect(visibleText()).toContain("installer binary verification");
    expect(visibleText()).toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
    expect(visibleText()).not.toContain("<oai-mem-citation>");
    expect(text).toBe(`已完成修复。\n\n${citation}`);
  });

  it("keeps historical Codex memory references available during a later turn", async () => {
    await renderTimeline([
      { seq: 1, role: "user", text: "上一轮", ts: null },
      { seq: 2, role: "assistant", text: `此前的答复。\n\n${citation}`, ts: null, assistantPhase: "final_answer" },
      { seq: 3, role: "user", text: "继续提问", ts: null },
      { seq: 4, role: "assistant", text: "正在处理。", ts: null, live: true },
    ], true);

    const button = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .find((element) => element.textContent?.includes("记忆引用"));
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).toContain("此前的答复。");
    expect(visibleText()).not.toContain("MEMORY.md:302-302");
    await act(async () => button!.click());
    expect(visibleText()).toContain("MEMORY.md");
    expect(visibleText()).toContain("installer binary verification");
    expect(visibleText()).toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
  });

  it("reveals every citation entry and rollout ID in a multi-source reference", async () => {
    const multiCitation = [
      "<oai-mem-citation>",
      "<citation_entries>",
      "MEMORY.md:120-120|note=[history refresh]",
      "rollout_summaries/example.md:4-5|note=[earlier result]",
      "</citation_entries>",
      "<rollout_ids>",
      "4fea259a-1b05-4aea-9f78-bbf659fa6e9e",
      "01a23141-1cc2-7e90-bec6-2a4873320c17",
      "</rollout_ids>",
      "</oai-mem-citation>",
    ].join("\n");
    await renderTimeline([
      { seq: 1, role: "user", text: "请检查", ts: null },
      { seq: 2, role: "assistant", text: `已检查。\n\n${multiCitation}`, ts: null, assistantPhase: "final_answer" },
    ], false);

    const button = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .find((element) => element.textContent?.includes("记忆引用"));
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    await act(async () => button!.click());
    expect(visibleText()).toContain("MEMORY.md");
    expect(visibleText()).toContain("120");
    expect(visibleText()).toContain("history refresh");
    expect(visibleText()).toContain("rollout_summaries/example.md");
    expect(visibleText()).toContain("earlier result");
    expect(visibleText()).toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
    expect(visibleText()).toContain("01a23141-1cc2-7e90-bec6-2a4873320c17");
    expect(visibleText()).not.toContain("<citation_entries>");
  });

  it("makes a separate citation-only Codex message inspectable without an empty answer", async () => {
    await renderTimeline([
      { seq: 1, role: "user", text: "请修复", ts: null },
      { seq: 2, role: "assistant", text: "最终答复。", ts: null, assistantPhase: "final_answer" },
      { seq: 3, role: "assistant", text: citation, ts: null, assistantPhase: "final_answer" },
    ], false);

    const button = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .find((element) => element.textContent?.includes("记忆引用"));
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).toContain("最终答复。");
    expect(container.querySelectorAll(".message-copy-btn")).toHaveLength(2);
    await act(async () => button!.click());
    expect(visibleText()).toContain("MEMORY.md");
    expect(visibleText()).toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
  });

  it("displays the historical citation row's turn totals on its visible answer", async () => {
    await renderTimeline([
      { seq: 1, role: "user", text: "上一个问题", ts: null },
      { seq: 2, role: "assistant", text: "上一次答复", ts: null, usage: { output_tokens: 29 } },
      { seq: 3, role: "user", text: "当前问题", ts: null },
      { seq: 4, role: "assistant", text: "本次答复", ts: null, assistantPhase: "final_answer", durationMs: 1100 },
      { seq: 5, role: "assistant", text: citation, ts: null, usage: { output_tokens: 456 }, durationMs: 12400 },
    ], false);

    const previous = container.querySelector('[data-index="1"]');
    const current = container.querySelector('[data-index="3"]');
    const citationRow = container.querySelector('[data-index="4"]');
    expect(previous?.textContent).toContain("上一次答复");
    expect(previous?.textContent).toContain("↓29");
    expect(previous?.textContent).not.toContain("↓456");
    expect(current?.textContent).toContain("本次答复");
    expect(current?.textContent).toContain("↓456");
    expect(current?.textContent).toContain("耗时 12.4s");
    expect(citationRow?.textContent).not.toContain("↓456");
    const button = citationRow?.querySelector<HTMLButtonElement>("button[aria-expanded]");
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    await act(async () => button!.click());
    expect(visibleText()).toContain("MEMORY.md:302-302");
  });

  it("keeps a citation-only turn's totals out of the previous answer", async () => {
    await renderTimeline([
      { seq: 1, role: "user", text: "回答问题", ts: null },
      { seq: 2, role: "assistant", text: "上一轮唯一的答复", ts: null, usage: { output_tokens: 29 } },
      { seq: 3, role: "user", text: "下一轮", ts: null },
      { seq: 4, role: "assistant", text: citation, ts: null, usage: { output_tokens: 456 }, durationMs: 12400 },
    ], false);

    const previous = container.querySelector('[data-index="1"]');
    expect(previous?.textContent).toContain("上一轮唯一的答复");
    expect(previous?.textContent).toContain("↓29");
    expect(previous?.textContent).not.toContain("↓456");
    expect(previous?.textContent).not.toContain("耗时 12.4s");
  });

  it("does not add a memory reference control to user or quoted code examples", async () => {
    const quoted = `示例：\n\n\`\`\`xml\n${citation}\n\`\`\``;
    await renderTimeline([
      { seq: 1, role: "user", text: `请解释：\n\n${citation}`, ts: null },
      { seq: 2, role: "assistant", text: quoted, ts: null, assistantPhase: "final_answer" },
    ], false);

    expect(container.querySelector("pre code")?.textContent).toContain("<oai-mem-citation>");
    expect(visibleText()).toContain("MEMORY.md:302-302");
    expect([...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .some((element) => element.textContent?.includes("记忆引用"))).toBe(false);
  });

  it("makes memory references in a folded commentary available after opening the process", async () => {
    await renderTimeline([
      { seq: 1, role: "user", text: "请检查", ts: null },
      { seq: 2, role: "assistant", text: `先检查。\n\n${citation}`, ts: null, assistantPhase: "commentary" },
      { seq: 3, role: "tool", text: "Read", ts: null },
      { seq: 4, role: "assistant", text: "检查完成。", ts: null, assistantPhase: "final_answer" },
    ], false);

    const process = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .find((element) => !element.textContent?.includes("记忆引用"));
    expect(process?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).toContain("检查完成。");
    await act(async () => process!.click());

    const button = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .find((element) => element.textContent?.includes("记忆引用"));
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).toContain("先检查。");
    expect(visibleText()).not.toContain("MEMORY.md:302-302");
    await act(async () => button!.click());
    expect(visibleText()).toContain("MEMORY.md");
    expect(visibleText()).toContain("installer binary verification");
  });

  it("shows a Codex context summary and its sources inside the process and copies the final answer", async () => {
    const body = "The tables now contain the final figures.";
    const finalAnswer = "Here is the summary of the report.";
    await renderTimeline([
      { seq: 1, role: "user", text: "Prepare a report", ts: null },
      { seq: 2, role: "context_summary", text: `${body}\n\n${citation}`, ts: null },
      { seq: 3, role: "thinking", text: "Checking the figures", ts: null },
      { seq: 4, role: "assistant", assistantPhase: "final_answer", text: finalAnswer, ts: null },
    ], false);

    expect(visibleText()).toContain(finalAnswer);
    expect(visibleText()).not.toContain(body);
    expect(visibleText()).not.toContain("记忆引用");
    const copies = [...container.querySelectorAll<HTMLButtonElement>(".message-copy-btn")];
    expect(copies).toHaveLength(2);
    const previousClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      await act(async () => copies[1].click());
      expect(writeText).toHaveBeenCalledWith(finalAnswer);
    } finally {
      if (previousClipboard) Object.defineProperty(navigator, "clipboard", previousClipboard);
      else Reflect.deleteProperty(navigator, "clipboard");
    }

    const process = container.querySelector<HTMLButtonElement>("button[aria-expanded]");
    expect(process?.getAttribute("aria-expanded")).toBe("false");
    await act(async () => process!.click());
    expect(visibleText()).toContain("上下文摘要");
    expect(visibleText()).toContain(body);
    const sources = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .find((button) => button.textContent?.includes("记忆引用"));
    expect(sources?.getAttribute("aria-expanded")).toBe("false");
    await act(async () => sources!.click());
    expect(visibleText()).toContain("MEMORY.md:302-302");
    expect(visibleText()).toContain("installer binary verification");
    expect(visibleText()).toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
  });

  it("does not show Codex memory citation metadata after the final answer", async () => {
    const text = `已完成修复。\n\n${citation}`;
    await renderTimeline([
      { seq: 1, role: "user", text: "请修复", ts: null },
      { seq: 2, role: "assistant", text, ts: null, assistantPhase: "final_answer" },
    ], false);

    expect(visibleText()).toContain("已完成修复。");
    expect(visibleText()).not.toContain("oai-mem-citation");
    expect(visibleText()).not.toContain("MEMORY.md:302-302");
    expect(visibleText()).not.toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
  });

  it("does not show Codex memory citation metadata in historical messages", async () => {
    const historical = `此前的答复。\n\n${citation}`;
    const historicalMessage: Message = { seq: 2, role: "assistant", text: historical, ts: null };
    await renderTimeline([
      { seq: 1, role: "user", text: "上一轮问题", ts: null },
      historicalMessage,
      { seq: 3, role: "user", text: "继续提问", ts: null },
      { seq: 4, role: "assistant", text: "正在处理。", ts: null, live: true },
    ], true);

    expect(visibleText()).toContain("此前的答复。");
    expect(visibleText()).not.toContain("oai-mem-citation");
    expect(visibleText()).not.toContain("MEMORY.md:302-302");
    expect(historicalMessage.text).toBe(historical);
  });

  it("does not show a single-line Codex memory citation with an empty rollout list", async () => {
    const compact = "<oai-mem-citation> <citation_entries> MEMORY.md:302-302|note=[installer binary verification] </citation_entries> <rollout_ids> </rollout_ids> </oai-mem-citation>";
    await renderTimeline([
      { seq: 1, role: "user", text: "请修复", ts: null },
      { seq: 2, role: "assistant", text: `已完成。\n\n${compact}`, ts: null, assistantPhase: "final_answer" },
    ], false);

    expect(visibleText()).toContain("已完成。");
    expect(visibleText()).not.toContain("oai-mem-citation");
    expect(visibleText()).not.toContain("MEMORY.md:302-302");
  });

  it("does not expose split Codex memory citation metadata during streaming", async () => {
    const chunks = ["<oa", "i-mem-cit", "ation>\n<citation_entries>\n", "MEMORY.md:302-302|note=[installer binary verification]\n</citation_entries>\n", "<rollout_ids>\n4fea259a-1b05-4aea-9f78-bbf659fa6e9e\n</rollout_ids>\n</oai-mem-citation>"];
    let text = "答复。\n\n";
    for (const chunk of chunks) {
      text += chunk;
      await renderTimeline([
        { seq: 1, role: "user", text: "请修复", ts: null },
        { seq: 2, role: "assistant", text, ts: null, live: true },
      ], true);
      expect(visibleText()).not.toContain("<oa");
      expect(visibleText()).not.toContain("MEMORY.md:302-302");
      expect(visibleText()).not.toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
    }

    await renderTimeline([
      { seq: 1, role: "user", text: "请修复", ts: null },
      { seq: 2, role: "assistant", text, ts: null, assistantPhase: "final_answer" },
    ], false);
    expect(visibleText()).toContain("答复。");
    expect(visibleText()).not.toContain("oai-mem-citation");
  });

  it.each([
    {
      source: "legacy text",
      message: { text: `已完成修复。\n\n${citation}` },
      body: "已完成修复。\n\n",
      location: "MEMORY.md:302-302",
      note: "installer binary verification",
    },
    {
      source: "structured item metadata",
      message: {
        text: "已完成修复。",
        memoryCitation: {
          entries: [{ path: "MEMORY.md", lineStart: 2, lineEnd: 4, note: "structured source" }],
          threadIds: ["4fea259a-1b05-4aea-9f78-bbf659fa6e9e"],
        },
      },
      body: "已完成修复。",
      location: "MEMORY.md:2-4",
      note: "structured source",
    },
  ])("opens a citation from $source and copies only the Codex answer", async ({ message, body, location, note }) => {
    const previousClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      await renderTimeline([
        { seq: 1, role: "user", text: "请修复", ts: null },
        { seq: 2, role: "assistant", ts: null, assistantPhase: "final_answer", ...message },
      ], false);
      const citationButton = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
        .find((button) => button.textContent?.includes("记忆引用"));
      expect(citationButton?.getAttribute("aria-expanded")).toBe("false");
      expect(visibleText()).not.toContain(location);
      await act(async () => citationButton!.click());
      expect(visibleText()).toContain(location);
      expect(visibleText()).toContain(note);
      expect(visibleText()).toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
      const buttons = [...container.querySelectorAll<HTMLButtonElement>(".message-copy-btn")];
      expect(buttons).toHaveLength(2);
      await act(async () => buttons[1].click());
      expect(writeText).toHaveBeenCalledWith(body);
    } finally {
      if (previousClipboard) Object.defineProperty(navigator, "clipboard", previousClipboard);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("keeps citation-only metadata inspectable without an empty assistant bubble", async () => {
    await renderTimeline([
      { seq: 1, role: "user", text: "请修复", ts: null },
      { seq: 2, role: "assistant", text: citation, ts: null, assistantPhase: "final_answer" },
    ], false);

    expect(visibleText()).toContain("请修复");
    expect(visibleText()).not.toContain("oai-mem-citation");
    const button = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .find((element) => element.textContent?.includes("记忆引用"));
    expect(button?.getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelectorAll(".message-copy-btn")).toHaveLength(1);
    await act(async () => button!.click());
    expect(visibleText()).toContain("MEMORY.md");
    expect(visibleText()).toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
  });

  it("shows a memory citation example inside a Markdown code fence unchanged", async () => {
    const text = `示例：\n\n\`\`\`xml\n${citation}\n\`\`\``;
    await renderTimeline([
      { seq: 1, role: "user", text: "展示示例", ts: null },
      { seq: 2, role: "assistant", text, ts: null, assistantPhase: "final_answer" },
    ], false);

    const code = container.querySelector("pre code");
    expect(code?.textContent).toContain("<oai-mem-citation>");
    expect(code?.textContent).toContain("MEMORY.md:302-302");
    expect(code?.textContent).toContain("4fea259a-1b05-4aea-9f78-bbf659fa6e9e");
  });

  it("keeps incomplete memory citation text visible after the turn ends", async () => {
    const text = "示例标签：\n\n<oai-mem-citation>\n这不是完整的引用数据";
    await renderTimeline([
      { seq: 1, role: "user", text: "展示示例", ts: null },
      { seq: 2, role: "assistant", text, ts: null, assistantPhase: "final_answer" },
    ], false);

    expect(visibleText()).toContain("<oai-mem-citation>");
    expect(visibleText()).toContain("这不是完整的引用数据");
  });

  it("keeps user messages and other engines' memory citation text unchanged", async () => {
    const user = `请解释：\n\n${citation}`;
    await renderTimeline([{ seq: 1, role: "user", text: user, ts: null }], false);
    expect(visibleText()).toContain("<oai-mem-citation>");
    expect(visibleText()).toContain("MEMORY.md:302-302");

    await renderTimeline([
      { seq: 1, role: "user", text: "请解释", ts: null },
      { seq: 2, role: "assistant", text: `其他引擎的答复。\n\n${citation}`, ts: null },
    ], false, "claude");
    expect(visibleText()).toContain("其他引擎的答复。");
    expect(visibleText()).toContain("<oai-mem-citation>");
    expect(visibleText()).toContain("MEMORY.md:302-302");
  });

  it("folds completed commentary, thinking, and tools while keeping the final answer visible", async () => {
    const markdown = "先核查 **工作区**\n\n- `配置文件`";
    const commentary: Message & { assistantPhase: "commentary" } = {
      seq: 2, role: "assistant", text: markdown, ts: null, assistantPhase: "commentary",
    };
    const laterCommentary: Message & { assistantPhase: "commentary" } = {
      seq: 5, role: "assistant", text: "已核查第二项", ts: null, assistantPhase: "commentary", live: true,
    };
    const activeMessages: Message[] = [
      { seq: 1, role: "user", text: "检查项目", ts: null },
      commentary,
      { seq: 3, role: "thinking", text: "分析执行步骤", ts: null },
      { seq: 4, role: "tool", text: "Read", ts: null },
      laterCommentary,
    ];

    await renderTimeline(activeMessages, true);
    expect(visibleText()).toContain("先核查");
    expect(visibleText()).toContain("分析执行步骤");
    expect(visibleText()).toContain("Read");

    const finalAnswer: Message & { assistantPhase: "final_answer" } = {
      seq: 6, role: "assistant", text: "最终答复：检查完成", ts: null, assistantPhase: "final_answer",
    };
    const completedMessages = [...activeMessages.map((message) => ({ ...message, live: false })), finalAnswer];
    await renderTimeline(completedMessages, false);

    const headers = container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]");
    expect(headers).toHaveLength(1);
    const header = headers[0];
    expect(header.getAttribute("aria-expanded")).toBe("false");
    expect(header.nextElementSibling?.getAttribute("aria-hidden")).toBe("true");
    expect(visibleText()).toContain("最终答复：检查完成");
    expect(visibleText()).not.toContain("先核查");
    expect(visibleText()).not.toContain("分析执行步骤");
    expect(visibleText()).not.toContain("Read");
    expect(visibleText()).not.toContain("已核查第二项");

    await act(async () => header.click());
    expect(header.getAttribute("aria-expanded")).toBe("true");
    const processBody = header.nextElementSibling;
    const processText = processBody?.textContent;
    expect(processBody?.querySelector("strong")?.textContent).toBe("工作区");
    expect(processBody?.querySelector("code")?.textContent).toBe("配置文件");
    expect(completedMessages[1].text).toBe(markdown);
    expect(commentary.text).toBe(markdown);
    expect(processText).toContain("分析执行步骤");
    expect(processText).toContain("Read");
    expect(processText).toContain("已核查第二项");
    expect(visibleText()).toContain("最终答复：检查完成");
  });

  it("preserves a manually expanded process when earlier commentary joins it at turn end", async () => {
    const commentary: Message & { assistantPhase: "commentary" } = {
      seq: 2, role: "assistant", text: "先检查文件", ts: null, assistantPhase: "commentary",
    };
    const activeMessages: Message[] = [
      { seq: 1, role: "user", text: "检查项目", ts: null },
      commentary,
      { seq: 3, role: "thinking", text: "分析依赖", ts: null },
      { seq: 4, role: "tool", text: "Read", ts: null },
    ];
    await renderTimeline(activeMessages, true);

    const liveHeader = container.querySelector<HTMLButtonElement>("button[aria-expanded]");
    expect(liveHeader?.getAttribute("aria-expanded")).toBe("true");
    await act(async () => liveHeader!.click());
    expect(liveHeader?.getAttribute("aria-expanded")).toBe("false");
    await act(async () => liveHeader!.click());
    expect(liveHeader?.getAttribute("aria-expanded")).toBe("true");

    const finalAnswer: Message & { assistantPhase: "final_answer" } = {
      seq: 5, role: "assistant", text: "检查完成", ts: null, assistantPhase: "final_answer",
    };
    await renderTimeline([...activeMessages, finalAnswer], false);

    const headers = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")];
    expect(headers).toHaveLength(1);
    expect(headers[0].getAttribute("aria-expanded")).toBe("true");
    expect(headers[0].nextElementSibling?.getAttribute("aria-hidden")).toBe("false");
    expect(visibleText()).toContain("先检查文件");
    expect(visibleText()).toContain("分析依赖");
    expect(visibleText()).toContain("Read");
    expect(visibleText()).toContain("检查完成");
  });

  const separateToolGroups: Message[] = [
    { seq: 1, role: "user", text: "检查项目", ts: null },
    { seq: 2, role: "tool", text: "Read", ts: null },
    { seq: 3, role: "assistant", text: "继续搜索", ts: null, assistantPhase: "commentary" },
    { seq: 4, role: "tool", text: "Search", ts: null, result: "搜索命中配置文件" },
  ];
  const finalAnswer: Message = { seq: 5, role: "assistant", text: "检查完成", ts: null, assistantPhase: "final_answer" };

  it("automatically folds a group after the user closes tool details during a live update", async () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "检查项目", ts: null },
      { seq: 2, role: "tool", text: "Read", ts: null, result: "已读取配置文件" },
    ];
    await renderTimeline(messages, true);
    const detailsButton = (label: string) => container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!;
    await act(async () => detailsButton(i18n.t("chat.toolCallExpand")).click());
    expect(visibleText()).toContain("已读取配置文件");

    const updated: Message[] = [...messages, { seq: 3, role: "tool", text: "Search", ts: null }];
    await renderTimeline(updated, true);
    expect(visibleText()).toContain("Search");
    await act(async () => detailsButton(i18n.t("chat.toolCallCollapse")).click());
    expect(visibleText()).not.toContain("已读取配置文件");

    await renderTimeline([...updated, finalAnswer], false);
    expect(container.querySelector("button[aria-expanded]")?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).toContain("检查完成");
  });

  it("keeps an explicitly opened second tool group and its result visible after the groups merge", async () => {
    await renderTimeline(separateToolGroups, true);
    const searchRow = container.querySelector('[data-index="3"]')!;
    const group = searchRow.querySelector<HTMLButtonElement>("button[aria-expanded]")!;
    expect(group.getAttribute("aria-expanded")).toBe("true");
    await act(async () => group.click());
    expect(group.getAttribute("aria-expanded")).toBe("false");
    await act(async () => group.click());
    expect(group.getAttribute("aria-expanded")).toBe("true");
    const details = searchRow.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t("chat.toolCallExpand")}"]`)!;
    await act(async () => details.click());
    expect(visibleText()).toContain("搜索命中配置文件");

    await renderTimeline([...separateToolGroups, finalAnswer], false);
    const merged = container.querySelector('[data-index="1"]')!;
    expect(merged.querySelector("button[aria-expanded]")?.getAttribute("aria-expanded")).toBe("true");
    expect(visibleText()).toContain("Read");
    expect(visibleText()).toContain("Search");
    expect(visibleText()).toContain("搜索命中配置文件");
    expect(visibleText()).toContain("检查完成");
  });

  it("automatically folds merged groups when neither group was manually expanded", async () => {
    await renderTimeline(separateToolGroups, true);
    expect(visibleText()).toContain("Search");
    await renderTimeline([...separateToolGroups, finalAnswer], false);
    const merged = container.querySelector('[data-index="1"]')!;
    expect(merged.querySelector("button[aria-expanded]")?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).not.toContain("Search");
    expect(visibleText()).toContain("检查完成");
  });

  it.each([
    { action: "keeps the second tool details open", collapseGroup: false, expectedExpanded: "true", resultVisible: true },
    { action: "honors a later click to collapse the second group", collapseGroup: true, expectedExpanded: "false", resultVisible: false },
  ])("$action when the tool groups merge", async ({ collapseGroup, expectedExpanded, resultVisible }) => {
    await renderTimeline(separateToolGroups, true);
    const searchRow = container.querySelector('[data-index="3"]')!;
    const details = searchRow.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t("chat.toolCallExpand")}"]`)!;
    await act(async () => details.click());
    expect(visibleText()).toContain("搜索命中配置文件");
    if (collapseGroup) {
      const group = searchRow.querySelector<HTMLButtonElement>("button[aria-expanded]")!;
      await act(async () => group.click());
      expect(group.getAttribute("aria-expanded")).toBe("false");
    }

    await renderTimeline([...separateToolGroups, finalAnswer], false);
    const merged = container.querySelector('[data-index="1"]')!;
    expect(merged.querySelector("button[aria-expanded]")?.getAttribute("aria-expanded")).toBe(expectedExpanded);
    expect(visibleText().includes("搜索命中配置文件")).toBe(resultVisible);
    expect(visibleText()).toContain("检查完成");
  });

  it("keeps an interrupted history process folded while a new turn starts", async () => {
    const commentary: Message & { assistantPhase: "commentary" } = {
      seq: 2, role: "assistant", text: "上一轮的过程", ts: null, assistantPhase: "commentary",
    };
    const lastCommentary: Message & { assistantPhase: "commentary" } = {
      seq: 5, role: "assistant", text: "上一轮最后的说明", ts: null, assistantPhase: "commentary",
    };
    const messages: Message[] = [
      { seq: 1, role: "user", text: "上一轮请求", ts: null },
      commentary,
      { seq: 3, role: "thinking", text: "上一轮思考", ts: null },
      { seq: 4, role: "tool", text: "Read", ts: null },
      lastCommentary,
      { seq: 6, role: "user", text: "新的请求", ts: null },
    ];

    await renderTimeline(messages, true);
    const oldHeader = container.querySelector<HTMLButtonElement>("button[aria-expanded]");
    expect(oldHeader?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).not.toContain("上一轮的过程");
    expect(visibleText()).toContain("上一轮最后的说明");
    expect(visibleText()).not.toContain("上一轮思考");
    expect(visibleText()).not.toContain("Read");

    await renderTimeline([
      ...messages,
      { seq: 7, role: "thinking", text: "新一轮思考", ts: null, live: true },
    ], true);
    const headers = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")];
    expect(headers.map((header) => header.getAttribute("aria-expanded"))).toEqual(["false", "true"]);
    expect(visibleText()).toContain("上一轮最后的说明");
    expect(visibleText()).not.toContain("上一轮思考");
    expect(visibleText()).not.toContain("Read");
    expect(visibleText()).toContain("新一轮思考");
  });

  it("keeps every process expanded after a multi-stage turn when auto-collapse is off", async () => {
    useChatStore.setState({ thinkingAutoCollapse: false });
    const firstCommentary: Message & { assistantPhase: "commentary" } = {
      seq: 3, role: "assistant", text: "已读取文件", ts: null, assistantPhase: "commentary",
    };
    const partialAnswer: Message & { assistantPhase: "partial_answer" } = {
      seq: 4, role: "assistant", text: "阶段性答复", ts: null, assistantPhase: "partial_answer",
    };
    const secondCommentary: Message & { assistantPhase: "commentary" } = {
      seq: 6, role: "assistant", text: "继续检查结果", ts: null, assistantPhase: "commentary",
    };
    const activeMessages: Message[] = [
      { seq: 1, role: "user", text: "检查项目", ts: null },
      { seq: 2, role: "tool", text: "Read", ts: null },
      firstCommentary,
      partialAnswer,
      { seq: 5, role: "tool", text: "Search", ts: null },
      secondCommentary,
    ];

    await renderTimeline(activeMessages, true);
    const expandedStates = () => [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")]
      .map((header) => header.getAttribute("aria-expanded"));
    expect(expandedStates()).toEqual(["true", "true"]);
    expect(visibleText()).toContain("阶段性答复");

    const finalAnswer: Message & { assistantPhase: "final_answer" } = {
      seq: 7, role: "assistant", text: "最终答复", ts: null, assistantPhase: "final_answer",
    };
    await renderTimeline([...activeMessages, finalAnswer], false);
    expect(expandedStates()).toEqual(["true", "true"]);
    expect(visibleText()).toContain("Read");
    expect(visibleText()).toContain("Search");
    expect(visibleText()).toContain("已读取文件");
    expect(visibleText()).toContain("继续检查结果");
    expect(visibleText()).toContain("阶段性答复");
    expect(visibleText()).toContain("最终答复");
  });

  it("keeps the active process open across a hidden auto-compaction resume prompt", async () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "检查项目", ts: null },
      { seq: 2, role: "tool", text: "Read", ts: null },
    ];
    await renderTimeline(messages, true);
    expect(container.querySelector<HTMLButtonElement>("button[aria-expanded]")?.getAttribute("aria-expanded")).toBe("true");
    expect(visibleText()).toContain("Read");

    const resumeText = i18n.t("chat.autoCompactResume");
    await renderTimeline([
      ...messages,
      { seq: 3, role: "user", text: resumeText, ts: null },
      { seq: 4, role: "thinking", text: "继续检查结果", ts: null, live: true },
    ], true);

    const headers = [...container.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")];
    expect(headers).toHaveLength(1);
    expect(headers[0].getAttribute("aria-expanded")).toBe("true");
    expect(visibleText()).toContain("Read");
    expect(visibleText()).toContain("继续检查结果");
    expect(visibleText()).not.toContain(resumeText);
  });

  it("keeps another engine's assistant message visible outside its folded process", async () => {
    const assistant: Message & { assistantPhase: "commentary" } = {
      seq: 2, role: "assistant", text: "其他引擎的独立说明", ts: null, assistantPhase: "commentary",
    };
    await renderTimeline([
      { seq: 1, role: "user", text: "检查项目", ts: null },
      assistant,
      { seq: 3, role: "thinking", text: "其他引擎的思考", ts: null },
      { seq: 4, role: "tool", text: "Read", ts: null },
      { seq: 5, role: "assistant", text: "其他引擎的最终答复", ts: null },
    ], false, "claude");

    expect(container.querySelector<HTMLButtonElement>("button[aria-expanded]")?.getAttribute("aria-expanded")).toBe("false");
    expect(visibleText()).toContain("其他引擎的独立说明");
    expect(visibleText()).toContain("其他引擎的最终答复");
    expect(visibleText()).not.toContain("其他引擎的思考");
  });
});

describe("process run fold timing", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    useChatStore.setState({ thinkingAutoCollapse: true });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState({ thinkingAutoCollapse: true });
  });

  it.each(["compaction", "hidden resume"])("keeps a folded run folded on remount across a %s", async (boundary) => {
    // A marker stays in the same request. A hidden resume starts a new one,
    // but tools on either side of it still share a single process panel.
    const first: Message[] = [
      { seq: 1, role: "user", text: "看一下日志", ts: null },
      { seq: 2, role: "tool", text: "read · app.log", ts: null },
      ...(boundary === "compaction"
        ? [{ seq: 3, role: COMPACT_SUMMARY_ROLE, text: "## 目标", ts: null }]
        : [
            { seq: 3, role: "user", text: i18n.t("chat.autoCompactResume"), ts: null },
            { seq: 4, role: "tool", text: "read · details.log", ts: null },
          ]),
      { seq: 5, role: "assistant", text: "日志里是空指针。", ts: null },
    ];
    const renderSession = async (messages: Message[], streaming: boolean) => {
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
    const header = () => {
      const panels = container.querySelectorAll("button[aria-expanded]");
      expect(panels).toHaveLength(1);
      return panels[0];
    };

    await renderSession(first, false);
    expect(header().getAttribute("aria-expanded")).toBe("false");

    // 重挂（虚拟滚动 / 切回会话）时正处于第二轮流式：上一轮这一组仍是
    // 「已有回答」，挂载后的初始态必须还是折叠。
    await act(async () => root.unmount());
    root = createRoot(container);
    await renderSession(
      [
        ...first,
        { seq: 6, role: "user", text: "继续", ts: null },
        { seq: 7, role: "assistant", text: "第二轮正在跑", ts: null, live: true },
      ],
      true,
    );
    expect(header().getAttribute("aria-expanded")).toBe("false");
  });

  it("keeps a running process open and folds it only when answer text follows", async () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "做一下", ts: null },
      { seq: 2, role: "thinking", text: "先看文件", ts: null, live: true },
      { seq: 3, role: "tool", text: "Read", ts: null },
    ];
    const renderSession = async (next: Message[]) => {
      await act(async () => {
        root.render(
          <MessageTimeline
            session={{ ...EMPTY_SESSION, messages: next, streaming: true }}
            streaming
            onLoadEarlier={() => {}}
            workspacePath="/ws"
          />,
        );
      });
    };
    const header = () => container.querySelector("button[aria-expanded]");

    await renderSession(messages);
    expect(header()!.getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).toContain("先看文件");

    // Thinking settled at the tool boundary, but no answer text yet: keep open.
    await renderSession([...messages.slice(0, 2), { ...messages[2] }]);
    expect(header()!.getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).toContain("先看文件");

    // Assistant text appears after the run: now fold.
    await renderSession([
      ...messages,
      { seq: 4, role: "assistant", text: "答复", ts: null, live: true },
    ]);
    expect(header()!.getAttribute("aria-expanded")).toBe("false");
    expect(container.textContent).toContain("答复");

    // The next turn's process run opens; the previous turn's answer text must
    // not keep marking the new run as answered.
    await renderSession([
      ...messages,
      { seq: 4, role: "assistant", text: "答复", ts: null },
      { seq: 5, role: "user", text: "再改一下", ts: null },
      { seq: 6, role: "thinking", text: "第二轮分析", ts: null, live: true },
    ]);
    expect(
      [...container.querySelectorAll("button[aria-expanded]")].map((button) =>
        button.getAttribute("aria-expanded"),
      ),
    ).toEqual(["false", "true"]);
    expect(container.textContent).toContain("第二轮分析");
  });
});

describe("scroll position preservation and modal dialog cleanup across tab switches", () => {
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
  });

  const makeMessages = (count: number): Message[] =>
    Array.from({ length: count }, (_, i) => ({
      seq: i + 1,
      role: i % 2 === 0 ? "user" : "assistant",
      text: `message ${i + 1}`,
      ts: null,
    }));

  function configureScrollBox(el: HTMLDivElement, scrollHeight: number, clientHeight = 500) {
    Object.defineProperty(el, "scrollHeight", { configurable: true, value: scrollHeight });
    Object.defineProperty(el, "clientHeight", { configurable: true, value: clientHeight });
  }

  it("preserves a scrolled-up reading position across keep-alive hide/reveal and starts at tail after LRU unmount", async () => {
    const session: SessionState = { ...EMPTY_SESSION, messages: makeMessages(20) };
    const renderView = async (visible: boolean, nextSession = session) => {
      await act(async () => {
        root.render(
          <MessageTimeline
            session={nextSession}
            streaming={false}
            onLoadEarlier={() => {}}
            workspacePath="/ws"
            visible={visible}
          />,
        );
      });
    };

    await renderView(true);
    const scroller = container.querySelector<HTMLDivElement>(".overflow-y-auto")!;
    configureScrollBox(scroller, 3000, 500);

    // User scrolls up away from the tail to y = 420.
    await act(async () => {
      scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -120, bubbles: true }));
      scroller.scrollTop = 420;
    });

    // Hide tab (switch away), simulate an external browser reset to 0 while hidden, then reveal.
    await renderView(false);
    scroller.scrollTop = 0;
    await renderView(true);
    expect(scroller.scrollTop).toBe(420);

    // Unmount (simulates LRU eviction) and remount: lands at the tail instead of a stale pixel offset.
    await act(async () => root.render(null));
    await renderView(true);
    const remountedScroller = container.querySelector<HTMLDivElement>(".overflow-y-auto")!;
    configureScrollBox(remountedScroller, 3000, 500);
    await renderView(false);
    await renderView(true);
    expect(remountedScroller.scrollTop).toBe(2500);
  });

  it("closes an open PlanReviewCard modal dialog when the timeline becomes hidden", async () => {
    const planMessage: Message = {
      seq: 1,
      role: "plan_review",
      text: "",
      ts: null,
      planReview: {
        planId: "plan-1",
        engine: "claude",
        sessionId: "s-1",
        workspacePath: "/ws",
        runId: "run-1",
        revision: 1,
        title: "Refactor plan",
        content: "# Refactor\n\nStep 1",
        contentHash: "abc",
        complete: true,
        reviewKind: "native_request",
        nativePlanId: "native-1",
        execPermission: "auto",
        status: "awaiting_review",
        execution: "not_started",
        decision: null,
        decisionIntentAt: null,
        appliedAt: null,
        createdAt: 1,
        updatedAt: 1,
        supersededBy: null,
      },
    };
    const session: SessionState = { ...EMPTY_SESSION, messages: [planMessage] };
    const renderView = async (visible: boolean) => {
      await act(async () => {
        root.render(
          <MessageTimeline
            session={session}
            streaming={false}
            onLoadEarlier={() => {}}
            workspacePath="/ws"
            visible={visible}
          />,
        );
      });
    };

    await renderView(true);
    const viewFullBtn = Array.from(container.querySelectorAll("button")).find((btn) =>
      btn.textContent?.includes(i18n.t("chat.planReviewViewFull")),
    );
    expect(viewFullBtn).toBeDefined();
    await act(async () => {
      viewFullBtn!.click();
    });
    expect(container.querySelector("dialog")).not.toBeNull();

    // Hiding the timeline must close/unmount the modal dialog so the page never goes inert.
    await renderView(false);
    expect(container.querySelector("dialog")).toBeNull();
  });
});
