import "./timeline-test-harness";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SendFollowContext, type PrepareFollow } from "./send-follow";
import { MessageTimeline } from "./MessageTimeline";
import { useChatStore } from "../store";
import type { Message } from "@/lib/ipc";
import { EMPTY_SESSION, type SessionState } from "../store/stream";
import i18n from "@/lib/i18n";
import { COMPACT_SUMMARY_ROLE } from "../internal-rows";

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

  function configureScrollBox(el: HTMLElement, scrollHeight: number, clientHeight = 500) {
    Object.defineProperty(el, "scrollHeight", { configurable: true, value: scrollHeight });
    Object.defineProperty(el, "clientHeight", { configurable: true, value: clientHeight });
  }

  it("only resumes for the current local acknowledgement, even when a turn starts in a hidden tab", () => {
    const follow = { current: null as PrepareFollow | null };
    const messages = makeMessages(8);
    const render = (started: number | null, visible = true, rows = messages) => {
      act(() => root.render(
        <SendFollowContext.Provider value={follow}>
          <MessageTimeline
            session={{ ...EMPTY_SESSION, messages: rows, turnStartedAt: started }}
            streaming={started !== null}
            visible={visible}
            onLoadEarlier={() => {}}
            workspacePath="/ws"
          />
        </SendFollowContext.Provider>,
      ));
    };
    render(null);
    const el = container.querySelector("[data-virtual-inner]")!.parentElement!;
    configureScrollBox(el, 3000);
    act(() => { el.dispatchEvent(new WheelEvent("wheel", { deltaY: -100 })); });
    el.scrollTop = 420;
    render(10); // Observed activity, no local send.
    expect(el.scrollTop).toBe(420);
    render(null);
    render(null, false);
    render(20, false);
    render(20);
    expect(el.scrollTop).toBe(420);

    render(null);
    let accept: ReturnType<PrepareFollow>;
    act(() => { accept = follow.current!(); });
    render(30, true, makeMessages(9)); // Optimistic row.
    expect(el.scrollTop).toBe(420);
    render(null); // Rejected and withdrawn.
    expect(el.scrollTop).toBe(420);
    let retry: ReturnType<PrepareFollow>;
    act(() => { retry = follow.current!(); });
    render(40, true, makeMessages(9));
    act(() => accept?.()); // Stale completion.
    expect(el.scrollTop).toBe(420);
    act(() => retry!());
    expect(el.scrollTop).toBe(2500);
    configureScrollBox(el, 3400);
    render(40, true, makeMessages(10));
    expect(el.scrollTop).toBe(2900);
    act(() => { el.dispatchEvent(new WheelEvent("wheel", { deltaY: -100 })); });
    el.scrollTop = 1850;
    render(40, true, makeMessages(11));
    expect(el.scrollTop).toBe(1850);
  });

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

import { SessionScope } from "../split/session-scope";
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
