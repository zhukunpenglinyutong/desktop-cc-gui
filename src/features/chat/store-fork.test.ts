import { WS, resetStore, engineDeps } from "./chat-store-test-fixture";
import { sha256Hex } from "@/lib/sha256";
import { REWIND_ATTACHMENTS_ID, REWIND_CONTEXT_ID, promptStringBytes } from "./store/rewind-context";
import { clearSelectedBot, freezeSelectedBotBlock, getSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION, runRouting } from "./store/stream";
import { ipc, type Message, type ForkPlan, type SessionMeta } from "@/lib/ipc";
import { pluginBus, resetPluginBusForTests, SESSION_ACTIVATED_TOPIC } from "@/features/plugins/runtime/events";
import { useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import { startPluginChatRun, interruptPluginChatRun } from "@/features/plugins/runtime/session-run-bridge";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";

describe("forkSession", () => {
  const SRC = "11111111-2222-4333-8444-555555555555";

  it("appends a new tab and activates it, keeping the source tab", async () => {
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      activeEngine: "claude",
      // 分支标题的来源：会话目录里的这条（`customTitle` 优先）。
      sessions: [
        {
          engine: "claude",
          sessionId: SRC,
          workspacePath: WS,
          title: "甲会话",
        } as never,
      ],
      bySession: {},
    });

    await useChatStore.getState().forkSession("claude", SRC, WS);

    const s = useChatStore.getState();
    // 原会话仍在（不能被替换掉，否则用户回不去）。
    expect(s.openTabs.some((t) => t.sessionId === SRC)).toBe(true);
    // 新分支页签真的加进来了，并且是当前激活项。
    expect(s.openTabs).toHaveLength(2);
    const forkTab = s.openTabs.find((t) => t.sessionId === "target-session");
    expect(forkTab).toBeDefined();
    expect(s.active?.sessionId).toBe("target-session");
    // 标题由后端生成（`<来源标题> (fork #N)`），前端不再传标题，也无需自己查重。
    expect(ipc.forkSession).toHaveBeenCalledWith("claude", SRC, null);
    expect(s.actionError).toBeFalsy();
  });

  it("opens the branch in the workspace the backend reports, not blindly the source's", async () => {
    // 后端可能把分支落在**另一个**工作区（Claude 按"源转录本所在目录"找文件）。
    // 这个字段一旦被前端忽略，页签会指向源会话的工作区，而转录本在别处——用户看到
    // 的分支就是空的历史。默认 mock 不返回 `workspacePath`，所以只覆盖了回退分支；
    // 这里显式覆盖"后端给了不同工作区"的那条路。
    vi.mocked(ipc.forkSession).mockResolvedValueOnce({
      sourceSessionId: SRC,
      sourceEngine: "claude",
      targetSessionId: "target-elsewhere",
      workspacePath: "D:/some/other/workspace",
      atTip: false,
      keepRecords: 6,
      sourceTitle: "甲会话",
    });
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      activeEngine: "claude",
      sessions: [
        { engine: "claude", sessionId: SRC, workspacePath: WS, title: "甲会话" } as never,
      ],
      bySession: {},
    });

    await useChatStore.getState().forkSession("claude", SRC, WS);

    const s = useChatStore.getState();
    const forkTab = s.openTabs.find((t) => t.sessionId === "target-elsewhere");
    expect(forkTab?.workspacePath).toBe("D:/some/other/workspace");
    expect(s.active?.workspacePath).toBe("D:/some/other/workspace");
  });

  it("reports a fork failure with the fork-specific message", async () => {
    vi.mocked(ipc.forkSession).mockRejectedValueOnce(new Error("boom"));
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      actionError: null,
    });

    await useChatStore.getState().forkSession("claude", SRC, WS);

    const s = useChatStore.getState();
    // 失败要说清是"创建分支"失败，而不是丢一句原始错误。
    expect(s.actionError).toContain("boom");
    expect(s.actionError).not.toBe("boom");
    // 失败不动原会话、不加页签。
    expect(s.openTabs).toHaveLength(1);
    expect(s.active?.sessionId).toBe(SRC);
  });

  it("does not report a fork failure when only reading the branch history fails", async () => {
    // 分叉本身已经成功（分支文件 + sessions 行都落地了），只有后续"把历史读进
    // 时间线"失败。这时报「创建分支失败」会让用户以为白点了一次，而分支其实
    // 已经存在、页签也开好了。
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      actionError: null,
      bySession: {},
      forkingByKey: {},
    });
    const selectSpy = vi
      .spyOn(useChatStore.getState(), "selectSession")
      .mockRejectedValueOnce(new Error("read failed"));
    const errorSpy = vi.spyOn(console, "error").mockImplementation(() => {});

    await useChatStore.getState().forkSession("claude", SRC, WS);

    const s = useChatStore.getState();
    expect(s.actionError).toBeFalsy();
    // 分支页签已经在了 —— 证明分叉确实成功。
    expect(s.openTabs.some((t) => t.sessionId === "target-session")).toBe(true);
    // 防重入标记也要清掉，否则入口永远停在"进行中"。
    expect(s.forkingByKey[`claude/${SRC}`]).toBeUndefined();
    selectSpy.mockRestore();
    errorSpy.mockRestore();
  });

  it("ignores a second fork of the same session while the first is in flight", async () => {
    vi.mocked(ipc.forkSession).mockClear();
    let releaseFork!: (plan: ForkPlan) => void;
    vi.mocked(ipc.forkSession).mockImplementationOnce(
      () =>
        new Promise<ForkPlan>((resolve) => {
          releaseFork = resolve;
        }),
    );
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      bySession: {},
      forkingByKey: {},
    });

    const first = useChatStore.getState().forkSession("claude", SRC, WS);
    const second = useChatStore.getState().forkSession("claude", SRC, WS);

    // 防重入：双击不该建出两个分支（后端各自分配标题编号，用户拿到两条看起来
    // 一样的会话）。第二次点击直接丢弃。
    expect(ipc.forkSession).toHaveBeenCalledTimes(1);
    // 在飞期间入口显示"进行中"（按钮据此置灰）。
    expect(useChatStore.getState().forkingByKey[`claude/${SRC}`]).toBe(true);

    releaseFork({
      sourceSessionId: SRC,
      sourceEngine: "claude",
      targetSessionId: "target-session",
      atTip: true,
      sourceTitle: "甲会话",
    });
    await Promise.all([first, second]);

    expect(useChatStore.getState().forkingByKey[`claude/${SRC}`]).toBeUndefined();
    expect(useChatStore.getState().openTabs).toHaveLength(2);
  });

  it("clears the in-flight mark when the fork fails", async () => {
    vi.mocked(ipc.forkSession).mockClear();
    vi.mocked(ipc.forkSession).mockRejectedValueOnce(new Error("boom"));
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      forkingByKey: {},
    });

    await useChatStore.getState().forkSession("claude", SRC, WS);

    // 失败也要解锁，否则入口会永远停在"进行中"。
    expect(useChatStore.getState().forkingByKey[`claude/${SRC}`]).toBeUndefined();
  });

  it("announces the new session to plugins exactly once", async () => {
    // 该主题是**保留**主题：晚订阅者会先收到上一次的值（回声），先清干净再订阅，
    // 否则数到的是上一条测试留下的那一次。
    resetPluginBusForTests();
    const seen: { engine: string | null; sessionId: string | null }[] = [];
    const dispose = pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) =>
      seen.push(data as { engine: string | null; sessionId: string | null }),
    );
    try {
      useChatStore.setState({
        openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
        active: { engine: "claude", sessionId: SRC, workspacePath: WS },
        forkingByKey: {},
      });

      await useChatStore.getState().forkSession("claude", SRC, WS);

      // selectSession 每次都广播；forkSession 里再补发一次就是同一件事说两遍。
      expect(seen.filter((event) => event.sessionId === "target-session")).toHaveLength(1);
    } finally {
      dispose();
      resetPluginBusForTests();
    }
  });
});

describe("revertTurn", () => {
  const SRC = "11111111-2222-4333-8444-555555555555";
  const TURN_ANCHOR = { userTextSha256: "turn-hash", seqHint: 5 };
  const FORK_ANCHOR = { userTextSha256: "prev-turn-hash", seqHint: 3 };

  it("原地把源标签页换成新分支（不像 forkSession 继续对话那样追加一个新标签页）", async () => {
    useChatStore.setState({
      openTabs: [
        { engine: "claude", sessionId: "other", workspacePath: WS },
        { engine: "claude", sessionId: SRC, workspacePath: WS },
      ],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      activeEngine: "claude",
      sessions: [
        { engine: "claude", sessionId: SRC, workspacePath: WS, title: "甲会话" } as never,
      ],
      bySession: {},
      forkingByKey: {},
      actionError: null,
    });

    const result = await useChatStore
      .getState()
      .revertTurn("claude", SRC, WS, TURN_ANCHOR, FORK_ANCHOR);

    const s = useChatStore.getState();
    // Fork 的截断点必须是「目标这一轮之前」的锚点，不是目标自己的锚点。
    expect(ipc.forkSession).toHaveBeenCalledWith("claude", SRC, { ...FORK_ANCHOR, rewindBefore: { userTextSha256: TURN_ANCHOR.userTextSha256 } }, true);
    // 原地换页签：标签页数量不变，源会话的位置被新分支顶替，另一条标签页不受影响。
    expect(s.openTabs).toHaveLength(2);
    expect(s.openTabs.some((t) => t.sessionId === SRC)).toBe(false);
    expect(s.openTabs.some((t) => t.sessionId === "other")).toBe(true);
    expect(s.openTabs.some((t) => t.sessionId === "target-session")).toBe(true);
    expect(s.active?.sessionId).toBe("target-session");
    // 文件还原按「原始会话」查找，不是刚切过去的新分支。
    expect(ipc.restoreTurnFiles).toHaveBeenCalledWith("claude", SRC, WS, TURN_ANCHOR, [".env"]);
    expect(result).toEqual({ reverted: [], conflicts: [] });
    expect(s.actionError).toBeFalsy();
  });

  it("源标签页已经被关掉时退化成追加 + 激活，不丢失这次撤回", async () => {
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: "other", workspacePath: WS }],
      active: { engine: "claude", sessionId: "other", workspacePath: WS },
      activeEngine: "claude",
      sessions: [],
      bySession: {},
      forkingByKey: {},
      actionError: null,
    });

    await useChatStore.getState().revertTurn("claude", SRC, WS, TURN_ANCHOR, FORK_ANCHOR);

    const s = useChatStore.getState();
    expect(s.openTabs).toHaveLength(2);
    expect(s.openTabs.some((t) => t.sessionId === "target-session")).toBe(true);
    // 跟 forkSession 一样，新分支总是被激活——用户点撤回就是要立刻看到结果。
    expect(s.active?.sessionId).toBe("target-session");
  });

  it("撤回进行中关闭源标签页后，完成时不重新打开任何标签页", async () => {
    let resolveFork!: (plan: ForkPlan) => void;
    vi.mocked(ipc.restoreTurnFiles).mockClear();
    vi.mocked(ipc.forkSession).mockImplementationOnce(() => new Promise((resolve) => { resolveFork = resolve; }));
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      forkingByKey: {}, actionError: null,
    });
    const pending = useChatStore.getState().revertTurn("claude", SRC, WS, TURN_ANCHOR, FORK_ANCHOR);
    await vi.waitFor(() => expect(resolveFork).toBeTypeOf("function"));
    useChatStore.setState({ openTabs: [], active: null });
    resolveFork({ sourceSessionId: SRC, sourceEngine: "claude", targetSessionId: "target-session", atTip: true, sourceTitle: "源" });
    expect(await pending).toBeNull();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(useChatStore.getState().active).toBeNull();
    expect(useChatStore.getState().forkingByKey[`claude/${SRC}`]).toBeUndefined();
  });

  it("Fork 本身失败时返回 null，不换页签、不碰文件", async () => {
    vi.mocked(ipc.forkSession).mockRejectedValueOnce(new Error("boom"));
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      forkingByKey: {},
      actionError: null,
    });
    vi.mocked(ipc.restoreTurnFiles).mockClear();

    const result = await useChatStore
      .getState()
      .revertTurn("claude", SRC, WS, TURN_ANCHOR, FORK_ANCHOR);

    expect(result).toBeNull();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    const s = useChatStore.getState();
    expect(s.openTabs).toHaveLength(1);
    expect(s.openTabs[0].sessionId).toBe(SRC);
    expect(s.actionError).toContain("boom");
  });

  it("文件还原报冲突时写 actionError，但撤回本身（会话层面）仍算成功", async () => {
    vi.mocked(ipc.restoreTurnFiles).mockResolvedValueOnce({
      reverted: ["a.ts"],
      conflicts: ["b.ts", "c.ts"],
    });
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      sessions: [],
      bySession: {},
      forkingByKey: {},
      actionError: null,
    });

    const result = await useChatStore
      .getState()
      .revertTurn("claude", SRC, WS, TURN_ANCHOR, FORK_ANCHOR);

    const s = useChatStore.getState();
    // 会话已经换过去了——冲突不回滚已经成功的那部分。
    expect(s.openTabs.some((t) => t.sessionId === "target-session")).toBe(true);
    expect(result).toEqual({ reverted: ["a.ts"], conflicts: ["b.ts", "c.ts"] });
    expect(s.actionError).toContain("2");
  });

  it("文件还原调用本身抛错时不算整体失败，只报告，且不影响已完成的会话撤回", async () => {
    vi.mocked(ipc.restoreTurnFiles).mockRejectedValueOnce(new Error("disk full"));
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      sessions: [],
      bySession: {},
      forkingByKey: {},
      actionError: null,
    });

    const result = await useChatStore
      .getState()
      .revertTurn("claude", SRC, WS, TURN_ANCHOR, FORK_ANCHOR);

    const s = useChatStore.getState();
    expect(s.openTabs.some((t) => t.sessionId === "target-session")).toBe(true);
    expect(result).toEqual({ reverted: [], conflicts: [] });
    expect(s.actionError).toContain("disk full");
  });

  it("跟 forkSession 共用同一把锁：同一会话的撤回和继续对话不能同时跑", async () => {
    vi.mocked(ipc.forkSession).mockClear();
    let releaseFork!: (plan: ForkPlan) => void;
    vi.mocked(ipc.forkSession).mockImplementationOnce(
      () =>
        new Promise<ForkPlan>((resolve) => {
          releaseFork = resolve;
        }),
    );
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      bySession: {},
      forkingByKey: {},
    });

    const revertPromise = useChatStore
      .getState()
      .revertTurn("claude", SRC, WS, TURN_ANCHOR, FORK_ANCHOR);
    const forkPromise = useChatStore.getState().forkSession("claude", SRC, WS);

    await vi.waitFor(() => expect(ipc.forkSession).toHaveBeenCalledTimes(1));

    releaseFork({
      sourceSessionId: SRC,
      sourceEngine: "claude",
      targetSessionId: "target-session",
      atTip: true,
      sourceTitle: "甲会话",
    });
    await Promise.all([revertPromise, forkPromise]);

    expect(useChatStore.getState().forkingByKey[`claude/${SRC}`]).toBeUndefined();
  });
});

describe("universal edit and revert", () => {
  const prompts = [
    { role: "user", seq: 1, text: "earlier question", ts: null },
    { role: "assistant", seq: 2, text: "earlier answer", ts: null },
    { role: "user", seq: 3, text: "replace this turn", ts: null },
    { role: "assistant", seq: 4, text: "discard this answer", ts: null },
  ];
  function openSource(engine: string, messages: Message[] = prompts) {
    const tab = { engine, sessionId: "rewind-source", workspacePath: WS };
    const key = sessionKey(engine, tab.sessionId, WS);
    useChatStore.setState({
      active: tab, activeEngine: engine, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, messages } }, sessions: [],
    });
    const target = messages.findLast((row) => row.role === "user")!;
    return {
      ...tab, mode: "edit" as const, text: target.text, images: [],
      turnAnchor: { seqHint: target.seq, userTextSha256: sha256Hex(target.text), tailOccurrence: 0 },
      forkAnchor: null,
    };
  }
  const nativeAnchor = { userTextSha256: sha256Hex("earlier question"), tailOccurrence: 0 };

  beforeEach(() => {
    resetStore();
    vi.mocked(ipc.sendMessage).mockResolvedValue({ runId: "universal-run", sessionId: null });
    clearSelectedBot(WS, null);
    clearSelectedBot(WS, "rewind-source");
    vi.mocked(ipc.forkSession).mockClear();
    vi.mocked(ipc.previewRewindFork).mockClear();
    vi.mocked(ipc.previewTurnFiles).mockResolvedValue({
      available: true, incomplete: false, otherRunning: false, files: [], conflicts: [],
    });
    vi.mocked(ipc.restoreTurnFiles).mockClear();
  });

  it.each(["claude", "kimi", "grok", "codex", "pi", "omp", "dsh", "agy", "opencode", "qoder", "qoder-cn", "minimax", "codebuddy"])(
    "edits the first turn on %s with empty context",
    async (engine) => {
      const request = openSource(engine, prompts.slice(0, 2));
      await useChatStore.getState().requestRevert(request);
      expect(useChatStore.getState().revertPreview).toMatchObject({ context: { kind: "fresh" } });
      const key = await useChatStore.getState().confirmPendingRevert();
      expect(key).toBe(sessionKey(engine, null, WS));
      expect(useChatStore.getState().drafts[key!]).toBe("earlier question");
      expect(useChatStore.getState().bySession[key!].messages).toEqual([]);
      expect(useChatStore.getState().bySession[key!].continuation).toBeUndefined();
      expect(ipc.forkSession).not.toHaveBeenCalled();
    },
  );

  it("clears the unsent rewind and restores an ordinary displaced draft on New Chat", async () => {
    const request = openSource("omp");
    const key = sessionKey("omp", null, WS);
    const original = { engine: "omp", sessionId: null, workspacePath: WS };
    useChatStore.setState((s) => ({ openTabs: [...s.openTabs, original], drafts: { [key]: "ordinary draft" } }));
    await useChatStore.getState().requestRevert(request);
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().bySession[key].continuation).toContain("earlier answer");
    expect(useChatStore.getState().drafts[key]).toBe("replace this turn");

    useChatStore.getState().closeTab("omp", null, WS);
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(useChatStore.getState().drafts[key]).toBeUndefined();
    useChatStore.getState().startNewChat(WS, "omp");
    expect(useChatStore.getState().drafts[key]).toBe("ordinary draft");
    await useChatStore.getState().send("ordinary question", []);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(vi.mocked(ipc.sendMessage).mock.calls[0][0].promptContributions).toEqual([]);
  });

  it.each(["text and images", "images only"])("parks a closed ordinary draft with %s", async (kind) => {
    const request = openSource("omp");
    const key = sessionKey("omp", null, WS);
    const imageOnly = { images: ["image://ordinary"], previews: {}, error: null };
    useChatStore.getState().startNewChat(WS, "omp");
    useChatStore.setState((s) => ({ composerAttachments: { ...s.composerAttachments, [key]: imageOnly } }));
    if (kind === "text and images") useChatStore.getState().setDraft(key, "ordinary closed text");
    useChatStore.getState().closeTab("omp", null, WS);
    expect(useChatStore.getState().openTabs.some((tab) => tab.sessionId === null)).toBe(false);
    await useChatStore.getState().requestRevert(request);
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().parkedPendingChats[key]?.attachments).toEqual(imageOnly);
    useChatStore.getState().closeTab("omp", null, WS);
    useChatStore.getState().startNewChat(WS, "omp");
    expect(useChatStore.getState().composerAttachments[key]).toEqual(imageOnly);
    expect(useChatStore.getState().drafts[key]).toBe(kind === "text and images" ? "ordinary closed text" : undefined);
  });

  it("isolates assistant presets between the parked composer draft and a summary edit", async () => {
    const request = openSource("omp");
    const sourceBot = { id: "source", name: "Source", avatar: { type: "emoji" as const, value: "🧭" } };
    const draftBot = { id: "draft", name: "Draft", avatar: { type: "emoji" as const, value: "📝" } };
    useChatStore.setState((s) => ({ openTabs: s.openTabs.map((tab) => ({ ...tab, model: "provider/model-from-source" })) }));
    selectSelectedBot(WS, request.sessionId, sourceBot);
    selectSelectedBot(WS, null, draftBot, "omp");
    freezeSelectedBotBlock(WS, request.sessionId, "source frozen instructions");
    freezeSelectedBotBlock(WS, null, "draft frozen instructions", "omp");
    await useChatStore.getState().requestRevert(request);
    expect(useChatStore.getState().revertPreview).toMatchObject({ context: { kind: "summary" } });
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().bySession[sessionKey("omp", null, WS)].requestedModel).toBe("provider/model-from-source");
    expect(getSelectedBot(WS, null, "omp")?.id).toBe("source");
    expect(getSelectedBot(WS, null, "omp")?.block).toBe("source frozen instructions");
    const key = sessionKey("omp", null, WS);
    expect(useChatStore.getState().parkedPendingChats[key]?.selectedBot?.read()?.id).toBe("draft");
    useChatStore.getState().closeTab("omp", null, WS);
    useChatStore.getState().startNewChat(WS, "omp");
    expect(getSelectedBot(WS, null, "omp")?.id).toBe("draft");
    expect(getSelectedBot(WS, null, "omp")?.block).toBe("draft frozen instructions");
    clearSelectedBot(WS, null, "omp");
    clearSelectedBot(WS, request.sessionId, "omp");
  });

  it("isolates an OMP summary-edit bot from a Codex draft and migrates it on send", async () => {
    const request = openSource("omp");
    const ompBot = { id: "omp-bot", name: "OMP", avatar: { type: "emoji" as const, value: "🧭" } };
    selectSelectedBot(WS, request.sessionId, ompBot, "omp");
    freezeSelectedBotBlock(WS, request.sessionId, "OMP PRIVATE ROLE", "omp");
    await useChatStore.getState().requestRevert(request);
    await useChatStore.getState().confirmPendingRevert();
    const ompDraft = sessionKey("omp", null, WS);
    expect(getSelectedBot(WS, null, "omp")?.block).toBe("OMP PRIVATE ROLE");

    useChatStore.getState().startNewChat(WS, "codex");
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "codex-first", sessionId: "codex-native" });
    await useChatStore.getState().send("plain codex", []);
    expect(vi.mocked(ipc.sendMessage).mock.calls.at(-1)?.[0].prompt).toBe("plain codex");
    expect(getSelectedBot(WS, null, "codex")).toBeNull();

    useChatStore.getState().focusTab("omp", null, WS);
    expect(getSelectedBot(WS, null, "omp")?.block).toBe("OMP PRIVATE ROLE");
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "omp-first", sessionId: "omp-native" });
    await useChatStore.getState().send(request.text, []);
    expect(vi.mocked(ipc.sendMessage).mock.calls.at(-1)?.[0].prompt).toContain("OMP PRIVATE ROLE");
    expect(getSelectedBot(WS, "omp-native", "omp")?.block).toBe("OMP PRIVATE ROLE");
    expect(getSelectedBot(WS, null, "omp")).toBeNull();
    expect(useChatStore.getState().openTabs.some((tab) => tab.engine === "omp" && tab.sessionId === "omp-native")).toBe(true);
    expect(useChatStore.getState().drafts[ompDraft]).toBeUndefined();
    clearSelectedBot(WS, "omp-native", "omp");
  });

  it.each(["acknowledgement", "early event", "late event"])("isolates a plugin task and its %s from the summary composer", async (adoption) => {
    const request = openSource("omp");
    await useChatStore.getState().requestRevert(request);
    await useChatStore.getState().confirmPendingRevert();
    const key = sessionKey("omp", null, WS);
    const attachments = { images: ["image://edit"], previews: {}, error: null };
    useChatStore.setState({ composerAttachments: { [key]: attachments } });
    selectSelectedBot(WS, null, { id: "private-bot", name: "Private", avatar: { type: "emoji", value: "🔒" } }, "omp");
    freezeSelectedBotBlock(WS, null, "private frozen preset", "omp");
    const before = useChatStore.getState();
    const sessionEvent = (runId: string) => handleEngineEvents([{
      engine: "omp", runId, sessionId: "plugin-native", seq: 1, kind: "session", data: "plugin-native",
    }], engineDeps());
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async (sent) => {
      if (adoption === "early event") sessionEvent(sent.runId!);
      return { runId: sent.runId!, sessionId: adoption === "acknowledgement" ? "plugin-native" : null };
    });
    const handle = await startPluginChatRun("isolation-test", {
      engine: "omp", workspacePath: WS, prompt: "independent plugin request", providerId: "other-channel", model: "plugin-model",
    });
    if (adoption === "late event") sessionEvent(handle.runId);
    const sent = vi.mocked(ipc.sendMessage).mock.calls.at(-1)?.[0];
    expect(sent?.prompt).toBe("independent plugin request");
    expect(sent?.promptContributions).toEqual([]);
    expect(sent).toMatchObject({ providerId: "other-channel", model: "plugin-model" });
    const after = useChatStore.getState();
    expect(after.bySession[key]).toBe(before.bySession[key]);
    expect(after.bySession["omp/plugin-native"].messages.map((row) => row.text)).toEqual(["independent plugin request"]);
    expect(after.drafts[key]).toBe(request.text);
    expect(after.composerAttachments[key]).toBe(attachments);
    expect(after.active).toEqual(before.active);
    expect(after.openTabs).toEqual(before.openTabs);
    expect(getSelectedBot(WS, null, "omp")?.block).toBe("private frozen preset");
    expect(getSelectedBot(WS, "plugin-native")).toBeNull();
    handleEngineEvents([{ engine: "omp", runId: handle.runId, sessionId: "plugin-native", seq: 2, kind: "done", data: { usage: null } }], engineDeps());
    await useChatStore.getState().send(request.text, attachments.images);
    expect(vi.mocked(ipc.sendMessage).mock.calls.at(-1)?.[0].promptContributions).toEqual([
      expect.objectContaining({ id: REWIND_CONTEXT_ID, content: before.bySession[key].continuation }),
    ]);
    clearSelectedBot(WS, null, "omp");
  });

  it.each([false, true])("sends the displayed request model after a summary edit (tab override: %s)", async (override) => {
    const request = openSource("omp");
    const sourceKey = sessionKey("omp", request.sessionId, WS);
    useChatStore.setState((s) => ({
      models: { omp: "engine-default" },
      openTabs: s.openTabs.map((tab) => ({ ...tab, ...(override ? { model: "explicit-model" } : {}) })),
      bySession: { ...s.bySession, [sourceKey]: { ...s.bySession[sourceKey], requestedModel: "picked-model", activeModel: "gateway-alias" } },
    }));
    await useChatStore.getState().requestRevert(request);
    await useChatStore.getState().confirmPendingRevert();
    const expected = override ? "explicit-model" : "picked-model";
    const pending = useChatStore.getState().bySession[sessionKey("omp", null, WS)];
    expect(pending.activeModel).toBe(expected);
    expect(pending.requestedModel).toBe(expected);
    await useChatStore.getState().send("edited prompt", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ model: expected }));
  });

  it("does not inject an ordinary draft's frozen preset when the source has no assistant", async () => {
    const request = openSource("omp");
    clearSelectedBot(WS, request.sessionId, "omp");
    selectSelectedBot(WS, null, { id: "ordinary", name: "Ordinary", avatar: { type: "emoji", value: "📝" } }, "omp");
    freezeSelectedBotBlock(WS, null, "PRIVATE ORDINARY ROLE", "omp");
    await useChatStore.getState().requestRevert(request);
    await useChatStore.getState().confirmPendingRevert();
    expect(getSelectedBot(WS, null, "omp")).toBeNull();
    await useChatStore.getState().send("edited prompt", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ prompt: "edited prompt" }));
    const key = sessionKey("omp", null, WS);
    expect(useChatStore.getState().parkedPendingChats[key]?.selectedBot?.read()?.block).toBe("PRIVATE ORDINARY ROLE");
    useChatStore.setState((s) => ({ streamingByKey: {}, bySession: { ...s.bySession, [key]: { ...s.bySession[key], streaming: false } } }));
    useChatStore.getState().closeTab("omp", null, WS);
    useChatStore.getState().startNewChat(WS, "omp");
    expect(getSelectedBot(WS, null, "omp")?.block).toBe("PRIVATE ORDINARY ROLE");
    clearSelectedBot(WS, null, "omp");
  });

  it("verifies the excluded message identity along with the predecessor during native preview", async () => {
    const request = { ...openSource("codex"), forkAnchor: nativeAnchor };
    const own = { ...request.turnAnchor, transcriptTimestamp: "2026-12-12T02:00:00Z" };
    await useChatStore.getState().requestRevert({ ...request, turnAnchor: own });
    expect(ipc.previewRewindFork).toHaveBeenCalledWith("codex", request.sessionId, {
      ...nativeAnchor, rewindBefore: { userTextSha256: own.userTextSha256, transcriptTimestamp: own.transcriptTimestamp, transcriptSeq: own.seqHint, tailOccurrence: own.tailOccurrence },
    });
  });

  it.each(["early", "late", "conflicting history", "manual source model", "manual branch changes"])(
    "binds the actual Codex edit launch before sending (%s)", async (scenario) => {
      const state = useChatStore.getState;
      const request = { ...openSource("codex"), forkAnchor: nativeAnchor };
      const sourceKey = sessionKey("codex", request.sessionId, WS);
      const targetSessionId = "codex-branch";
      const targetKey = sessionKey("codex", targetSessionId, WS);
      const manual = scenario === "manual source model";
      const tab = { ...state().active!, ...(manual && { model: "explicit-model" }) };
      useChatStore.setState({
        active: tab, openTabs: [tab],
        models: { codex: "default-model" }, providers: { codex: "default-channel" }, efforts: { codex: "low" },
        bySession: { [sourceKey]: {
          ...state().bySession[sourceKey], requestedModel: "source-model", activeModel: "reported-model",
          activeProvider: "source-channel", activeEffort: "high",
        } },
      });
      const listing = Promise.withResolvers<SessionMeta[]>();
      const fork = Promise.withResolvers<ForkPlan>();
      vi.mocked(ipc.listSessions).mockReturnValueOnce(listing.promise);
      vi.mocked(ipc.previewRewindFork).mockResolvedValueOnce("revision");
      vi.mocked(ipc.forkSession).mockReturnValueOnce(fork.promise);
      vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
        messages: [{ ...prompts[0], model: "old-transcript-model", effort: "low" }],
        nextBefore: null, subagentHistory: [],
      });
      const rows = [{
        engine: "codex", sessionId: targetSessionId, workspacePath: WS, filePath: "branch.jsonl",
        model: "historical-model", effort: "medium", provider: "historical-channel",
      } as SessionMeta];
      await state().requestRevert(request);
      const confirmed = state().confirmPendingRevert();
      expect(ipc.forkSession).toHaveBeenCalledWith("codex", request.sessionId, expect.objectContaining({ sourceRevision: "revision" }), true);
      const refresh = state().refreshSessions();
      if (scenario === "early") {
        listing.resolve(rows);
        await refresh;
      }
      // Changing the source after confirmation must not alter the branch's launch.
      await state().setModel("codex", "late-source-model");
      fork.resolve({
        sourceEngine: "codex", sourceSessionId: request.sessionId, targetSessionId,
        sourceTitle: "source", atTip: false, keepRecords: 2,
      });
      expect(await confirmed).toBe(targetKey);
      const expectedModel = manual ? "explicit-model" : "source-model";
      expect(state().bySession[targetKey]).toMatchObject({
        activeProvider: "source-channel", activeEffort: "high", requestedModel: expectedModel,
      });
      expect(state().active?.model).toBe(expectedModel);
      const changed = scenario === "manual branch changes";
      if (changed) {
        await state().setModel("codex", "chosen-model");
        await state().setEffort("codex", "low");
        await state().setProvider("codex", "chosen-channel");
      }
      if (scenario !== "late") {
        listing.resolve(rows);
        await refresh;
      }
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "native-edit", sessionId: targetSessionId });
      await state().send("edited prompt", []);
      listing.resolve(rows);
      await refresh;
      expect(ipc.sendMessage).toHaveBeenCalledOnce();
      expect(vi.mocked(ipc.sendMessage).mock.calls[0][0]).toMatchObject({
        engine: "codex", sessionId: targetSessionId, prompt: "edited prompt",
        model: changed ? "chosen-model" : expectedModel, effort: changed ? "low" : "high",
        providerId: changed ? "chosen-channel" : "source-channel",
      });
    },
  );

  it("uses the selected message's timestamp for summary isolation when repeated text was appended", async () => {
    const repeated = [
      { role: "user", seq: 1, text: "keep UTC", ts: "2026-12-12T00:00:00Z" },
      { role: "user", seq: 2, text: "continue", ts: "2026-12-12T00:01:00Z" },
      { role: "assistant", seq: 3, text: "discard old answer", ts: null },
      { role: "user", seq: 4, text: "continue", ts: "2026-12-12T00:02:00Z" },
    ];
    const request = openSource("omp", repeated);
    await useChatStore.getState().requestRevert({ ...request, turnAnchor: {
      userTextSha256: sha256Hex("continue"), seqHint: 2, tailOccurrence: 0, transcriptTimestamp: repeated[1].ts!,
    } });
    expect(useChatStore.getState().revertPreview).toMatchObject({ context: {
      kind: "summary", messages: [repeated[0]], continuation: expect.stringContaining("keep UTC"),
    } });
  });

  it("uses the live send identity to isolate repeated Codex prompts before transcript reload", async () => {
    const repeated = [
      { role: "user", seq: 0, text: "earlier question", ts: null },
      { role: "user", seq: 1, text: "continue", ts: "2026-12-12T00:01:00Z", liveTurnId: "local-1" },
      { role: "assistant", seq: 2, text: "first answer", ts: null },
      { role: "user", seq: 3, text: "continue", ts: "2026-12-12T00:02:00Z", liveTurnId: "local-2" },
    ];
    const request = openSource("codex", repeated as Message[]);
    const refreshed = [...repeated, { role: "user", seq: 4, text: "continue", ts: "2026-12-12T00:03:00Z" }];
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages: refreshed, nextBefore: null, subagentHistory: [] });
    vi.mocked(ipc.previewRewindFork)
      .mockRejectedValueOnce("rewind_source_changed: selected message is ambiguous; refresh history")
      .mockResolvedValueOnce("verified-live-revision");
    await useChatStore.getState().requestRevert({ ...request, forkAnchor: nativeAnchor, turnAnchor: {
      userTextSha256: sha256Hex("continue"), seqHint: 1, tailOccurrence: 1,
      liveTurnId: "local-1",
    } });
    expect(ipc.previewRewindFork).toHaveBeenCalledTimes(2);
    expect(useChatStore.getState().revertPreview).toMatchObject({ context: { kind: "native" } });
    expect(ipc.loadSessionPage).toHaveBeenCalledWith("codex", request.sessionId, 500, null, true);
    const verified = {
      ...nativeAnchor, seqHint: 0,
      rewindBefore: {
        userTextSha256: sha256Hex("continue"), transcriptTimestamp: "2026-12-12T00:01:00Z", transcriptSeq: 1, tailOccurrence: 2,
      },
    };
    expect(ipc.previewRewindFork).toHaveBeenLastCalledWith("codex", request.sessionId, verified);
    await useChatStore.getState().confirmPendingRevert();
    expect(ipc.forkSession).toHaveBeenCalledWith("codex", request.sessionId, {
      ...verified, sourceRevision: "verified-live-revision",
    }, true);
  });

  it("keeps only messages before the selected row when duplicate text and timestamps collide", async () => {
    const same = "2026-12-12T00:01:00Z";
    const repeated = [
      { role: "user", seq: 0, text: "keep this", ts: null },
      { role: "user", seq: 1, text: "continue", ts: same },
      { role: "assistant", seq: 2, text: "old answer", ts: null },
      { role: "user", seq: 3, text: "continue", ts: same },
      { role: "assistant", seq: 4, text: "new answer", ts: null },
      { role: "user", seq: 5, text: "edit me", ts: null },
    ];
    const request = openSource("omp", repeated as Message[]);
    await useChatStore.getState().requestRevert({ ...request, turnAnchor: {
      userTextSha256: sha256Hex("continue"), seqHint: 1, tailOccurrence: 1, transcriptTimestamp: same,
    } });
    expect(useChatStore.getState().revertPreview).toMatchObject({ context: {
      kind: "summary", messages: [repeated[0]], continuation: expect.not.stringContaining("old answer"),
    } });
  });

  it("refuses native branching if the source starts streaming after the preview", async () => {
    const request = { ...openSource("codex"), forkAnchor: nativeAnchor };
    await useChatStore.getState().requestRevert(request);
    const sourceKey = sessionKey("codex", request.sessionId, WS);
    useChatStore.setState({ streamingByKey: { [sourceKey]: true } });
    await useChatStore.getState().confirmPendingRevert();
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    expect(useChatStore.getState().active?.sessionId).toBe(request.sessionId);
  });

  it.each(["rewind_native_context_too_large", "rewind_native_unavailable"])(
    "previews a bounded continuation for the expected native error %s",
    async (error) => {
      const huge = "旧历史😀".repeat(256 * 1024);
      const older = Array.from({ length: 50 }, (_, i) => ({
        role: "assistant", seq: i - 50, text: huge, ts: null,
      }));
      const request = { ...openSource("codex", [...older, ...prompts]), forkAnchor: nativeAnchor };
      vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce(error);
      await useChatStore.getState().requestRevert(request);
      expect(useChatStore.getState().revertPreview).toMatchObject({ context: { kind: "summary" } });
      const key = await useChatStore.getState().confirmPendingRevert();
      const context = useChatStore.getState().bySession[key!].continuation!;
      expect(promptStringBytes(context)).toBeLessThanOrEqual(24 * 1024);
      expect(context).toContain("earlier answer");
      expect(context).not.toContain("discard this answer");
      expect(ipc.forkSession).not.toHaveBeenCalled();
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "summary-run", sessionId: "summary-session" });
      await useChatStore.getState().send("edited text", []);
      expect(vi.mocked(ipc.sendMessage).mock.calls[0][0]).toMatchObject({
        prompt: "edited text",
        promptContributions: [expect.objectContaining({ id: REWIND_CONTEXT_ID, content: context })],
      });
      const adopted = sessionKey("codex", "summary-session", WS);
      expect(useChatStore.getState().bySession[adopted].continuation).toBeUndefined();
      expect(useChatStore.getState().bySession[adopted].rewindAttachments).toBeUndefined();
    },
  );

  it("keeps unexpected native errors visible and the source intact", async () => {
    const request = { ...openSource("codex"), forkAnchor: nativeAnchor };
    vi.mocked(ipc.previewRewindFork).mockRejectedValueOnce("unexpected disk error");
    await useChatStore.getState().requestRevert(request);
    expect(useChatStore.getState().revertPreview).toEqual({ error: "unexpected disk error" });
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().active?.sessionId).toBe(request.sessionId);
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
  });

  it("keeps the previous user's instructions when tool rows fill the preview", async () => {
    const instruction = { role: "user", seq: 1, text: "所有日期用 UTC", ts: null };
    const tools = Array.from({ length: 500 }, (_, i) => ({
      role: "tool", seq: i + 2, text: "Read", ts: null,
    }));
    const request = openSource("omp", [
      instruction,
      ...tools,
      { role: "user", seq: 502, text: "edit this", ts: null },
    ]);
    await useChatStore.getState().requestRevert(request);
    expect(useChatStore.getState().revertPreview).toMatchObject({
      context: { kind: "summary", continuation: expect.stringContaining(instruction.text) },
    });
    const key = (await useChatStore.getState().confirmPendingRevert())!;
    const session = useChatStore.getState().bySession[key];
    expect(session.continuation).toContain(instruction.text);
    expect(session.messages[0]).toEqual(instruction);
    expect(session.messages).toHaveLength(501); // 500 history rows plus the revert notice.
  });

  it("requires a second confirmation if the native budget changes after preflight", async () => {
    const request = { ...openSource("codex"), forkAnchor: nativeAnchor };
    vi.mocked(ipc.forkSession).mockRejectedValueOnce("rewind_native_context_too_large");
    await useChatStore.getState().requestRevert(request);
    expect(useChatStore.getState().revertPreview).toMatchObject({ context: { kind: "native" } });
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().pendingRevert).toMatchObject(request);
    expect(useChatStore.getState().revertPreview).toMatchObject({ context: { kind: "summary" } });
    expect(useChatStore.getState().active?.sessionId).toBe(request.sessionId);
    expect(ipc.restoreTurnFiles).not.toHaveBeenCalled();
    await useChatStore.getState().confirmPendingRevert();
    expect(useChatStore.getState().active?.sessionId).toBeNull();
  });

  it("scopes image limits to rewind sends, reports compression and keeps the original paths", async () => {
    const request = openSource("claude", prompts.slice(0, 2));
    const originals = Array.from({ length: 9 }, (_, i) => "image-" + i + ".png");
    await useChatStore.getState().send("ordinary", originals);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      imagePaths: originals,
    }));
    expect(vi.mocked(ipc.sendMessage).mock.calls[0][0].promptContributions?.some(
      (part) => part.id === REWIND_ATTACHMENTS_ID || part.id === REWIND_CONTEXT_ID,
    )).toBe(false);
    const sourceKey = sessionKey("claude", request.sessionId, WS);
    useChatStore.setState({ streamingByKey: {}, bySession: {
      [sourceKey]: { ...EMPTY_SESSION, messages: prompts.slice(0, 2) },
    } });
    await useChatStore.getState().requestRevert(request);
    const key = (await useChatStore.getState().confirmPendingRevert())!;
    vi.mocked(ipc.sendMessage).mockClear();
    await useChatStore.getState().send("over limit", originals);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[key].error).toContain("8");

    const images = originals.slice(0, 2);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "images-run", sessionId: "images-session", adjustedImages: 2 });
    await useChatStore.getState().send("rewind", images);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      imagePaths: images,
      promptContributions: [expect.objectContaining({ id: REWIND_ATTACHMENTS_ID })],
    }));
    const session = useChatStore.getState().bySession[sessionKey("claude", "images-session", WS)];
    expect(session.adjustedImages).toBe(2);
    expect(session.messages.findLast((row) => row.role === "user")?.images).toEqual(images);
  });
});

describe("pendingRevert 流程（requestRevert / dismissPendingRevert / confirmPendingRevert）", () => {
  const SRC = "11111111-2222-4333-8444-555555555555";
  const TURN_ANCHOR = { userTextSha256: "turn-hash", seqHint: 5 };
  const FORK_ANCHOR = { userTextSha256: "prev-turn-hash", seqHint: 3 };

  it("requestRevert 只打开确认框，不碰任何会话/文件状态", () => {
    const tab = { engine: "claude", sessionId: SRC, workspacePath: WS };
    useChatStore.setState({ pendingRevert: null, openTabs: [tab], active: tab });
    vi.mocked(ipc.forkSession).mockClear();
    const before = useChatStore.getState().openTabs;

    useChatStore.getState().requestRevert({
      engine: "claude",
      sessionId: SRC,
      workspacePath: WS,
      mode: "revert",
      text: "原始文本",
      images: [],
      turnAnchor: TURN_ANCHOR,
      forkAnchor: FORK_ANCHOR,
    });

    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(useChatStore.getState().openTabs).toBe(before);
    expect(useChatStore.getState().pendingRevert).toMatchObject({ mode: "revert", text: "原始文本" });
  });

  it("dismissPendingRevert 取消时不调用任何 IPC", () => {
    useChatStore.setState({
      pendingRevert: {
        engine: "claude",
        sessionId: SRC,
        workspacePath: WS,
        mode: "revert",
        text: "x",
        images: [],
        turnAnchor: TURN_ANCHOR,
        forkAnchor: FORK_ANCHOR,
      },
    });
    vi.mocked(ipc.forkSession).mockClear();

    useChatStore.getState().dismissPendingRevert();

    expect(useChatStore.getState().pendingRevert).toBeNull();
    expect(ipc.forkSession).not.toHaveBeenCalled();
  });

  it("confirmPendingRevert 在 revert 模式下不回填草稿——新会话本来就是空的", async () => {
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      sessions: [],
      bySession: {},
      drafts: {},
      forkingByKey: {},
      pendingRevert: {
        engine: "claude",
        sessionId: SRC,
        workspacePath: WS,
        mode: "revert",
        text: "原始文本",
        images: ["img.png"],
        turnAnchor: TURN_ANCHOR,
        forkAnchor: FORK_ANCHOR,
      },
    });

    vi.mocked(ipc.previewRewindFork).mockResolvedValueOnce("verified-source-revision");
    await useChatStore.getState().requestRevert(useChatStore.getState().pendingRevert!);
    await useChatStore.getState().confirmPendingRevert();

    const s = useChatStore.getState();
    // 确认框已经关闭。
    expect(s.pendingRevert).toBeNull();
    // Fork 的截断点是前一轮锚点，不是目标自己的锚点。
    expect(ipc.forkSession).toHaveBeenCalledWith("claude", SRC, { ...FORK_ANCHOR, rewindBefore: { userTextSha256: TURN_ANCHOR.userTextSha256 }, sourceRevision: "verified-source-revision" }, true);
    // 换过去的新会话没有被写入任何草稿/附件——revert 模式天然留空。
    const newKey = sessionKey("claude", "target-session", WS);
    expect(s.drafts[newKey]).toBeUndefined();
    expect(s.composerAttachments[newKey]).toBeUndefined();
  });

  it("confirmPendingRevert 在 edit 模式下把原文本/图片回填到新会话的草稿框", async () => {
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      sessions: [],
      bySession: {},
      drafts: {},
      composerAttachments: {},
      forkingByKey: {},
      pendingRevert: {
        engine: "claude",
        sessionId: SRC,
        workspacePath: WS,
        mode: "edit",
        text: "改一下这句话",
        images: ["a.png", "b.png"],
        turnAnchor: TURN_ANCHOR,
        forkAnchor: FORK_ANCHOR,
      },
    });

    await useChatStore.getState().requestRevert(useChatStore.getState().pendingRevert!);
    await useChatStore.getState().confirmPendingRevert();

    const s = useChatStore.getState();
    const newKey = sessionKey("claude", "target-session", WS);
    expect(s.drafts[newKey]).toBe("改一下这句话");
    expect(s.composerAttachments[newKey]?.images).toEqual(["a.png", "b.png"]);
  });

  it("edit 模式下原消息没有图片时不写入空附件", async () => {
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      sessions: [],
      bySession: {},
      drafts: {},
      composerAttachments: {},
      forkingByKey: {},
      pendingRevert: {
        engine: "claude",
        sessionId: SRC,
        workspacePath: WS,
        mode: "edit",
        text: "没有图片的编辑",
        images: [],
        turnAnchor: TURN_ANCHOR,
        forkAnchor: FORK_ANCHOR,
      },
    });

    await useChatStore.getState().requestRevert(useChatStore.getState().pendingRevert!);
    await useChatStore.getState().confirmPendingRevert();

    const s = useChatStore.getState();
    const newKey = sessionKey("claude", "target-session", WS);
    expect(s.drafts[newKey]).toBe("没有图片的编辑");
    expect(s.composerAttachments[newKey]).toBeUndefined();
  });

  it("Fork 失败时（result === null）不回填任何草稿，即使 mode 是 edit", async () => {
    vi.mocked(ipc.forkSession).mockRejectedValueOnce(new Error("boom"));
    useChatStore.setState({
      openTabs: [{ engine: "claude", sessionId: SRC, workspacePath: WS }],
      active: { engine: "claude", sessionId: SRC, workspacePath: WS },
      drafts: {},
      forkingByKey: {},
      pendingRevert: {
        engine: "claude",
        sessionId: SRC,
        workspacePath: WS,
        mode: "edit",
        text: "不该出现在任何草稿里",
        images: [],
        turnAnchor: TURN_ANCHOR,
        forkAnchor: FORK_ANCHOR,
      },
    });

    await useChatStore.getState().requestRevert(useChatStore.getState().pendingRevert!);
    await useChatStore.getState().confirmPendingRevert();

    const s = useChatStore.getState();
    expect(s.pendingRevert).toBeNull();
    for (const draft of Object.values(s.drafts)) {
      expect(draft).not.toBe("不该出现在任何草稿里");
    }
  });

  it("没有 pendingRevert 时调用 confirmPendingRevert 是安全的空操作", async () => {
    useChatStore.setState({ pendingRevert: null });
    vi.mocked(ipc.forkSession).mockClear();

    await useChatStore.getState().confirmPendingRevert();

    expect(ipc.forkSession).not.toHaveBeenCalled();
  });
});

describe("插件续接原生会话", () => {
  const target: SessionMeta = {
    engine: "claude", sessionId: "plugin-resume", workspacePath: WS,
    filePath: "/tmp/plugin-resume.jsonl", fileSize: 10, fileMtimeMs: 1,
    title: "续接会话", preview: "", createdAt: 1, updatedAt: 1,
    messageCount: 0, pinned: false, customTitle: null,
  };
  const key = "claude/plugin-resume";
  const def = { engine: target.engine, sessionId: target.sessionId, workspacePath: WS, prompt: "继续任务" };

  beforeEach(() => {
    resetStore();
    usePluginHubStore.getState().close();
    usePluginTabsStore.setState({ tabs: [], activeId: null });
    vi.mocked(ipc.loadSessionPage).mockReset();
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });
    vi.mocked(ipc.listPlanReviews).mockResolvedValue([]);
    vi.mocked(ipc.sendMessage).mockResolvedValue({ runId: "resume-integration", sessionId: target.sessionId });
    useChatStore.setState({ sessions: [target] });
  });

  it("宿主冲突不污染用户草稿", async () => {
    useChatStore.getState().setDraft(key, "个人草稿");
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
    await expect(startPluginChatRun("host-conflict", def)).rejects.toThrow("CCGUI_FOLLOWUP_CHANGED");
    expect(useChatStore.getState().drafts[key]).toBe("个人草稿");
    expect(useChatStore.getState().bySession[key].messages).toEqual([]);
  });

  it.each(["done", "error"] as const)("插件在回执前收到 %s 仍只结算一次", async kind => {
    const seen: string[] = [];
    const dispose = pluginBus.on("plugin-run://early-host", e => seen.push((e as {kind:string}).kind));
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({runId}) => {
        handleEngineEvents([{ ...def, runId: runId!, seq: 1, kind, data: kind === "done" ? {} : "early failure" }], engineDeps());
        return {runId: runId!, sessionId: target.sessionId};
      });
      await startPluginChatRun("early-host", def);
      expect(seen).toEqual(["started", kind]);
    } finally {
      dispose();
    }
  });

  it.each(["插件中心", "插件页签"])("从%s续接时显示聊天并保留历史", async (surface) => {
    if (surface === "插件中心") usePluginHubStore.getState().openHub();
    else usePluginTabsStore.getState().openTab("plugin:board");
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({
      messages: [{ seq: 1, role: "assistant", text: "已有回复", ts: null }], nextBefore: null, subagentHistory: [],
    });

    await startPluginChatRun("board", def);

    expect(usePluginHubStore.getState().active).toBe(false);
    expect(usePluginTabsStore.getState().activeId).toBeNull();
    expect(useChatStore.getState().active).toMatchObject({ engine: def.engine, sessionId: def.sessionId, workspacePath: WS });
    expect(useChatStore.getState().bySession[key].messages.map((message) => message.text)).toEqual(["已有回复", def.prompt]);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ sessionId: target.sessionId }));
    await interruptPluginChatRun("board", def);
  });

  it("历史读取失败后可重试，成功加载空历史会清除旧错误", async () => {
    vi.mocked(ipc.loadSessionPage).mockRejectedValueOnce(new Error("读取失败"));
    await expect(startPluginChatRun("board", def)).rejects.toThrow("session_load_failed");
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[key].error).toContain("读取失败");

    await expect(startPluginChatRun("board", def)).resolves.toMatchObject({ sessionId: target.sessionId });
    expect(useChatStore.getState().bySession[key].error).toBeNull();
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    await interruptPluginChatRun("board", def);
  });

  it("续接沿用用户在该会话中切换的模型", async () => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({
      messages: [{ seq: 1, role: "assistant", text: "已有回复", ts: null, model: "old-model" }],
      nextBefore: null,
      subagentHistory: [],
    });
    await useChatStore.getState().selectSession(target.engine, target.sessionId, WS);
    await useChatStore.getState().setModel(target.engine, "picked-model");

    await startPluginChatRun("board", { ...def, model: "plugin-override" });

    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ model: "picked-model" }));
    await interruptPluginChatRun("board", def);
  });

  it("引擎回执未返回会话 ID 时仍保留续接身份与停止权限", async () => {
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "resume-no-id", sessionId: null });
    await expect(startPluginChatRun("board", def)).resolves.toEqual({ runId: "resume-no-id", sessionId: target.sessionId });
    await interruptPluginChatRun("board", def);
    expect(ipc.interruptSession).toHaveBeenCalledWith(target.sessionId);
  });

  it("已有历史加载尚未完成时拒绝发送，不提前追加消息", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.loadSessionPage>>>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const loading = useChatStore.getState().selectSession(target.engine, target.sessionId, WS);
    await expect(startPluginChatRun("board", def)).rejects.toThrow("session_busy");
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    pending.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
    await loading;
  });

  it("不传 sessionId 停止时只停插件自己的续接轮次，不碰用户的新聊天", async () => {
    const pendingKey = `new:${target.engine}:${WS}`;
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "user-new-chat", sessionId: null });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().send("用户自己的新聊天", []);
    expect(useChatStore.getState().streamingByKey[pendingKey]).toBe(true);

    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "plugin-resume-run", sessionId: target.sessionId });
    await startPluginChatRun("stop-probe", def);
    vi.mocked(ipc.interruptSession).mockClear();

    await interruptPluginChatRun("stop-probe", { engine: def.engine, workspacePath: WS });

    expect(ipc.interruptSession).not.toHaveBeenCalledWith("user-new-chat");
    expect(useChatStore.getState().streamingByKey[pendingKey]).toBe(true);
    expect(ipc.interruptSession).toHaveBeenCalledWith(target.sessionId);
    expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
  });

  it("续接时模型、渠道和推理强度都沿用会话自己的，忽略本轮覆盖", async () => {
    useChatStore.setState({
      sessions: [{ ...target, model: "session-model", provider: "session-channel", effort: "low" }],
    });
    vi.mocked(ipc.rememberSessionModel).mockClear();

    await startPluginChatRun("override-probe", {
      ...def, model: "plugin-model", providerId: "plugin-channel", effort: "high",
    });

    expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ model: "session-model", providerId: "session-channel", effort: "low" }),
    );
    expect(ipc.rememberSessionModel).not.toHaveBeenCalledWith(target.engine, target.sessionId, "plugin-model");
  });

  it("不传 sessionId 连续新建时，第二轮不因第一轮尚未拿到原生 id 被拒绝", async () => {
    vi.mocked(ipc.sendMessage)
      .mockResolvedValueOnce({ runId: "new-a", sessionId: null })
      .mockResolvedValueOnce({ runId: "new-b", sessionId: null });
    const newRun = { engine: def.engine, workspacePath: WS, prompt: "新任务" };

    await startPluginChatRun("new-run-probe", newRun);
    await expect(startPluginChatRun("new-run-probe", newRun)).resolves.toMatchObject({ runId: "new-b" });
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
  });

  it("send 层的忙碌检查对续接仍然生效", async () => {
    useChatStore.setState({ streamingByKey: { [key]: true } });
    await expect(
      useChatStore.getState().send("继续", [], { onStarted: () => {} }, {
        engine: target.engine, sessionId: target.sessionId, workspacePath: WS,
      }),
    ).rejects.toThrow("session_busy");
    expect(ipc.sendMessage).not.toHaveBeenCalled();
  });

  it.each([true, false])("待发插件与用户隔离且只停止插件轮次（终态早于回执：%s）", async (early) => {
    const pendingKey = `new:${target.engine}:${WS}`;
    vi.mocked(ipc.sendMessage)
      .mockResolvedValueOnce({ runId: "user-pending-run", sessionId: null })
      .mockResolvedValueOnce({ runId: "plugin-pending-run", sessionId: null });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().send("用户的新聊天", []);
    const scope = { engine: target.engine, workspacePath: WS };
    await startPluginChatRun("pending-owner", { ...scope, prompt: "插件的新聊天" });
    expect(runRouting.get("plugin-pending-run")).not.toBe(pendingKey);
    expect(runRouting.get("user-pending-run")).toBe(pendingKey);

    const ack = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(ack.promise);
    const stop = interruptPluginChatRun("pending-owner", scope);
    await vi.waitFor(() => expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([["plugin-pending-run"]]));
    const deliverTerminal = () => handleEngineEvents([{
      engine: target.engine, runId: "plugin-pending-run", kind: "done", sessionId: null, seq: 1, data: {},
    }], engineDeps());
    if (early) {
      deliverTerminal();
      expect(useChatStore.getState().streamingByKey[pendingKey]).toBe(true);
    }
    ack.resolve(true);
    await stop;
    if (!early) deliverTerminal();
    expect(useChatStore.getState().streamingByKey[pendingKey]).toBe(true);
    expect(useChatStore.getState().bySession[pendingKey].interrupted).toBeFalsy();
    await useChatStore.getState().interrupt({ ...scope, sessionId: null });
    expect(ipc.interruptSession).toHaveBeenLastCalledWith("user-pending-run");
  });

  it("Bot 解析期间开始刷新历史时拒绝续接，不追加消息", async () => {
    const bot = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    const page = Promise.withResolvers<Awaited<ReturnType<typeof ipc.loadSessionPage>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReset();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(bot.promise);
    selectSelectedBot(WS, target.sessionId, { id: "builtin", name: "内置助手", source: "builtIn", avatar: { type: "emoji", value: "🤖" } });
    try {
      const start = startPluginChatRun("loading-owner", def);
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledTimes(1));
      const stateBeforeRefresh = useChatStore.getState().bySession[key];
      expect(stateBeforeRefresh).toBeDefined();
      const before = stateBeforeRefresh!.messages;
      vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
      const reload = useChatStore.getState().reloadSession(target);
      expect(useChatStore.getState().bySession[key].loading).toBe(true);
      bot.resolve({ id: "builtin", name: "内置助手", icon: null, prompt: "测试", promptHash: "test" });
      try {
        await expect(start).rejects.toThrow("session_busy");
        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(useChatStore.getState().bySession[key].messages).toBe(before);
      } finally {
        page.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
        await reload;
      }
    } finally {
      clearSelectedBot(WS, target.sessionId);
    }
  });

  it("停止 IPC 失败后保留待发轮次并允许重试", async () => {
    const scope = { engine: target.engine, workspacePath: WS };
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "retry-stop", sessionId: null });
    await startPluginChatRun("retry-stop-owner", { ...scope, prompt: "待发" });
    const pluginKey = runRouting.get("retry-stop")!;
    expect(pluginKey).toMatch(/^run:/);
    expect(useChatStore.getState().bySession[`new:${target.engine}:${WS}`]).toBeUndefined();
    const stop = () => interruptPluginChatRun("retry-stop-owner", scope);
    vi.mocked(ipc.interruptSession).mockRejectedValueOnce(new Error("IPC unavailable"));
    await expect(stop()).rejects.toThrow("IPC unavailable");
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false);
    await expect(stop()).rejects.toThrow();
    expect(useChatStore.getState().streamingByKey[pluginKey]).toBe(true);
    await stop();
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([["retry-stop"], ["retry-stop"], ["retry-stop"]]);
  });

  it("does not stop a replacement run after session Stop returns", async () => {
    await startPluginChatRun("known-stop-owner", def);
    const ack = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(ack.promise);
    const stop = interruptPluginChatRun("known-stop-owner", def);
    await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(target.sessionId));
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "replacement-user", sessionId: target.sessionId });
    await useChatStore.getState().send("停止期间发送的新消息", [], undefined, def);
    expect(runRouting.get("replacement-user")).toBe(key);
    ack.resolve(true);
    await stop;
    expect(ipc.interruptSession).not.toHaveBeenCalledWith("replacement-user");
    expect(runRouting.get("replacement-user")).toBe(key);
  });
});
