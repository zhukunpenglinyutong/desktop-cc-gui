import { applyStreamParts } from "../store/stream";
import { buildRows, createTimelineRowsBuilder } from "./timeline-rows";
import "./timeline-test-harness";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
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

it("patches only live timeline rows while preserving interleaved thinking and assistant output", () => {
  const build = createTimelineRowsBuilder();
  const start: Message[] = [
    { seq: 1, role: "user", text: "Earlier", ts: null },
    { seq: 2, role: "assistant", text: "Finished", ts: null },
    { seq: 3, role: "user", text: "Follow-up", ts: null },
    { seq: 4, role: "tool", text: "Read", ts: null },
    { seq: 5, role: "thinking", text: "Reason", ts: null, live: true },
    { seq: 6, role: "assistant", text: "\ud83d", ts: null, live: true },
  ];
  const initial = build(start);
  const visible = applyStreamParts(start, [
    { kind: "delta", text: "\ude04" },
    { kind: "thinking", text: "🤔" },
  ], null);
  const first = build(visible);
  expect(first.rows).toEqual(buildRows(visible));
  expect(first.structure).not.toBe(initial.structure);
  const growing = applyStreamParts(visible, [
    { kind: "delta", text: "你好 🧪" },
    { kind: "thinking", text: "…" },
  ], null);
  const next = build(growing);
  expect(next.rows).toEqual(buildRows(growing));
  expect(next.structure).toBe(first.structure);
  expect(next.rows[1]).toBe(initial.rows[1]);
});
