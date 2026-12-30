import "./timeline-test-harness";
import { RevertTurnDialog } from "./RevertTurnDialog";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MessageRow, MessageTimeline } from "./MessageTimeline";
import { useChatStore } from "../store";
import type { Message } from "@/lib/ipc";
import { EMPTY_SESSION } from "../store/stream";
import { sha256Hex } from "@/lib/sha256";
import i18n from "@/lib/i18n";
import { COMPACT_SUMMARY_ROLE } from "../internal-rows";

/** 真实行模型将每轮最后一条助手回复关联到该轮用户消息。
 * 缺少锚点时不展示分叉入口。已定位但不可用时保留入口并给出原因。 */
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

/** 用户气泡上的编辑/撤回入口（真实行构建）。
 *
 *  跟分叉入口刻意不同：编辑/撤回挂在**每条用户消息**自己身上（不按
 *  "本轮最后一段才显示"那套门槛），点击只打开确认框（`pendingRevert`），
 *  不直接调用 revertTurn——那是会动工作区文件的操作，需要用户在确认框
 *  里点一次"确定"才真的执行（见 ChatPageDialogs 的 ConfirmDialog）。 */
describe("edit/revert entry on the user bubble", () => {
  let container: HTMLDivElement;
  let root: Root;
  const TAB = { engine: "claude", sessionId: "s-1", workspacePath: "/ws" };
  // 两轮对话：第二轮的用户消息才有「前一轮」可以当撤回/编辑的分叉点。
  const twoTurns: Message[] = [
    { seq: 1, role: "user", text: "第一轮提问", ts: null },
    { seq: 2, role: "assistant", text: "第一轮回复", ts: null },
    { seq: 3, role: "user", text: "第二轮提问", ts: null },
    { seq: 4, role: "assistant", text: "第二轮回复", ts: null },
  ];

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    useChatStore.setState({
      active: TAB,
      sessions: [{ ...TAB, title: "甲会话" } as never],
      pendingRevert: null,
    });
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState({ active: null, sessions: [], pendingRevert: null });
  });

  async function renderTimeline(messages = twoTurns) {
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
  }

  function editButtons(): HTMLButtonElement[] {
    return [...container.querySelectorAll<HTMLButtonElement>("button[aria-label='编辑']")];
  }
  function revertButtons(): HTMLButtonElement[] {
    return [...container.querySelectorAll<HTMLButtonElement>("button[aria-label='撤回']")];
  }

  it("每条用户消息各有一对编辑/撤回按钮，不止本轮最后一段才有（跟分叉入口不同）", async () => {
    await renderTimeline();
    expect(editButtons()).toHaveLength(2);
    expect(revertButtons()).toHaveLength(2);
  });

  it("shows the turn's file list and warns about summary and sibling sessions before confirmation", async () => {
    await act(async () => {
      useChatStore.setState({
        openTabs: [TAB, { ...TAB, sessionId: "parallel" }],
        streamingByKey: { "claude/parallel": true },
        pendingRevert: {
          ...TAB, mode: "revert", text: "第二轮提问", images: [],
          turnAnchor: { userTextSha256: sha256Hex("第二轮提问"), seqHint: 3 }, forkAnchor: null,
        },
        revertPreview: {
          context: { kind: "summary", messages: twoTurns.slice(0, 2), continuation: "summary" },
          files: { available: true, incomplete: true, otherRunning: false, files: [".env"], conflicts: ["later.ts"] },
        },
      });
      root.render(<RevertTurnDialog composerInputRef={{ current: null }} />);
    });
    expect(document.body.textContent).toContain(i18n.t("chat.revertFileScope"));
    expect(document.body.textContent).toContain(i18n.t("chat.revertSummaryWarning"));
    expect(document.body.textContent).toContain(i18n.t("chat.revertSiblingRunning"));
    expect([...document.body.querySelectorAll("li")].map((node) => node.textContent)).toEqual([".env", "later.ts"]);
    await act(async () => useChatStore.setState({ openTabs: [], streamingByKey: {} }));
  });

  it("opens the first turn with its own anchor and no native fork anchor", async () => {
    await renderTimeline();
    const [firstEdit] = editButtons();
    expect(firstEdit.disabled).toBe(false);
    expect(firstEdit.getAttribute("aria-disabled")).toBeNull();
    await act(async () => firstEdit.click());
    expect(useChatStore.getState().pendingRevert).toMatchObject({
      mode: "edit", forkAnchor: null,
      turnAnchor: { userTextSha256: sha256Hex("第一轮提问"), seqHint: 1, tailOccurrence: 0 },
    });
  });

  it("点第二轮的「撤回」打开确认框，锚点方向正确（截断点是前一轮，不是自己）", async () => {
    await renderTimeline();
    const [, secondRevert] = revertButtons();
    expect(secondRevert.disabled).toBe(false);

    await act(async () => secondRevert.click());

    const pending = useChatStore.getState().pendingRevert;
    expect(pending).toMatchObject({
      engine: "claude",
      sessionId: "s-1",
      workspacePath: "/ws",
      mode: "revert",
      text: "第二轮提问",
    });
    // forkAnchor（截断点）必须是第一轮的锚点，turnAnchor 是第二轮自己的。
    expect(pending?.forkAnchor).toEqual({
      userTextSha256: sha256Hex("第一轮提问"),
      seqHint: 1,
      tailOccurrence: 0,
    });
    expect(pending?.turnAnchor).toEqual({
      userTextSha256: sha256Hex("第二轮提问"),
      seqHint: 3,
      tailOccurrence: 0,
    });
    // 点撤回本身只是打开确认框（设入 pendingRevert），还没真正执行。
  });

  it("点第二轮的「编辑」打开确认框，mode 为 edit", async () => {
    await renderTimeline();
    const [, secondEdit] = editButtons();

    await act(async () => secondEdit.click());

    expect(useChatStore.getState().pendingRevert?.mode).toBe("edit");
    expect(useChatStore.getState().pendingRevert?.text).toBe("第二轮提问");
  });

  it("allows editing and reverting an image-only turn", async () => {
    const imageOnly: Message[] = [
      { seq: 1, role: "user", text: "第一轮", ts: null },
      { seq: 2, role: "assistant", text: "第一轮回复", ts: null },
      { seq: 3, role: "user", text: "", images: ["a.png"], ts: null },
      { seq: 4, role: "assistant", text: "第二轮回复", ts: null },
    ];
    await renderTimeline(imageOnly);
    expect(editButtons()).toHaveLength(2);
    expect(revertButtons()).toHaveLength(2);
    await act(async () => editButtons()[1].click());
    expect(useChatStore.getState().pendingRevert).toMatchObject({
      mode: "edit", images: ["a.png"], turnAnchor: { userTextSha256: sha256Hex("") },
    });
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
