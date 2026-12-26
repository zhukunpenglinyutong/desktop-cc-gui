import { sha256Hex } from "@/lib/sha256";
import { REWIND_ATTACHMENTS_ID, REWIND_CONTEXT_ID, promptStringBytes } from "./store/rewind-context";
import { clearSelectedBot, freezeSelectedBotBlock, getSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { deriveEditedFiles } from "./components/agent-task-steps";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type Message, type PlanReview, type SessionPage, type ForkPlan, type SessionMeta } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import {
  pluginBus,
  resetPluginBusForTests,
  SESSION_ACTIVATED_TOPIC,
  SESSION_SELECTION_CHANGED_TOPIC,
} from "@/features/plugins/runtime/events";
import { COMPACT_SUMMARY_ROLE } from "./internal-rows";
import { setPluginSessionEffort, useChatStore } from "./store";
import { OPEN_TABS_KEY, persistTabs, sessionKey } from "./store/persistence";
import { EMPTY_SESSION, routeRun, runRouting, untrackRun } from "./store/stream";
import { selectActiveMonitorStatuses } from "./active-monitor";
import { listenComputerUseEscape, listenEngineEvents } from "@/lib/events";
import { handleEngineEvents, settledRuns, type EngineEventDeps } from "./store/engine-events";
import { registerRuntimeSwitchHooks, registerSessionHooks, registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { startPluginChatRun, interruptPluginChatRun } from "@/features/plugins/runtime/session-run-bridge";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { getConversationModeState } from "@/features/plugins/conversation/state";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    answerQuestion: vi.fn(async () => {}),
    grantRoot: vi.fn(async () => {}),
    interruptSession: vi.fn(async () => true),
    previewRewindFork: vi.fn(async () => {}),
    previewTurnFiles: vi.fn(async () => ({
      available: true, incomplete: false, otherRunning: false, files: [".env"], conflicts: [],
    })),
    restoreTurnFiles: vi.fn(async () => ({ reverted: [], conflicts: [] })),
    resolveEnabledBuiltInAgent: vi.fn(),
    closeIdleCodeBuddy: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    listWorkspaces: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
    liveRuns: vi.fn(async () => []),
    computerUseSetActive: vi.fn(async () => {}),
    archiveSession: vi.fn(async () => {}),
    restoreSession: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    loadRemoteSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    deleteSession: vi.fn(async () => {}),
    renameSession: vi.fn(async () => {}),
    deleteRemoteSession: vi.fn(async () => {}),
    // 回显被要求分叉的那个会话（真后端就是这样返回的）。
    forkSession: vi.fn(async (_engine: string, sessionId: string) => ({
      sourceSessionId: sessionId,
      sourceEngine: "claude",
      targetSessionId: "target-session",
      atTip: false,
      keepRecords: 6,
      sourceTitle: "甲会话",
    })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    getCliConfig: vi.fn(async () => null),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const WS = "/tmp/ws";

function resetStore() {
  localStorage.clear();
  // Independent tests reuse mock run ids and session keys. A route left
  // by a prior launch is now sufficient to trigger a live-runs check.
  for (const id of runRouting.keys()) untrackRun(id);
  runRouting.clear();
  settledRuns.clear();
  resetPluginBusForTests();
  vi.mocked(ipc.sendMessage).mockClear();
  vi.mocked(ipc.interruptSession).mockClear();
  vi.mocked(ipc.interruptSession).mockResolvedValue(true);
  vi.mocked(ipc.archiveSession).mockClear();
  vi.mocked(ipc.deleteSession).mockClear();
  vi.mocked(ipc.listArchivedSessions).mockResolvedValue([]);
  useChatStore.setState({
    initialized: false,
    openTabs: [],
    active: null,
    activeEngine: "claude",
    workspaceDefaultEngines: {},
    unavailableNewChat: null,
    models: { omp: "kimi-k3" },
    providers: {},
    efforts: {},
    archivedSessionKeys: {},
    pendingPlanReviewsByKey: {},
    bySession: {},
    streamingByKey: {},
    retryingByKey: {},
    forkingByKey: {},
    unseen: {},
    drafts: {},
    parkedPendingChats: {},
    pendingRevert: null,
    revertPreview: null,
    composerAttachments: {},
    restoredSessionKeys: {},
    createdSessionKeys: {},
    sessionContributions: {},
    pendingRuntimeSwitch: null,
  });
}

function engineDeps(): EngineEventDeps {
  return {
    set: (fn) => useChatStore.setState(fn),
    get: () => useChatStore.getState(),
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}

describe("thinking preferences during startup", () => {
  beforeEach(resetStore);

  it.each([true, false])("keeps a newer default of %s while the engine list is loading", async (value) => {
    const engines = Promise.withResolvers<Awaited<ReturnType<typeof ipc.listEngines>>>();
    vi.mocked(ipc.listEngines).mockReturnValueOnce(engines.promise);
    vi.mocked(ipc.getAppSettings).mockResolvedValueOnce({
      ...await ipc.getAppSettings(), thinkingDefaultCollapsed: !value, thinkingAutoCollapse: false,
    });
    useChatStore.setState({ thinkingDefaultCollapsed: false, thinkingAutoCollapse: true });
    const ready = useChatStore.getState().init();
    useChatStore.getState().setThinkingDefaultCollapsed(true);
    useChatStore.getState().setThinkingDefaultCollapsed(value);
    engines.resolve([]);
    await ready;
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(value);
    expect(useChatStore.getState().thinkingAutoCollapse).toBe(false);
  });

  it("loads the saved default while keeping a newer end-of-turn preference", async () => {
    vi.mocked(ipc.getAppSettings).mockResolvedValueOnce({
      ...await ipc.getAppSettings(), thinkingDefaultCollapsed: true, thinkingAutoCollapse: true,
    });
    useChatStore.setState({ thinkingDefaultCollapsed: false, thinkingAutoCollapse: true });
    const ready = useChatStore.getState().init();
    useChatStore.getState().setThinkingAutoCollapse(false);
    await ready;
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(true);
    expect(useChatStore.getState().thinkingAutoCollapse).toBe(false);
  });
});

describe("joining a running session during history loading", () => {
  beforeEach(resetStore);

  it.each([false, true])("keeps the new turn's matching prefix after compaction (model update=%s)", async (updateModel) => {
    const event = { engine: "claude", sessionId: "review", runId: "r1644" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession("claude", "review", WS);

    handleEngineEvents([{ ...event, seq: 1, kind: "delta", data: "OK" }], engineDeps());
    page.resolve({
      messages: [
        { role: "user", text: "第一问", seq: 1, ts: null },
        { role: "assistant", text: "OK", seq: 2, ts: null, model: "old", durationMs: 1234 },
        { role: "__compact_summary__", text: "上轮已压缩", seq: 3, ts: null },
      ],
      nextBefore: null,
      subagentHistory: [],
    });
    await loading;
    if (updateModel) handleEngineEvents([{ ...event, seq: 2, kind: "model", data: "new" }], engineDeps());
    handleEngineEvents([
      { ...event, seq: 3, kind: "delta", data: "，第二问已完成🙂" },
      { ...event, seq: 4, kind: "done", data: { usage: null } },
    ], engineDeps());
    const rows = useChatStore.getState().bySession["claude/review"].messages;
    expect(rows.map(m => m.text)).toEqual(["第一问", "OK", "上轮已压缩", "OK，第二问已完成🙂"]);
    expect(rows[1]).toMatchObject({ model: "old", durationMs: 1234 });
    expect(rows.map(m => m.seq)).toEqual([1, 2, 3, 4]);
    if (updateModel) expect(rows[3].model).toBe("new");
  });

  it("keeps both live channels after a late plan and consecutive compactions", async () => {
    const event = { engine: "omp", sessionId: "two-channels", runId: "interleaved" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    vi.mocked(ipc.listPlanReviews).mockResolvedValueOnce([{
      ...event, runId: "older", planId: "prior", revision: 1, workspacePath: WS,
      title: "Plan", content: "Plan", contentHash: "hash", complete: true, reviewKind: "next_turn",
      nativePlanId: null, execPermission: "auto", status: "approved", execution: "not_started",
      decisionIntentAt: null, appliedAt: null, createdAt: 1, updatedAt: 1, supersededBy: null,
    }]);
    const loading = useChatStore.getState().selectSession("omp", event.sessionId, WS);
    handleEngineEvents([
      { ...event, seq: 1, kind: "thinking", data: "想" },
      { ...event, seq: 2, kind: "delta", data: "OK" },
    ], engineDeps());
    page.resolve({
      messages: [
        { role: "thinking", text: "想", seq: 11, ts: null },
        { role: "assistant", text: "OK", seq: 12, ts: null },
        { role: COMPACT_SUMMARY_ROLE, text: "", seq: 13, ts: null },
        { role: COMPACT_SUMMARY_ROLE, text: "摘要", seq: 14, ts: null },
      ],
      nextBefore: null, subagentHistory: [],
    });
    await loading;
    handleEngineEvents([
      { ...event, seq: 3, kind: "delta", data: "🙂" },
      { ...event, seq: 4, kind: "thinking", data: "法" },
      { ...event, seq: 5, kind: "done", data: { usage: null } },
    ], engineDeps());
    const rows = useChatStore.getState().bySession["omp/two-channels"].messages;
    expect(rows.filter(m => !m.planReview).map(m => m.text)).toEqual(["想", "OK", "", "摘要", "想法", "OK🙂"]);
    expect(rows.map(m => m.seq)).toEqual([11, 12, 13, 14, 15, 16, 17]);
    expect(rows.some(m => m.live)).toBe(false);
  });

  it.each(["before", "after"])("pairs parallel receipts arriving %s the history page by id", async (order) => {
    const event = { engine: "pi", sessionId: "mid-join", runId: "mid-join-" + order };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession("pi", event.sessionId, WS);
    const receipt = (seq: number, toolCallId: string, result: unknown) => ({
      ...event, seq, kind: "message" as const, data: {
        role: "tool", patch: true, text: "edit", toolCallId, result,
      },
    });
    const failed = { text: "Validation failed", isError: true };
    const receipts = [
      receipt(1, "call-2", "ok"),
      receipt(2, "call-1", failed),
      receipt(3, "call-1", failed),
      receipt(4, "unknown", { isError: true }),
    ];
    if (order === "before") handleEngineEvents(receipts, engineDeps());
    page.resolve({
      messages: [
        { role: "user", text: "编辑", seq: 1, ts: null },
        ...["a.md", "b.md", "c.md"].map((path, i) => ({
          role: "tool", text: "edit", path, args: { path }, seq: i + 2, ts: null, toolCallId: "call-" + (i + 1),
        })),
        { role: "tool", text: "edit", path: "legacy.md", seq: 5, ts: null },
      ],
      nextBefore: null,
      subagentHistory: [],
    });
    await loading;
    if (order === "after") handleEngineEvents(receipts, engineDeps());
    handleEngineEvents([{ ...event, seq: 5, kind: "done", data: { usage: null } }], engineDeps());
    const rows = useChatStore.getState().bySession["pi/mid-join"].messages;
    expect(rows.map(m => m.result)).toEqual([undefined, failed, "ok", undefined, undefined]);
  });
});

describe("per-session composer selection", () => {
  beforeEach(resetStore);

  it("switching to an existing session retargets the picker to its engine", async () => {
    useChatStore.setState({ activeEngine: "omp" });
    await useChatStore.getState().selectSession("claude", "s-1", WS);
    expect(useChatStore.getState().activeEngine).toBe("claude");
  });

  it("setModel/setEffort stamp the active tab and persist with it", async () => {
    useChatStore.setState({ activeEngine: "omp" });
    useChatStore.getState().startNewChat(WS); // pending omp tab
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    await useChatStore.getState().setEffort("omp", "max");

    const s = useChatStore.getState();
    expect(s.active?.model).toBe("fufei/kimi-k3");
    expect(s.active?.effort).toBe("max");
    // Overrides persist with the tab list (survive restart).
    const persisted = JSON.parse(localStorage.getItem(OPEN_TABS_KEY) ?? "[]");
    expect(persisted[0]).toMatchObject({
      model: "fufei/kimi-k3",
      effort: "max",
    });
  });

  it("re-selecting a session keeps its stamped overrides", async () => {
    useChatStore.setState({ activeEngine: "omp" });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    // Simulate the tab gaining a native session id after the first turn.
    const stamped = { ...useChatStore.getState().active!, sessionId: "s-9" };
    useChatStore.setState({ openTabs: [stamped], active: null });

    await useChatStore.getState().selectSession("omp", "s-9", WS);
    expect(useChatStore.getState().active).toMatchObject({
      model: "fufei/kimi-k3",
    });
  });

  it("send uses the tab override over the engine default", async () => {
    useChatStore.setState({ activeEngine: "omp", models: { omp: "kimi-k3" } });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    await useChatStore.getState().setEffort("omp", "low");

    await useChatStore.getState().send("hi", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({
        engine: "omp",
        model: "fufei/kimi-k3",
        effort: "low",
      }),
    );
  });

  it("a tab without overrides sends with the engine default", async () => {
    useChatStore.setState({ activeEngine: "omp", models: { omp: "kimi-k3" } });
    useChatStore.getState().startNewChat(WS);

    await useChatStore.getState().send("hi", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "kimi-k3", effort: null }),
    );
  });

  it("retargeting a pending tab to another engine drops the old overrides", async () => {
    useChatStore.setState({ activeEngine: "omp" });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    await useChatStore.getState().setEffort("omp", "max");

    useChatStore.getState().setActiveEngine("claude");
    const s = useChatStore.getState();
    expect(s.active?.engine).toBe("claude");
    expect(s.active?.model).toBeUndefined();
    expect(s.active?.effort).toBeUndefined();
  });

  it("keeps an existing target draft separate from the source summary on engine switch", async () => {
    const source = { engine: "omp", sessionId: null, workspacePath: WS };
    const target = { engine: "codex", sessionId: null, workspacePath: WS };
    const sourceKey = sessionKey(source.engine, source.sessionId, WS);
    const targetKey = sessionKey(target.engine, target.sessionId, WS);
    const sourceContinuation = "Earlier OMP question and answer";
    const sourceAttachments = { images: ["omp-edit.png"], previews: {}, error: null };
    const targetAttachments = { images: ["codex-draft.png"], previews: {}, error: null };
    useChatStore.setState({
      active: source,
      activeEngine: "omp",
      openTabs: [source, target],
      drafts: { [sourceKey]: "编辑 OMP 第二句", [targetKey]: "Codex 新聊天草稿" },
      composerAttachments: { [sourceKey]: sourceAttachments, [targetKey]: targetAttachments },
      bySession: {
        [sourceKey]: { ...EMPTY_SESSION, continuation: sourceContinuation, rewindAttachments: true },
      },
    });

    useChatStore.getState().setActiveEngine("codex");
    const switched = useChatStore.getState();
    expect(switched.active).toEqual(target);
    expect(switched.drafts[sourceKey]).toBe("编辑 OMP 第二句");
    expect(switched.drafts[targetKey]).toBe("Codex 新聊天草稿");
    expect(switched.composerAttachments[sourceKey]).toEqual(sourceAttachments);
    expect(switched.composerAttachments[targetKey]).toEqual(targetAttachments);
    expect(switched.bySession[sourceKey]?.continuation).toBe(sourceContinuation);
    expect(switched.bySession[targetKey]?.continuation).toBeUndefined();

    await switched.send("Codex 新聊天草稿", targetAttachments.images, undefined, target);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(expect.objectContaining({
      engine: "codex",
      sessionId: null,
      prompt: "Codex 新聊天草稿",
      imagePaths: targetAttachments.images,
      promptContributions: [],
    }));
  });

  it("announces the picker switch to plugins only when the tab actually retargets", () => {
    const seen: unknown[] = [];
    const dispose = pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) => seen.push(data));
    try {
      useChatStore.setState({ activeEngine: "omp" });
      useChatStore.getState().startNewChat(WS);

      useChatStore.getState().setActiveEngine("claude");
      expect(seen.at(-1)).toEqual({
        engine: "claude",
        sessionId: null,
        provider: null,
        model: null,
      });

      // 已经是该引擎：不重复广播（避免插件被无意义的重复事件打扰）
      const afterRetarget = seen.length;
      useChatStore.getState().setActiveEngine("claude");
      expect(seen.length).toBe(afterRetarget);
    } finally {
      dispose();
    }
  });

  it("keeps the session lifecycle open while its conversation mode blocks closing", async () => {
    const tab = { engine: "claude", sessionId: "mode-locked", workspacePath: WS };
    const key = "claude/mode-locked";
    const contributions = { [key]: { remembered: {}, resets: {}, overflowed: false } };
    useChatStore.setState({ active: tab, openTabs: [tab], sessionContributions: contributions });
    const modes = getConversationModeState();
    const identity = modes.identity(key, WS, false);
    modes.setExitBlocked(identity, "test.mode", true);
    const closed = vi.fn();
    const dispose = registerSessionHooks("test.mode-close", { onClosed: closed });
    try {
      useChatStore.getState().closeTab(tab.engine, tab.sessionId, WS);
      await Promise.resolve();
      expect(useChatStore.getState().openTabs).toEqual([tab]);
      expect(useChatStore.getState().sessionContributions).toEqual(contributions);
      expect(closed).not.toHaveBeenCalled();

      modes.setExitBlocked(identity, "test.mode", false);
      useChatStore.getState().closeTab(tab.engine, tab.sessionId, WS);
      await Promise.resolve();
      expect(useChatStore.getState().openTabs).toEqual([]);
      expect(useChatStore.getState().sessionContributions).toEqual({});
      expect(closed).toHaveBeenCalledTimes(1);
      expect(closed).toHaveBeenCalledWith(expect.objectContaining({ engine: tab.engine, sessionId: tab.sessionId }));
    } finally {
      modes.setExitBlocked(identity, "test.mode", false);
      modes.exit(identity);
      dispose();
    }
  });
});

describe("closing a CodeBuddy tab", () => {
  it("releases only the closed session's CLI process", () => {
    resetStore();
    const closing = { engine: "codebuddy", sessionId: "closing", workspacePath: WS };
    const remaining = { engine: "codebuddy", sessionId: "remaining", workspacePath: WS };
    useChatStore.setState({ active: remaining, openTabs: [closing, remaining] });

    useChatStore.getState().closeTab(closing.engine, closing.sessionId, WS);

    expect(ipc.closeIdleCodeBuddy).toHaveBeenCalledExactlyOnceWith("closing");
    expect(ipc.interruptSession).not.toHaveBeenCalled();
    expect(useChatStore.getState().openTabs).toEqual([remaining]);
  });
});

describe("assistant selection during send preparation", () => {
  const tab = { engine: "omp", sessionId: "preset-thread", workspacePath: WS };
  const key = sessionKey(tab.engine, tab.sessionId, WS);
  const assistant = (id: string) => ({ id, name: id, source: "builtIn" as const, avatar: { type: "emoji" as const, value: "🤖" } });

  beforeEach(() => {
    resetStore();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReset();
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
  });

  it.each(["resolve", "reject", "reselect A"])("does not accept a send after assistant A changes to B (%s)", async (outcome) => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const accepted = vi.fn();
    const sending = useChatStore.getState().send("prepared for A", [], { onAccepted: accepted });
    selectSelectedBot(WS, tab.sessionId, assistant("B"));
    if (outcome === "reselect A") selectSelectedBot(WS, tab.sessionId, assistant("A"));
    freezeSelectedBotBlock(WS, tab.sessionId, "current selection instructions");
    const current = getSelectedBot(WS, tab.sessionId);
    try {
      if (outcome === "reject") pending.reject(new Error("preset disabled"));
      else pending.resolve({ id: "A", name: "A", icon: null, prompt: "outdated A instructions", promptHash: "a" });
      await sending;
      expect(getSelectedBot(WS, tab.sessionId)).toBe(current);
      expect(current).toMatchObject({ id: outcome === "reselect A" ? "A" : "B", block: "current selection instructions" });
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(accepted).not.toHaveBeenCalled();
      expect(useChatStore.getState().bySession[key]).toMatchObject({ messages: [], streaming: false, error: null });
    } finally { clearSelectedBot(WS, tab.sessionId); }
  });

  it.each(["reopen", "replace"])("cancels a direct store send on draft %s during preset resolution", async (change) => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const chat = useChatStore.getState();
    chat.setDraft(key, "original");
    const accepted = vi.fn();
    const sending = chat.send("original", ["original.png"], { onAccepted: accepted });
    try {
      if (change === "reopen") {
        chat.closeTab(tab.engine, tab.sessionId, WS);
        chat.focusTab(tab.engine, tab.sessionId, WS);
      } else {
        chat.setDraft(key, "new");
        chat.setDraft(key, "original");
      }
      pending.resolve({ id: "A", name: "A", icon: null, prompt: "old instructions", promptHash: "a" });
      expect(await sending).toBe(false);
      expect(accepted).not.toHaveBeenCalled();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(getSelectedBot(WS, tab.sessionId)?.block).toBeUndefined();
    } finally {
      clearSelectedBot(WS, tab.sessionId);
    }
  });

  it("keeps the existing bare-send fallback when the unchanged preset is unavailable", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const sending = useChatStore.getState().send("bare prompt", []);
    try {
      pending.reject(new Error("preset disabled"));
      await sending;
      expect(getSelectedBot(WS, tab.sessionId)).toBeNull();
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ sessionId: tab.sessionId, prompt: "bare prompt" }));
      expect(useChatStore.getState().bySession[key].error).toBeTruthy();
    } finally { clearSelectedBot(WS, tab.sessionId); }
  });

  it("honors send-now for the second queued item while the first preset is resolving", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const first = { id: "first", text: "first queued", images: [], queuedAt: 1 };
    const second = { id: "second", text: "second queued", images: [], queuedAt: 2 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, queue: [first, second] } } });

    try {
      const sendingFirst = useChatStore.getState().sendQueuedNow(first.id, key);
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledTimes(1));
      const sendingSecond = useChatStore.getState().sendQueuedNow(second.id, key);
      pending.resolve({ id: "A", name: "A", icon: null, prompt: "A instructions", promptHash: "a" });
      expect(await sendingFirst).toBe(false);
      expect(await sendingSecond).toBe(true);

      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ prompt: expect.stringContaining("second queued") }));
      expect(useChatStore.getState().bySession[key].queue.map(({ id }) => id)).toEqual([first.id]);
    } finally {
      pending.resolve({ id: "A", name: "A", icon: null, prompt: "A instructions", promptHash: "a" });
      clearSelectedBot(WS, tab.sessionId);
    }
  });

  it("finishes an unchanged selection on its original thread after switching tabs", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const sending = useChatStore.getState().send("send on original thread", []);
    const other = { ...tab, sessionId: "other-preset-thread" };
    selectSelectedBot(WS, other.sessionId, assistant("B"));
    freezeSelectedBotBlock(WS, other.sessionId, "B instructions");
    const selectedB = getSelectedBot(WS, other.sessionId);
    useChatStore.setState({ active: other, openTabs: [tab, other] });
    try {
      pending.resolve({ id: "A", name: "A", icon: null, prompt: "A instructions", promptHash: "a" });
      await sending;
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ sessionId: tab.sessionId, prompt: expect.stringContaining("A instructions") }));
      expect(getSelectedBot(WS, tab.sessionId)?.block).toContain("A instructions");
      expect(getSelectedBot(WS, other.sessionId)).toBe(selectedB);
      expect(selectedB).toMatchObject({ id: "B", block: "B instructions" });
      expect(useChatStore.getState().active).toBe(other);
      expect(useChatStore.getState().bySession[key].messages[0].text).toContain("A instructions");
    } finally {
      clearSelectedBot(WS, tab.sessionId);
      clearSelectedBot(WS, other.sessionId);
    }
  });
});

describe("closed history budget after asynchronous updates", () => {
  const engine = "codex";
  const sessionId = "cache-native";
  const runId = "cache-run";
  const key = sessionKey(engine, sessionId, WS);
  const event = { engine, sessionId, runId };
  const done = { ...event, seq: 1, kind: "done" as const, data: { usage: null } };
  // One tool result exceeds the entire closed-tab budget.
  const largeRow = { seq: 1, role: "tool", text: "", result: "x".repeat(8_000_000), ts: null };
  let emit: Parameters<typeof listenEngineEvents>[0];

  beforeAll(async () => {
    resetStore();
    await useChatStore.getState().init();
    emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
  });
  beforeEach(resetStore);
  afterEach(() => {
    runRouting.delete(runId);
    untrackRun(runId);
    settledRuns.delete(runId);
    resetStore();
    useChatStore.setState({ sessions: [] });
  });

  it.each([false, true])("checks the tab again when history lands (reopened=%s)", async (reopened) => {
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(engine, sessionId, WS);
    useChatStore.getState().closeTab(engine, sessionId, WS);
    if (reopened) await useChatStore.getState().selectSession(engine, sessionId, WS);
    page.resolve({ messages: [largeRow], subagentHistory: [], nextBefore: null });
    await loading;
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(reopened ? 1 : 0);
  });

  async function closeRunningTab(id: string | null) {
    const tab = { engine, sessionId: id, workspacePath: WS };
    const from = sessionKey(engine, id, WS);
    runRouting.set(runId, from);
    useChatStore.setState({
      active: tab, openTabs: [tab],
      bySession: { [from]: { ...EMPTY_SESSION, streaming: true, messages: [largeRow] } },
      streamingByKey: { [from]: true },
    });
    useChatStore.getState().closeTab(engine, id, WS);
    await Promise.resolve();
    expect(useChatStore.getState().openTabs).toHaveLength(0);
    expect(useChatStore.getState().bySession[from]?.messages).toHaveLength(1);
  }

  it.each(["done", "error"] as const)("releases the closed transcript on %s without another close", async (kind) => {
    await closeRunningTab(sessionId);
    emit([kind === "done" ? done : { ...event, seq: 1, kind, data: "failed" }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(0);
  });

  it("keeps a tab reopened before the terminal event's cleanup runs", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await useChatStore.getState().selectSession(engine, sessionId, WS);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages).toHaveLength(1);
  });

  it("keeps the transcript when a run resumes in the same batch, then releases it on the final done", async () => {
    await closeRunningTab(sessionId);
    emit([done, { ...event, seq: 2, kind: "turn_resumed", data: null }]);
    await Promise.resolve();
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(useChatStore.getState().bySession[key]?.messages).toHaveLength(1);
    emit([{ ...done, seq: 3 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(0);
  });

  it("requires an explicit resume after eviction, then budgets the follow-up too", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    emit([{ ...event, seq: 2, kind: "message", data: largeRow }]);
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    emit([{ ...event, seq: 3, kind: "turn_resumed", data: null },
      { ...event, seq: 4, kind: "message", data: largeRow }]);
    const state = useChatStore.getState();
    expect(state.streamingByKey[key]).toBe(true);
    expect(state.bySession[key].historyEvicted).toBe(true);
    expect(state.bySession[key].messages).toHaveLength(1);
    emit([{ ...done, seq: 5 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
  });

  it("does not restore an evicted follow-up route after deletion", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    await useChatStore.getState().deleteSession(engine, sessionId);
    emit([{ ...event, seq: 2, kind: "turn_resumed", data: null }]);
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(runRouting.has(runId)).toBe(false);
  });

  it("does not send late events to a different engine sharing the native id", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    const other = sessionKey("omp", sessionId, WS);
    useChatStore.setState({ bySession: { [other]: EMPTY_SESSION } });
    emit([{ ...event, seq: 2, kind: "warn", data: "late" },
      { ...event, seq: 3, kind: "usage", data: { input_tokens: 42 } }]);
    expect(useChatStore.getState().bySession[other]).toBe(EMPTY_SESSION);
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    emit([{ ...event, runId: "observed", seq: 4, kind: "message", data: largeRow }]);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    emit([{ ...done, runId: "observed", seq: 5 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(useChatStore.getState().bySession[other]).toBe(EMPTY_SESSION);
    settledRuns.delete("observed");
  });

  it("merges a plan arriving after eviction with the reloaded transcript", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    const review: PlanReview = {
      planId: "after", revision: 1, engine, sessionId, workspacePath: WS, runId,
      title: "Plan", content: "Plan", contentHash: "hash", complete: true, reviewKind: "next_turn",
      nativePlanId: null, execPermission: "auto", status: "awaiting_review", execution: "not_started",
      decisionIntentAt: null, appliedAt: null, createdAt: 1, updatedAt: 1, supersededBy: null,
    };
    emit([{ ...event, seq: 2, kind: "plan_review", data: review }]);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [largeRow], subagentHistory: [], nextBefore: null,
    });
    await useChatStore.getState().selectSession(engine, sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages.map(m => m.role)).toEqual(["tool", "plan_review"]);
  });

  it("a history read across an explicit resume cannot erase the live follow-up", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(engine, sessionId, WS);
    emit([{ ...event, seq: 2, kind: "turn_resumed", data: null },
      { ...event, seq: 3, kind: "message", data: { ...largeRow, result: "follow-up" } }]);
    page.resolve({ messages: [largeRow], subagentHistory: [], nextBefore: null });
    await loading;
    await useChatStore.getState().selectSession(engine, sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages.map(m => m.result)).toEqual(["follow-up"]);
    emit([{ ...done, seq: 4 }]);
    const messages = [largeRow, { ...largeRow, seq: 2, result: "follow-up" }];
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages, subagentHistory: [], nextBefore: null });
    await useChatStore.getState().selectSession(engine, sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages).toEqual(messages);
    expect(useChatStore.getState().bySession[key].historyEvicted).toBe(false);
  });

  it("follows a closed first turn when its session event assigns the native id", async () => {
    await closeRunningTab(null);
    emit([{ ...event, sessionId: null, seq: 1, kind: "session", data: sessionId }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages).toHaveLength(1);
    emit([{ ...done, seq: 2 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(0);
  });

  it("follows a closed first turn when the send response assigns the native id", async () => {
    const tab = { engine, sessionId: null, workspacePath: WS };
    useChatStore.setState({ activeEngine: engine, active: tab, openTabs: [tab] });
    const launch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    useChatStore.getState().closeTab(engine, null, WS);
    launch.resolve({ runId, sessionId });
    await sending;
    emit([{ ...event, seq: 1, kind: "message", data: largeRow }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages).toHaveLength(2);
    emit([{ ...done, seq: 2 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(0);
  });

  it.each([true, false])("a late send response cannot revive routing (announced=%s)", async (announced) => {
    const tab = { engine, sessionId: null, workspacePath: WS };
    const pending = sessionKey(engine, null, WS);
    useChatStore.setState({ activeEngine: engine, active: tab, openTabs: [tab] });
    const launch = Promise.withResolvers<{ runId: string; sessionId: string }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const id = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    useChatStore.setState({ drafts: { [pending]: "next draft" } });
    useChatStore.getState().closeTab(engine, null, WS);
    if (announced) emit([{ ...event, runId: id, sessionId: null, seq: 1, kind: "session", data: sessionId }]);
    emit([{ ...event, runId: id, seq: 2, kind: "message", data: largeRow }, { ...done, runId: id, seq: 3 }]);
    await Promise.resolve();
    expect(runRouting.has(id)).toBe(false);
    launch.resolve({ runId: id, sessionId });
    await sending;
    expect(runRouting.has(id)).toBe(false);
    expect(useChatStore.getState().drafts[key]).toBe("next draft");
    expect(useChatStore.getState().bySession[pending]).toBeUndefined();
    emit([{ ...event, runId: id, seq: 4, kind: "turn_resumed", data: null }]);
    expect(runRouting.get(id)).toBe(key);
    emit([{ ...done, runId: id, seq: 5 }]);
    settledRuns.delete(id);
  });

  it.each(["draft", "sending", "rejected"] as const)(
    "a late receipt cannot claim a replacement pending tab (%s)", async (replacement) => {
      const tab = { engine, sessionId: null, workspacePath: WS };
      const pending = sessionKey(engine, null, WS);
      useChatStore.setState({ activeEngine: engine, active: tab, openTabs: [tab] });
      const original = Promise.withResolvers<{ runId: string; sessionId: string }>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(original.promise);
      const sending = useChatStore.getState().send("first", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      const id = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
      useChatStore.getState().closeTab(engine, null, WS);
      emit([{ ...event, runId: id, seq: 1, kind: "message", data: largeRow }, { ...done, runId: id }]);
      await Promise.resolve();
      expect(useChatStore.getState().bySession[pending]).toBeUndefined();

      useChatStore.getState().startNewChat(WS, engine);
      if (replacement !== "draft") {
        vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: null });
        await useChatStore.getState().send("second", []);
      }
      useChatStore.setState({ drafts: { [pending]: "another draft" } });
      const before = useChatStore.getState();
      if (replacement === "rejected") original.reject(new Error("late receipt"));
      else original.resolve({ runId: id, sessionId });
      await sending;
      const after = useChatStore.getState();
      expect(after.active).toEqual(before.active);
      expect(after.bySession[pending]).toBe(before.bySession[pending]);
      expect(after.drafts[pending]).toBe("another draft");
      expect(after.streamingByKey).toEqual(before.streamingByKey);
      expect(runRouting.has(id)).toBe(false);
      settledRuns.delete(id);
    },
  );

});

describe("stop during an in-flight send", () => {
  beforeEach(resetStore);

  it("kills the run when Stop is pressed before sendMessage resolves", async () => {
    // Existing resumed session: the tab already carries a native id, so the
    // send takes the run-routing branch (no id adoption).
    const tab = { engine: "omp", sessionId: "sess-42", workspacePath: WS };
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });

    // Hold the actual launch open so Stop precedes its acknowledgement.
    const { promise, resolve: resolveSend } = Promise.withResolvers<{
      runId: string;
      sessionId: string | null;
    }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(promise);

    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    // User presses Stop mid-flight.
    await useChatStore.getState().interrupt();
    expect(useChatStore.getState().bySession["omp/sess-42"]?.interrupted).toBe(
      true,
    );
    // The stop could not have killed anything yet: no run id existed.
    expect(vi.mocked(ipc.interruptSession)).not.toHaveBeenCalledWith("run-9");

    resolveSend({ runId: "run-9", sessionId: null });
    expect(await sending).toBe(false);

    // sendPrompt saw the interrupted flag once the ids materialized and
    // killed the run that Stop could not reach.
    expect(vi.mocked(ipc.interruptSession)).toHaveBeenCalledWith("run-9");
  });

  it.each(["false", "reject"])("keeps the active run and permits retry when session Stop %s", async (failure) => {
    const tab = { engine: "omp", sessionId: "stop-retry-session", workspacePath: WS };
    const key = "omp/stop-retry-session";
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "stop-retry-run", sessionId: tab.sessionId });
    await useChatStore.getState().send("keep running", []);
    expect(runRouting.get("stop-retry-run")).toBe(key);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);

    vi.mocked(ipc.interruptSession).mockImplementation(async () => failure === "false" ? false : Promise.reject(new Error("stop IPC unavailable")));
    await expect(useChatStore.getState().interrupt(tab)).rejects.toThrow("run_stop_failed");
    expect(useChatStore.getState().bySession[key].interrupted).toBe(false);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(runRouting.get("stop-retry-run")).toBe(key);

    vi.mocked(ipc.interruptSession).mockReset();
    vi.mocked(ipc.interruptSession).mockResolvedValue(true);
    await useChatStore.getState().interrupt(tab);
    expect(useChatStore.getState().bySession[key].interrupted).toBe(true);
    expect(useChatStore.getState().streamingByKey[key]).toBeUndefined();
    expect(runRouting.has("stop-retry-run")).toBe(false);
  });

  it("surfaces a rejected run stop even when the session stop was accepted", async () => {
    const tab = { engine: "omp", sessionId: "partial-stop-session", workspacePath: WS };
    const key = "omp/partial-stop-session";
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [tab],
      active: tab,
      bySession: { [key]: { ...EMPTY_SESSION, streaming: true, interrupted: false } },
      streamingByKey: { [key]: true },
    });
    runRouting.set("accepted-stop-run", key);
    runRouting.set("rejected-stop-run", key);
    vi.mocked(ipc.interruptSession).mockImplementation(async (id) => {
      if (id === tab.sessionId || id === "accepted-stop-run") return true;
      return false;
    });

    await expect(useChatStore.getState().interrupt(tab)).rejects.toThrow("run_stop_failed");

    expect(runRouting.has("accepted-stop-run")).toBe(false);
    expect(runRouting.get("rejected-stop-run")).toBe(key);
    expect(useChatStore.getState().bySession[key].interrupted).toBe(false);
    expect(useChatStore.getState().bySession[key].streaming).toBe(true);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
  });

  it("does not launch a stopped before-turn generation after a replacement starts", async () => {
    const tab = { engine: "omp", sessionId: "preparing-42", workspacePath: WS };
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });
    const preparation = Promise.withResolvers<void>();
    const beforeTurns: string[] = [];
    const started: string[] = [];
    const finished: string[] = [];
    const dispose = registerTurnHooks("test.stop-preparation", {
      beforeTurn: (event) => {
        beforeTurns.push(event.turnId);
        if (beforeTurns.length === 1) return preparation.promise;
      },
      onTurnStarted: (event) => { started.push(event.turnId); },
      afterTurn: (event) => { finished.push(event.turnId); },
    });
    const first = useChatStore.getState().send("stopped", []);
    try {
      await vi.waitFor(() => expect(beforeTurns).toHaveLength(1));
      await useChatStore.getState().interrupt();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(started).toEqual([]);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "run-replacement", sessionId: "preparing-42" });
      await useChatStore.getState().send("replacement", []);
      preparation.resolve();
      await first;
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(started).toEqual([beforeTurns[1]]);
      handleEngineEvents([
        { runId: "run-replacement", sessionId: "preparing-42", engine: "omp", seq: 1, kind: "done", data: { usage: null } },
      ], engineDeps());
      await Promise.resolve();
      expect(finished).toEqual(started);
    } finally {
      preparation.resolve();
      await first;
      dispose();
    }
  });

  it("cancels only the old run when its acknowledgement follows a replacement launch", async () => {
    const tab = { engine: "omp", sessionId: "overlap-session", workspacePath: WS };
    const key = "omp/overlap-session";
    useChatStore.setState({ activeEngine: "omp", openTabs: [tab], active: tab });
    const oldLaunch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(oldLaunch.promise);
    const started: string[] = [];
    const finished: Array<{ turnId: string; status: string }> = [];
    const dispose = registerTurnHooks("test.overlapping-launches", {
      onTurnStarted: (event) => { started.push(event.turnId); },
      afterTurn: (event) => { finished.push({ turnId: event.turnId, status: event.status }); },
    });
    const oldSending = useChatStore.getState().send("first", []);
    try {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      await useChatStore.getState().interrupt();
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "run-overlap-b", sessionId: tab.sessionId });
      await useChatStore.getState().send("replacement", []);
      const replacementTurnId = started[1];
      vi.mocked(ipc.interruptSession).mockClear();
      oldLaunch.resolve({ runId: "run-overlap-a", sessionId: tab.sessionId });
      await oldSending;
      expect(ipc.interruptSession).toHaveBeenCalledWith("run-overlap-a");
      expect(ipc.interruptSession).not.toHaveBeenCalledWith(tab.sessionId);
      expect(ipc.interruptSession).not.toHaveBeenCalledWith("run-overlap-b");
      expect(useChatStore.getState().streamingByKey[key]).toBe(true);
      expect(finished).toEqual([{ turnId: started[0], status: "cancelled" }]);
      handleEngineEvents([
        { runId: "run-overlap-b", sessionId: tab.sessionId, engine: "omp", seq: 1, kind: "done", data: { usage: null } },
      ], engineDeps());
      await Promise.resolve();
      expect(finished).toEqual([
        { turnId: started[0], status: "cancelled" },
        { turnId: replacementTurnId, status: "completed" },
      ]);
    } finally {
      oldLaunch.resolve({ runId: "run-overlap-a", sessionId: tab.sessionId });
      await oldSending;
      dispose();
    }
  });
});

describe("compactContext and refreshSessionUsage", () => {
  beforeEach(resetStore);

  it("retries a successful but unchanged history read until the final usage is persisted", async () => {
    const key = "codex/delayed-write";
    const previous = { input_tokens: 1000, model_context_window: 200000 };
    const latest = { input_tokens: 90000, model_context_window: 1000000 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, usage: previous } } });
    vi.mocked(ipc.loadSessionPage)
      .mockResolvedValueOnce({ messages: [{ usage: previous }] } as any)
      .mockResolvedValueOnce({ messages: [{ usage: latest }] } as any);
    await useChatStore.getState().refreshSessionUsage(key);
    expect(useChatStore.getState().bySession[key].usage).toEqual(latest);
  });

  it.each(["CCGUI_CODEX_HISTORY_RECOVERY_FAILED", Error("CCGUI_CODEX_HISTORY_RECOVERY_FAILED")])(
    "keeps draft, attachments and queue when Codex history recovery fails (%s)", async error => {
      const tab = { engine: "codex", sessionId: "torn", workspacePath: WS };
      const key = "codex/torn";
      useChatStore.setState({ active: tab, openTabs: [tab], composerAttachments: {},
        bySession: { [key]: { ...EMPTY_SESSION } } });
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        useChatStore.getState().queueMessage("later", [], undefined, tab);
        throw error;
      });
      await useChatStore.getState().send("recover me", ["paste.png"]);
      const state = useChatStore.getState();
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(state.bySession[key].queue.map(item => item.text)).toEqual(["later"]);
      expect(state.bySession[key].streaming).toBe(false);
      expect(state.bySession[key].messages).toHaveLength(0);
      expect(state.drafts[key]).toBe("recover me");
      expect(state.composerAttachments[key].images).toEqual(["paste.png"]);
      expect(state.bySession[key].error).toContain("Codex");
      expect(state.bySession[key].error).not.toContain("CCGUI_");
    },
  );

  it("refreshes an existing session before sending without waiting for history", async () => {
    const tab = { engine: "codex", sessionId: "before-send", workspacePath: WS };
    const key = "codex/before-send";
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
    const history = Promise.withResolvers<any>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(history.promise);
    await useChatStore.getState().send("hello", []);
    expect(ipc.loadSessionPage).toHaveBeenLastCalledWith("codex", "before-send", 100);
    expect(ipc.sendMessage).toHaveBeenCalled();
    history.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
  });

  it.each([true, false])("restores an unsent prompt without draining the queue (resume first: %s)", async (resumeFirst) => {
    const tab = { engine: "claude", sessionId: "race", workspacePath: WS };
    const key = "claude/race";
    const event = { runId: "parked", sessionId: "race", engine: "claude" };
    useChatStore.setState({
      active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked"] } },
    });
    const drainQueue = vi.fn();
    const deps = { ...engineDeps(), drainQueue };
    const resume = () => handleEngineEvents([{ ...event, seq: 2, kind: "turn_resumed", data: null }], deps);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      useChatStore.getState().setDraft(key, "new draft");
      useChatStore.getState().setComposerAttachments(key, { images: ["new.png"], previews: {}, error: null });
      useChatStore.getState().queueMessage("queued", [], undefined, tab);
      if (resumeFirst) resume();
      throw new Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await useChatStore.getState().send("hello", ["old.png"]);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    expect(useChatStore.getState().bySession[key].queue).toHaveLength(1);
    expect(drainQueue).not.toHaveBeenCalled();
    if (!resumeFirst) resume();
    expect(useChatStore.getState().bySession[key].streaming).toBe(true);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(useChatStore.getState().bySession[key].error).toBeTruthy();
    handleEngineEvents([
      { ...event, seq: 3, kind: "delta", data: "background" },
      { ...event, seq: 4, kind: "done", data: {} },
    ], deps);
    const state = useChatStore.getState();
    expect(state.bySession[key].messages.some(m => m.text === "hello")).toBe(false);
    expect(state.drafts[key]).toBe("hello\nnew draft");
    expect(state.composerAttachments[key].images).toEqual(["old.png", "new.png"]);
    expect(state.bySession[key].streaming).toBe(false);
    expect(drainQueue).toHaveBeenCalledExactlyOnceWith(key);
  });

  it("finishes a Claude insertion before its late IPC acknowledgement exactly once", async () => {
    const tab = { engine: "claude", sessionId: "early", workspacePath: WS };
    const key = "claude/early";
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["old"] } } });
    const finished: string[] = [];
    const dispose = registerTurnHooks("test.claude-early", {
      afterTurn: e => { finished.push(e.turnId); },
    });
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
        const done = { engine: "claude", runId: runId!, sessionId: "early", kind: "done" as const, data: {}, seq: 1 };
        handleEngineEvents([{ ...done, runId: "old" }, done, done], engineDeps());
        return { runId: runId!, sessionId: "early" };
      });
      await useChatStore.getState().send("hello", []);
      await vi.waitFor(() => expect(finished).toEqual([vi.mocked(ipc.sendMessage).mock.calls[0][0].runId]));
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
      expect(useChatStore.getState().bySession[key].error).toBeFalsy();
    } finally {
      dispose();
    }
  });

  it("refreshes again when a send fails before any engine event", async () => {
    const tab = { engine: "codex", sessionId: "failed-send", workspacePath: WS };
    const key = "codex/failed-send";
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
    vi.mocked(ipc.loadSessionPage).mockClear();
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("spawn failed"));
    await useChatStore.getState().send("hello", []);
    expect(ipc.loadSessionPage).toHaveBeenCalledTimes(2);
    expect(useChatStore.getState().bySession[key].streaming).toBe(false);
  });

  it("refreshing a closed background session reads its own id, not the active tab", async () => {
    const active = { engine: "claude", sessionId: "foreground", workspacePath: WS };
    const key = "codex/background";
    useChatStore.setState({ active, openTabs: [active], bySession: { [key]: { ...EMPTY_SESSION } } });
    await useChatStore.getState().refreshSessionUsage(key);
    expect(ipc.loadSessionPage).toHaveBeenLastCalledWith("codex", "background", 100);
  });

  it("a slow refresh cannot overwrite newer live usage or lose a 1M window", async () => {
    const key = "codex/refresh-race";
    const oldUsage = { input_tokens: 1000, model_context_window: 1_000_000 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, usage: oldUsage } } });
    const history = Promise.withResolvers<any>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(history.promise);
    const refreshing = useChatStore.getState().refreshSessionUsage(key);
    const latestUsage = { input_tokens: 90000, model_context_window: 1_000_000 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, usage: latestUsage } } });
    history.resolve({ messages: [{ usage: { input_tokens: 2000 } }] });
    await refreshing;
    expect(useChatStore.getState().bySession[key].usage).toBe(latestUsage);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages: [{ usage: { input_tokens: 91000 } }] } as any);
    await useChatStore.getState().refreshSessionUsage(key);
    expect(useChatStore.getState().bySession[key].usage).toEqual({ input_tokens: 91000, model_context_window: 1_000_000 });
  });

  it("a claude turn-sum settles down to the smaller occupancy the file holds", async () => {
    const key = "claude/turn-sum";
    // What a claude result line carries: every request of the turn added up
    // (billing), which is far past the window the meter measures against. The
    // transcript keeps the last request's prompt — the real occupancy.
    const turnSum = {
      input_tokens: 51_755,
      output_tokens: 5_713,
      cache_read_input_tokens: 4_900_000,
      model_context_window: 1_000_000,
    };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, usage: turnSum } } });
    const occupancy = {
      input_tokens: 600,
      output_tokens: 927,
      cache_read_input_tokens: 162_176,
    };
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [{ seq: 1, role: "assistant", text: "hi", ts: "2026-09-18T00:00:00Z", usage: occupancy }],
    } as any);
    await useChatStore.getState().refreshSessionUsage(key);
    // The decrease must land — a re-read is newer than a turn sum, not staler —
    // while the window only the live report knew survives the swap.
    expect(useChatStore.getState().bySession[key]?.usage).toEqual({
      ...occupancy,
      model_context_window: 1_000_000,
    });
  });

  it("refreshSessionUsage updates session usage from session history", async () => {
    const tab = { engine: "claude", sessionId: "sess-compact", workspacePath: WS };
    const key = "claude/sess-compact";
    useChatStore.setState({
      activeEngine: "claude",
      openTabs: [tab],
      active: tab,
      bySession: {
        [key]: { ...EMPTY_SESSION },
      },
    });

    const mockUsage = { inputTokens: 1200, outputTokens: 300, totalTokens: 1500 };
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [
        {
          seq: 1,
          role: "assistant",
          text: "hello",
          ts: "2026-09-10T12:00:00Z",
          usage: mockUsage,
        },
      ] as any,
      nextBefore: null,
      subagentHistory: [],
    });

    await useChatStore.getState().refreshSessionUsage(key);

    expect(ipc.loadSessionPage).toHaveBeenCalledWith("claude", "sess-compact", 100);
    expect(useChatStore.getState().bySession[key]?.usage).toEqual(mockUsage);
  });

  it("loadHistoryPage routes remote metas through loadRemoteSessionPage", async () => {
    useChatStore.setState({
      sessions: [
        {
          engine: "codex",
          sessionId: "remote-1",
          workspacePath: WS,
          filePath: "",
          fileSize: 0,
          fileMtimeMs: 0,
          title: "remote",
          preview: "",
          createdAt: null,
          updatedAt: null,
          messageCount: 0,
          pinned: false,
          customTitle: null,
          remote: true,
          remotePath: "/home/u/x.jsonl",
        } as any,
      ],
    });
    await useChatStore.getState().selectSession("codex", "remote-1", WS);
    expect(ipc.loadRemoteSessionPage).toHaveBeenCalledWith(WS, "codex", "remote-1", "/home/u/x.jsonl", 100, undefined);
    expect(ipc.loadSessionPage).not.toHaveBeenCalledWith("codex", "remote-1", 100);
  });

  it("deleteSession routes remote metas through deleteRemoteSession", async () => {
    const remoteMeta: SessionMeta = {
      engine: "dsh",
      sessionId: "remote-1",
      workspacePath: WS,
      filePath: "",
      fileSize: 0,
      fileMtimeMs: 0,
      title: "remote",
      preview: "",
      createdAt: null,
      updatedAt: null,
      messageCount: 0,
      pinned: false,
      customTitle: null,
      remote: true,
      remotePath: "/home/u/.dsh/sessions/-tmp-ws/s-1/session.jsonl.zstd",
    };
    const localMeta: SessionMeta = { ...remoteMeta, engine: "omp", sessionId: "local-1", remote: false, remotePath: undefined };
    useChatStore.setState({ sessions: [remoteMeta, localMeta] });

    await useChatStore.getState().deleteSession("dsh", "remote-1");
    expect(ipc.deleteRemoteSession).toHaveBeenCalledWith(
      WS,
      "dsh",
      "remote-1",
      "/home/u/.dsh/sessions/-tmp-ws/s-1/session.jsonl.zstd",
    );
    expect(ipc.deleteSession).not.toHaveBeenCalled();
    expect(useChatStore.getState().sessions.map((s) => s.sessionId)).toEqual(["local-1"]);

    await useChatStore.getState().deleteSession("omp", "local-1");
    expect(ipc.deleteSession).toHaveBeenCalledWith("omp", "local-1");
    expect(useChatStore.getState().sessions).toEqual([]);
  });

  it("preserves the active Claude session when native deletion or rename is refused", async () => {
    const meta: SessionMeta = {
      engine: "claude", sessionId: "busy-native", workspacePath: WS,
      filePath: "/tmp/busy-native.jsonl", fileSize: 1, fileMtimeMs: 1,
      title: "原名", customTitle: null, preview: "", createdAt: 1, updatedAt: 1,
      messageCount: 1, pinned: false,
    };
    const key = "claude/busy-native";
    const current = { ...EMPTY_SESSION, streaming: true };
    const tab = { engine: "claude", sessionId: "busy-native", workspacePath: WS };
    useChatStore.setState({ sessions: [meta], openTabs: [tab], active: tab,
      bySession: { [key]: current }, streamingByKey: { [key]: true } });
    vi.mocked(ipc.deleteSession).mockRejectedValueOnce("CCGUI_SESSION_NATIVE_BUSY: running");
    await useChatStore.getState().deleteSession("claude", "busy-native");
    expect(useChatStore.getState().sessions).toEqual([meta]);
    expect(useChatStore.getState().openTabs).toEqual([tab]);
    expect(useChatStore.getState().bySession[key]).toBe(current);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(useChatStore.getState().actionError).toBeTruthy();
    vi.mocked(ipc.renameSession).mockRejectedValueOnce("CCGUI_SESSION_NATIVE_BUSY: saving");
    await useChatStore.getState().renameSession("claude", "busy-native", "新名");
    expect(useChatStore.getState().sessions[0].title).toBe("原名");
    expect(useChatStore.getState().actionError).toBeTruthy();
  });

  it("archiveSession hides the row, closes its tab, and remembers the key", async () => {
    const meta: SessionMeta = {
      engine: "codex",
      sessionId: "archive-1",
      workspacePath: WS,
      filePath: "/tmp/archive-1.jsonl",
      fileSize: 1,
      fileMtimeMs: 1,
      title: "archive me",
      preview: "",
      createdAt: 1,
      updatedAt: 2,
      messageCount: 1,
      pinned: false,
      customTitle: null,
    };
    const tab = { engine: meta.engine, sessionId: meta.sessionId, workspacePath: WS };
    useChatStore.setState({
      sessions: [meta],
      openTabs: [tab],
      active: tab,
      bySession: { "codex/archive-1": { ...EMPTY_SESSION } },
    });

    await useChatStore.getState().archiveSession(meta);

    expect(ipc.archiveSession).toHaveBeenCalledWith(meta);
    expect(useChatStore.getState().sessions).toEqual([]);
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(useChatStore.getState().active).toBeNull();
    expect(useChatStore.getState().archivedSessionKeys["codex/archive-1"]).toBe(true);
    expect(useChatStore.getState().bySession["codex/archive-1"]).toBeUndefined();
  });

  it("pinModels(updates, false) 只更新内存 models,不触碰 persisted 默认", async () => {
    vi.mocked(ipc.updateAppSettings).mockClear();
    await useChatStore.getState().pinModels({ omp: "remote-only-model" }, false);
    expect(useChatStore.getState().models.omp).toBe("remote-only-model");
    expect(ipc.updateAppSettings).not.toHaveBeenCalled();
  });

  it("pinModels 默认 persist:写 settings.defaultModels", async () => {
    vi.mocked(ipc.updateAppSettings).mockClear();
    await useChatStore.getState().pinModels({ omp: "m1" });
    expect(useChatStore.getState().models.omp).toBe("m1");
    expect(ipc.updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ defaultModels: expect.objectContaining({ omp: "m1" }) }),
    );
  });

  it("compactContext sends /compact and invokes refreshSessionUsage after compaction finishes", async () => {
    const tab = { engine: "claude", sessionId: "sess-compact", workspacePath: WS };
    const key = "claude/sess-compact";
    useChatStore.setState({
      activeEngine: "claude",
      openTabs: [tab],
      active: tab,
      bySession: {
        [key]: {
          ...EMPTY_SESSION,
          usage: { inputTokens: 50000, outputTokens: 5000 },
        },
      },
      streamingByKey: {},
    });

    const newUsage = { inputTokens: 10000, outputTokens: 1000 };
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [
        {
          seq: 2,
          role: "assistant",
          text: "compacted",
          ts: "2026-09-10T12:00:00Z",
          usage: newUsage,
        },
      ] as any,
      nextBefore: null,
      subagentHistory: [],
    });

    const compactPromise = useChatStore.getState().compactContext(key, { trigger: "threshold" });
    expect(useChatStore.getState().bySession[key]?.compaction).toMatchObject({
      automatic: false,
      trigger: "threshold",
    });

    // Verify /compact message was sent
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "/compact" }),
    ));

    // Simulate completion by clearing streamingByKey
    useChatStore.setState({
      streamingByKey: {},
      bySession: {
        ...useChatStore.getState().bySession,
        [key]: {
          ...useChatStore.getState().bySession[key]!,
          streaming: false,
        },
      },
    });

    await compactPromise;

    expect(ipc.loadSessionPage).toHaveBeenCalledWith("claude", "sess-compact", 100);
    expect(useChatStore.getState().bySession[key]?.usage).toEqual(newUsage);
    expect(useChatStore.getState().bySession[key]?.compaction).toBeNull();
  });
});

describe("model selection is per session", () => {
  beforeEach(resetStore);

  const sess = (id: string) => ({
    engine: "omp",
    sessionId: id,
    workspacePath: WS,
  });

  it("picking a model inside a session leaves the engine default alone", async () => {
    // Two sessions of the SAME CLI: the complaint is that choosing a model in
    // one changed the other, because the pick was written as the engine-wide
    // default.
    const a = sess("s-a");
    const b = sess("s-b");
    useChatStore.setState({ activeEngine: "omp", openTabs: [a, b], active: a });

    await useChatStore.getState().setModel("omp", "deepseek-v4-flash");

    expect(useChatStore.getState().models.omp).toBe("kimi-k3");
    const tabA = useChatStore.getState().openTabs.find((t) => t.sessionId === "s-a");
    const tabB = useChatStore.getState().openTabs.find((t) => t.sessionId === "s-b");
    expect(tabA?.model).toBe("deepseek-v4-flash");
    expect(tabB?.model).toBeUndefined();
  });

  it("a pending new chat still edits the engine default", async () => {
    // The starting choice for future conversations is made on a new-chat tab.
    useChatStore.setState({ activeEngine: "omp", openTabs: [], active: null });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "glm-5.3-flash");

    expect(useChatStore.getState().models.omp).toBe("glm-5.3-flash");
    // and the pending tab carries it too
    expect(useChatStore.getState().active?.model).toBe("glm-5.3-flash");
  });

  it("continues a session on the model that session last requested", async () => {
    const a = sess("s-a");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [a],
      active: a,
      models: { omp: "kimi-k3" },
      bySession: {
        "omp/s-a": {
          ...EMPTY_SESSION,
          requestedModel: "glm-5.3-flash",
          messages: [
            { seq: 1, role: "assistant", text: "hi", ts: null, model: "glm-5.3-flash" },
          ],
        },
      },
    });

    await useChatStore.getState().send("next", []);

    // Not the engine default: the conversation keeps its own model.
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "glm-5.3-flash" }),
    );
  });

  it("prefers the session's reported model over its history", async () => {
    const a = sess("s-a");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [a],
      active: a,
      models: { omp: "kimi-k3" },
      bySession: {
        "omp/s-a": {
          ...EMPTY_SESSION,
          activeModel: "gpt-5.6-luna",
          requestedModel: "gpt-5.6-luna",
          messages: [
            { seq: 1, role: "assistant", text: "hi", ts: null, model: "glm-5.3-flash" },
          ],
        },
      },
    });

    await useChatStore.getState().send("next", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "gpt-5.6-luna" }),
    );
  });

  it("an explicit per-session pick wins over the reported model", async () => {
    const a = sess("s-a");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [{ ...a, model: "claude-opus-5" }],
      active: { ...a, model: "claude-opus-5" },
      models: { omp: "kimi-k3" },
      bySession: {
        "omp/s-a": { ...EMPTY_SESSION, activeModel: "gpt-5.6-luna", requestedModel: "gpt-5.6-luna" },
      },
    });

    await useChatStore.getState().send("next", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "claude-opus-5" }),
    );
  });
  it("keeps an existing session's effort out of the engine default and sibling sessions", async () => {
    const a = sess("s-a");
    const b = sess("s-b");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [a, b],
      active: a,
      efforts: { omp: "medium" },
    });

    await useChatStore.getState().setEffort("omp", "max");

    expect(useChatStore.getState().efforts.omp).toBe("medium");
    expect(vi.mocked(ipc.rememberSessionEffort)).toHaveBeenCalledWith(
      "omp",
      "s-a",
      "max",
    );
    useChatStore.setState({ active: b });
    await useChatStore.getState().send("next", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenLastCalledWith(
      expect.objectContaining({ effort: "medium" }),
    );
  });

  it("ignores a stale persisted tab effort for a native session", async () => {
    const stale = { ...sess("s-a"), effort: "max" as const };
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [stale],
      active: stale,
      efforts: { omp: "medium" },
      bySession: {
        "omp/s-a": { ...EMPTY_SESSION, activeEffort: "low" },
      },
    });

    await useChatStore.getState().send("next", []);

    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ effort: "low" }),
    );
  });
});

describe("refreshSessions and the not-yet-scanned session", () => {
  beforeEach(() => {
    resetStore();
    useChatStore.setState({ sessions: [], engines: [], workspaces: [] });
    vi.mocked(ipc.listSessions).mockResolvedValue([]);
  });

  const meta = (sessionId: string, title = "新会话"): SessionMeta => ({
    engine: "omp",
    sessionId,
    workspacePath: WS,
    filePath: "",
    fileSize: 0,
    fileMtimeMs: 0,
    title,
    preview: "",
    createdAt: 1,
    updatedAt: 2,
    messageCount: 1,
    pinned: false,
    customTitle: null,
  });

  it.each(["init", "refreshSessions", "refreshEngines"] as const)(
    "keeps the synchronized Codex name when an older %s snapshot arrives last",
    async (action) => {
      const original = { ...meta("thread", "旧名"), engine: "codex" };
      const pending = Promise.withResolvers<SessionMeta[]>();
      vi.mocked(ipc.listSessions)
        .mockReturnValueOnce(pending.promise)
        .mockResolvedValueOnce([{ ...original, title: "新标题😀" }]);
      const older = useChatStore.getState()[action]();
      await useChatStore.getState().refreshSessions();
      pending.resolve([original]);
      await older;
      expect(useChatStore.getState().sessions.map((s) => s.title)).toEqual(["新标题😀"]);
    },
  );

  it.each(["init", "refreshEngines"] as const)(
    "a late %s cannot hide newly enabled Codex sessions",
    async (action) => {
      const codex = { id: "codex", available: true, enabled: true, supportsImages: true, permissions: [] };
      const pending = Promise.withResolvers<SessionMeta[]>();
      vi.mocked(ipc.listSessions)
        .mockReturnValueOnce(pending.promise)
        .mockResolvedValueOnce([{ ...meta("thread", "新标题"), engine: "codex" }]);
      vi.mocked(ipc.listEngines)
        .mockResolvedValueOnce([{ ...codex, enabled: false }])
        .mockResolvedValueOnce([codex]);
      const older = useChatStore.getState()[action]();
      await useChatStore.getState().refreshEngines();
      pending.resolve([]);
      await older;
      expect(useChatStore.getState().engines).toEqual([codex]);
      expect(useChatStore.getState().sessions.map((s) => s.title)).toEqual(["新标题"]);
    },
  );

  it("preserves the current session list on a partial engine refresh", async () => {
    const current = { ...meta("thread", "current"), engine: "codex" };
    useChatStore.setState({ sessions: [current] });
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([{ ...current, title: "partial" }]);
    vi.mocked(ipc.listArchivedSessions).mockRejectedValueOnce(new Error("unavailable"));
    await useChatStore.getState().refreshEngines();
    expect(useChatStore.getState().sessions).toEqual([current]);
  });

  it.each(["none", "end", "empty", "double", "middle", "new-request"])(
    "merges a Pi reply exactly once when the first history page arrives late (%s)",
    async (mode) => {
      const sessionId = "pi-first-page-" + mode;
      const event = { engine: "pi", sessionId, runId: "run-" + sessionId };
      const page = Promise.withResolvers<SessionPage>();
      vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
      const loading = useChatStore.getState().selectSession("pi", sessionId, WS);
      const prompt = { seq: 1, role: "user", text: "hi", ts: null };
      const reply = { seq: 2, role: "assistant", text: "中文🙂", ts: null };
      const marker = {
        seq: 3, role: COMPACT_SUMMARY_ROLE, text: mode === "empty" ? "" : "summary", ts: null,
      };
      const saved = [
        prompt,
        reply,
        ...(mode === "none" ? [] : [marker]),
        ...(mode === "middle" ? [{ seq: 4, role: "tool", text: "Read", ts: null }] : []),
        ...(mode === "double" ? [{ ...marker, seq: 4 }] : []),
        ...(mode === "new-request" ? [{ ...prompt, text: "another question", seq: 4 }] : []),
      ];
      handleEngineEvents([{ ...event, seq: 1, kind: "delta", data: reply.text }], engineDeps());
      if (mode === "middle") {
        handleEngineEvents([{
          ...event, seq: 2, kind: "message", data: { role: "tool", text: "Read", toolCallId: "read-1" },
        }], engineDeps());
      }
      const done = { ...event, seq: 4, kind: "done" as const, data: { usage: null } };
      if (mode === "end") handleEngineEvents([done], engineDeps());
      page.resolve({ messages: saved, nextBefore: null, subagentHistory: [] });
      await loading;
      if (mode === "middle") {
        handleEngineEvents([{
          ...event, seq: 3, kind: "message",
          data: { role: "tool", text: "Read", toolCallId: "read-1", patch: true, result: "ok" },
        }], engineDeps());
      }
      if (mode !== "end") handleEngineEvents([done], engineDeps());
      const rows = useChatStore.getState().bySession["pi/" + sessionId].messages;
      // A second request can legitimately receive identical text.
      const expected = mode === "new-request" ? [...saved, reply] : saved;
      expect(rows.map(m => [m.role, m.text])).toEqual(expected.map(m => [m.role, m.text]));
      expect(rows.map(m => m.seq)).toEqual(expected.map((_, i) => i + 1));
      if (mode === "middle") expect(rows[3]).toMatchObject({ toolCallId: "read-1", result: "ok" });
    },
  );

  it.each([false, true])("joins a live reply and question to the first page once (overlap=%s)", async (overlap) => {
    const sessionId = "observed-history";
    const key = "codex/" + sessionId;
    const event = { engine: "codex", sessionId, runId: "observed-history-run" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession("codex", sessionId, WS);
    handleEngineEvents([
      { ...event, seq: 1, kind: "delta", data: "中文🙂" },
      { ...event, seq: 2, kind: "question", data: {
        requestId: "ask-1", input: { questions: [{ question: "Which?", options: [{ label: "A" }] }] },
      } },
    ], engineDeps());
    const rows = () => useChatStore.getState().bySession[key].messages;
    expect(rows().map(m => m.text)).toEqual(["中文🙂", "Which?"]);
    const controlId = rows()[1].seq;
    const history = [{ seq: 10, role: "user", text: "past", ts: null }];
    if (overlap) history.push({ seq: 11, role: "assistant", text: "中文🙂", ts: null });
    page.resolve({ messages: history, nextBefore: 10, subagentHistory: [] });
    await loading;
    expect(rows().map(m => m.text)).toEqual(["past", "中文🙂", "Which?"]);
    expect(rows().map(m => m.seq)).toEqual([10, 11, 12]);
    await useChatStore.getState().respondToQuestion(key, controlId, { "Which?": "A" });
    expect(ipc.answerQuestion).toHaveBeenCalledWith(event.runId, "ask-1", { "Which?": "A" });
    expect(rows()[2].question?.status).toBe("answered");
    runRouting.delete(event.runId);
  });

  it("drains the pending prefix once and keeps the next delta on the same live row", async () => {
    const event = { engine: "codex", sessionId: "pending-prefix", runId: "prefix-run" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
    handleEngineEvents([{ ...event, seq: 1, kind: "delta", data: "中文🙂" }], engineDeps());
    page.resolve({ messages: [
      { seq: 7, role: "assistant", text: "中文🙂", ts: null },
      { seq: 8, role: "user", text: "again", ts: null },
      { seq: 9, role: "assistant", text: "中文🙂", ts: null },
    ], nextBefore: 7, subagentHistory: [] });
    await loading;
    handleEngineEvents([
      { ...event, seq: 2, kind: "delta", data: " and more" },
      { ...event, seq: 3, kind: "done", data: { usage: null } },
    ], engineDeps());
    const session = useChatStore.getState().bySession["codex/pending-prefix"];
    expect(session.messages.map(m => m.text)).toEqual(["中文🙂", "again", "中文🙂 and more"]);
    expect(session.messages.at(-1)).toMatchObject({ seq: 9, live: false });
    expect(session.nextBefore).toBe(7);
  });

  it("a late page preserves the partial reply and terminal error", async () => {
    const event = { engine: "codex", sessionId: "partial-error", runId: "partial-error-run" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
    handleEngineEvents([
      { ...event, seq: 1, kind: "delta", data: "partial" },
      { ...event, seq: 2, kind: "error", data: "session failed" },
    ], engineDeps());
    page.resolve({ messages: [{ seq: 1, role: "user", text: "past", ts: null }], nextBefore: null, subagentHistory: [] });
    await loading;
    const session = useChatStore.getState().bySession["codex/partial-error"];
    expect(session.messages.map(m => m.text)).toEqual(["past", "partial"]);
    expect(session).toMatchObject({ streaming: false, loading: false, error: "session failed" });
  });

  it.each(["starts", "receipts", "late", "interleaved"])(
    "reconciles one Codex patch with its per-file updates (%s)", async (order) => {
      const event = { engine: "codex", sessionId: "patch-" + order, runId: "patch-run-" + order };
      const page = Promise.withResolvers<SessionPage>();
      vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
      const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
      const args = "*** Begin Patch\n*** Update File: a.md\n*** Add File: b.md\n*** End Patch";
      const base = { role: "tool", text: "apply_patch" };
      const start = (i: number) => ({ ...base, toolCallId: "codex:file:call:1:" + i, args: { path: i ? "b.md" : "a.md" } });
      const ok = { ...start(0), patch: true, result: { status: "completed", details: { path: "a.md", diff: "+x" } } };
      const rejected = { ...start(1), patch: true, result: { status: "declined", isError: true } };
      let seq = 0;
      const send = (...data: ReturnType<typeof start>[]) => handleEngineEvents(
        data.map(item => ({ ...event, seq: ++seq, kind: "message" as const, data: item })), engineDeps());
      if (order === "starts" || order === "interleaved") send(start(0), start(1));
      if (order === "receipts") send(rejected, ok);
      if (order === "interleaved") send(rejected);
      page.resolve({ messages: [
        { role: "user", text: "edit", ts: null, seq: 4 },
        { ...base, args, toolCallId: "call:1", ts: null, seq: 5 },
      ], nextBefore: null, subagentHistory: [] });
      await loading;
      if (order === "late") send(start(0), start(1));
      if (order !== "receipts") send(rejected, ok, ok);
      const rows = useChatStore.getState().bySession["codex/" + event.sessionId].messages;
      expect(rows).toHaveLength(2);
      expect(rows[1]).toMatchObject({ seq: 5, toolCallId: "call:1", args });
      expect(deriveEditedFiles(rows, WS)).toEqual(["a.md"]);
      expect(JSON.stringify(rows[1].result)).toContain("declined");
      runRouting.delete(event.runId);
    },
  );

  it("keeps the live tool and subsequent patches when the initial snapshot arrives", async () => {
    const event = { engine: "codex", sessionId: "observed-tool", runId: "tool-history-run" };
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(event.engine, event.sessionId, WS);
    const tool = { role: "tool", text: "Read", toolCallId: "call-1" };
    handleEngineEvents([{ ...event, seq: 1, kind: "message", data: tool }], engineDeps());
    page.resolve({ messages: [{ seq: 5, role: "user", text: "past", ts: null }], nextBefore: null, subagentHistory: [] });
    await loading;
    handleEngineEvents([{ ...event, seq: 2, kind: "message", data: { ...tool, patch: true, result: "ok" } }], engineDeps());
    const rows = useChatStore.getState().bySession["codex/observed-tool"].messages;
    expect(rows).toHaveLength(2);
    expect(rows[1]).toMatchObject({ seq: 6, ...tool, result: "ok" });
    runRouting.delete(event.runId);
  });

  it("keeps a live answer control bound to its request while history is loading", async () => {
    const key = "claude/history-race";
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession("claude", "history-race", WS);
    runRouting.set("history-run", key);
    handleEngineEvents([{
      engine: "claude", sessionId: "history-race", runId: "history-run", seq: 1, kind: "question",
      data: { requestId: "live-q", input: { questions: [{ question: "Which?", options: [{ label: "A" }] }] } },
    }], engineDeps());
    const controlId = useChatStore.getState().bySession[key].messages[0].seq;
    page.resolve({ messages: [{ seq: controlId, role: "user", text: "past", ts: null }], nextBefore: null, subagentHistory: [] });
    await loading;
    expect(selectActiveMonitorStatuses(useChatStore.getState())[key]).toBe("question");
    await useChatStore.getState().respondToQuestion(key, controlId, { "Which?": "A" });
    expect(ipc.answerQuestion).toHaveBeenCalledWith("history-run", "live-q", { "Which?": "A" });
    expect(useChatStore.getState().bySession[key].messages.at(-1)?.question?.status).toBe("answered");
  });

  it.each(["success", "failure"])("ignores a late page %s after archiving", async (outcome) => {
    const item = { ...meta("archived-load"), engine: "claude" };
    const key = "claude/archived-load";
    const page = Promise.withResolvers<SessionPage>();
    useChatStore.setState({ sessions: [item] });
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const reading = useChatStore.getState().selectSession(item.engine, item.sessionId, WS);
    await useChatStore.getState().archiveSession(item);
    if (outcome === "success") page.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
    else page.reject(new Error("read failed"));
    await reading;
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(selectActiveMonitorStatuses(useChatStore.getState())[key]).toBeUndefined();
  });

  it("evicts a large closed history, then reopens it and grants the original directory", async () => {
    const tab = { sessionId: "large-grant", engine: "claude", workspacePath: WS };
    const key = "claude/large-grant";
    useChatStore.setState({ sessions: [{ ...meta(tab.sessionId), ...tab }], active: tab, openTabs: [tab], bySession: {
      [key]: { ...EMPTY_SESSION, messages: [
        { role: "tool", text: "", result: "x".repeat(8_000_000), ts: null, seq: 1 },
        { role: "grant", text: "", path: "/test/grant", grant: { status: "pending" }, ts: null, seq: 2 },
      ] },
    } });
    useChatStore.getState().closeTab(tab.engine, tab.sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages.map((m) => m.role)).toEqual(["grant"]);
    expect(selectActiveMonitorStatuses(useChatStore.getState())[key]).toBe("permission");
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [{ role: "user", seq: 8, text: "restored", ts: null }], nextBefore: null, subagentHistory: [],
    });
    await useChatStore.getState().selectSession(tab.engine, tab.sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages.map((m) => m.role)).toEqual(["user", "grant"]);
    await useChatStore.getState().respondToGrant(key, 2, true);
    expect(ipc.grantRoot).toHaveBeenCalledWith("/test/grant");
    expect(selectActiveMonitorStatuses(useChatStore.getState())[key]).toBeUndefined();
  });

  it("restores only still-pending plans at startup, before opening any tab", async () => {
    const item = { ...meta("unopened"), engine: "codex" };
    const key = "codex/unopened";
    const pending: PlanReview = {
      planId: "open", revision: 1, engine: item.engine, sessionId: item.sessionId,
      workspacePath: WS, runId: "startup-run", title: "Plan", content: "Plan", contentHash: "hash",
      complete: true, reviewKind: "next_turn", nativePlanId: null, execPermission: "auto",
      status: "awaiting_review", execution: "not_started", decisionIntentAt: null, appliedAt: null,
      createdAt: 1, updatedAt: 1, supersededBy: null,
    };
    const snapshot = Promise.withResolvers<PlanReview[]>();
    vi.mocked(ipc.listPendingPlanReviews).mockReturnValueOnce(snapshot.promise);
    vi.mocked(ipc.listSessions).mockResolvedValueOnce([item]);
    vi.mocked(ipc.listEngines).mockResolvedValueOnce([]);
    vi.mocked(ipc.listPlanReviews).mockClear();
    const init = useChatStore.getState().init();
    const listener = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    listener([{ engine: "codex", sessionId: item.sessionId, runId: "startup-run", seq: 1,
      kind: "plan_review_settled", data: { planId: "already-settled", revision: 1, status: "approved" } }]);
    snapshot.resolve([pending, { ...pending, planId: "already-settled" }, { ...pending, planId: "absent", sessionId: "gone" }]);
    await init;
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(useChatStore.getState().pendingPlanReviewsByKey).toEqual({ [key]: [pending] });
    expect(ipc.listPlanReviews).not.toHaveBeenCalled();
  });

  it("reconciles a reattributed Windows Antigravity tab before reopening and sending", async () => {
    const root = "D:\\";
    const project = "D:\\Projects\\demo";
    const tab = { engine: "agy", sessionId: "agy-resume", workspacePath: root };
    const pending = { engine: "agy", sessionId: null, workspacePath: root };
    useChatStore.setState({
      active: tab,
      activeEngine: "agy",
      openTabs: [tab, pending],
      drafts: { "agy/agy-resume": "draft" },
    });
    vi.mocked(ipc.listSessions).mockResolvedValue([
      { ...meta(tab.sessionId), ...tab, workspacePath: project, filePath: "session.db" },
    ]);

    await useChatStore.getState().refreshSessions();
    expect(useChatStore.getState().active?.workspacePath).toBe(project);
    expect(useChatStore.getState().drafts["agy/agy-resume"]).toBe("draft");
    // Opening an old search result must also use the indexed project.
    await useChatStore.getState().selectSession("agy", tab.sessionId, root);
    await useChatStore.getState().selectSession("agy", tab.sessionId, project);
    expect(useChatStore.getState().openTabs).toEqual([{ ...tab, workspacePath: project }, pending]);
    await useChatStore.getState().send("continue", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ engine: "agy", sessionId: tab.sessionId, workspacePath: project }),
    );
  });

  it("restores a single Windows Antigravity tab after its old workspace is removed", async () => {
    const root = "D:\\";
    const project = "D:\\Projects\\demo";
    const oldTab = { engine: "agy", sessionId: "agy-restored", workspacePath: root };
    const newTab = { ...oldTab, workspacePath: project };
    persistTabs([oldTab, newTab], oldTab);
    vi.mocked(ipc.listSessions).mockResolvedValue([
      { ...meta(newTab.sessionId), ...newTab, filePath: "session.db" },
    ]);
    vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([
      { id: "project", name: "demo", path: project, lastOpenedAt: null, sortOrder: null, groupId: null },
    ]);

    await useChatStore.getState().init();

    expect(useChatStore.getState().active).toEqual(newTab);
    expect(useChatStore.getState().openTabs).toEqual([newTab]);
    expect(JSON.parse(localStorage.getItem(OPEN_TABS_KEY) ?? "[]")).toEqual([newTab]);
  });

  it("keeps the existing POSIX and other-engine tab workspaces", async () => {
    const tabs = [
      { engine: "agy", sessionId: "posix", workspacePath: "/repo" },
      { engine: "omp", sessionId: "other", workspacePath: "D:\\" },
    ];
    useChatStore.setState({ active: tabs[0], openTabs: tabs });
    vi.mocked(ipc.listSessions).mockResolvedValue(tabs.map((tab) => ({
      ...meta(tab.sessionId), ...tab, filePath: "session.db", workspacePath: "D:\\project",
    })));

    await useChatStore.getState().refreshSessions();

    expect(useChatStore.getState().active).toBe(tabs[0]);
    expect(useChatStore.getState().openTabs).toEqual(tabs);
  });

  it("keeps the new chat's row when a refresh lands before the scanner ingests its file", async () => {
    // The reported bug: the engine announces the session id and the sidebar
    // row is upserted optimistically, but adopting the id also files the
    // model (remember_session_model → sessions_changed) and the refresh it
    // triggers replaced the list with a scan that has not seen the new file
    // yet — the row vanished until a manual sync.
    useChatStore.setState({
      sessions: [meta("s-new")],
      bySession: { "omp/s-new": { ...EMPTY_SESSION, streaming: true } },
    });

    await useChatStore.getState().refreshSessions();

    expect(
      useChatStore.getState().sessions.map((s) => s.sessionId),
    ).toContain("s-new");
  });

  it("still drops rows with no local state (external delete cleanup)", async () => {
    useChatStore.setState({ sessions: [meta("s-gone")] });

    await useChatStore.getState().refreshSessions();

    expect(useChatStore.getState().sessions).toEqual([]);
  });

  it("lets the scanned row win once the scanner ingests the file", async () => {
    useChatStore.setState({
      sessions: [meta("s-new")],
      bySession: { "omp/s-new": { ...EMPTY_SESSION, streaming: true } },
    });
    vi.mocked(ipc.listSessions).mockResolvedValue([
      { ...meta("s-new", "VPN 一直超时"), filePath: "s.jsonl" },
    ]);

    await useChatStore.getState().refreshSessions();

    const sessions = useChatStore.getState().sessions;
    expect(sessions).toHaveLength(1);
    expect(sessions[0]).toMatchObject({
      sessionId: "s-new",
      title: "VPN 一直超时",
      filePath: "s.jsonl",
    });
  });

  it("does not preserve an archived live row and closes its open tab", async () => {
    const archived = meta("s-archived");
    const tab = { engine: "omp", sessionId: "s-archived", workspacePath: WS };
    useChatStore.setState({
      sessions: [archived],
      openTabs: [tab],
      active: tab,
      bySession: { "omp/s-archived": { ...EMPTY_SESSION } },
    });
    vi.mocked(ipc.listArchivedSessions).mockResolvedValue([archived]);

    await useChatStore.getState().refreshSessions();

    expect(useChatStore.getState().sessions).toEqual([]);
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(useChatStore.getState().active).toBeNull();
    expect(useChatStore.getState().bySession["omp/s-archived"]).toBeUndefined();
  });
});

describe("setPluginSessionEffort (ctx.sessions.setEffort backend)", () => {
  beforeEach(resetStore);

  it("patches an existing session, persists it, and clears the tab stamp", () => {
    const tab = {
      engine: "codex",
      sessionId: "s-effort",
      workspacePath: WS,
      effort: "low" as const,
    };
    const key = "codex/s-effort";
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION } },
    });
    vi.mocked(ipc.rememberSessionEffort).mockClear();

    setPluginSessionEffort("codex", "s-effort", WS, "high");

    expect(useChatStore.getState().bySession[key].activeEffort).toBe("high");
    expect(ipc.rememberSessionEffort).toHaveBeenCalledWith("codex", "s-effort", "high");
    // Stamps cleared so refreshSessions cannot resurrect the old level.
    expect(useChatStore.getState().openTabs[0].effort).toBeUndefined();
    expect(useChatStore.getState().active?.effort).toBeUndefined();
    const persisted = JSON.parse(localStorage.getItem(OPEN_TABS_KEY) ?? "[]");
    expect(persisted[0].effort).toBeUndefined();
  });

  it("rejects unknown sessions instead of minting a ghost entry", () => {
    vi.mocked(ipc.rememberSessionEffort).mockClear();
    expect(() => setPluginSessionEffort("codex", "nope", WS, "high")).toThrow(
      "unknown session",
    );
    expect(useChatStore.getState().bySession["codex/nope"]).toBeUndefined();
    expect(ipc.rememberSessionEffort).not.toHaveBeenCalled();
  });

  it("rejects an empty effort and missing ids", () => {
    const key = "codex/s-effort";
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION } } });
    expect(() => setPluginSessionEffort("codex", "s-effort", WS, "  ")).toThrow(
      "non-empty",
    );
    expect(() => setPluginSessionEffort("", "s-effort", WS, "high")).toThrow(
      "required",
    );
  });
});

describe("reloadSession renders the edited native history", () => {
  const target: SessionMeta = {
    engine: "omp", sessionId: "edited", workspacePath: WS,
    filePath: "/home/me/.omp/agent/sessions/ws/timestamp_edited.jsonl",
    fileSize: 10, fileMtimeMs: 1, title: "Edited session", preview: "",
    createdAt: 1, updatedAt: 1, messageCount: 2, pinned: false, customTitle: null,
  };
  const key = "omp/edited";
  const row = (seq: number, text: string) => ({ seq, role: "assistant", text, ts: null });

  beforeEach(() => {
    resetStore();
    vi.mocked(ipc.loadSessionPage).mockReset();
    vi.mocked(ipc.listPlanReviews).mockResolvedValue([]);
    useChatStore.setState({ sessions: [target], actionError: null });
  });

  it("replaces edited and deleted rows across all already-visible pages without disturbing another session", async () => {
    const otherTab = { engine: "codex", sessionId: "other", workspacePath: WS };
    const other = { ...EMPTY_SESSION, messages: [row(1, "Other conversation")] };
    const oldMessages = Array.from({ length: 650 }, (_, index) => row(index + 1, "Stale reply"));
    const queue = [{ id: "q", text: "Keep queued input", images: [], queuedAt: 1 }];
    useChatStore.setState({
      active: otherTab, openTabs: [otherTab], drafts: { [key]: "Keep my draft" },
      bySession: {
        [key]: { ...EMPTY_SESSION, messages: oldMessages, nextBefore: 1, activeModel: "provider/model", activeEffort: "high", activeProvider: "channel", queue },
        "codex/other": other,
      },
    });
    const native = Array.from({ length: 720 }, (_, index) => row(index + 1, `Edited reply ${index + 1}`));
    vi.mocked(ipc.loadSessionPage).mockImplementation(async (_engine, _id, limit = 100, before) => {
      const end = before == null ? native.length : native.findIndex((message) => message.seq >= before);
      const start = Math.max(0, end - limit);
      return { messages: native.slice(start, end), nextBefore: start > 0 ? native[start].seq : null, subagentHistory: [] };
    });

    await useChatStore.getState().reloadSession(target);

    const state = useChatStore.getState();
    expect(state.bySession[key].messages.map((message) => message.text)).toEqual(native.slice(70).map((message) => message.text));
    expect(state.bySession[key].nextBefore).toBe(71);
    expect(state.bySession[key]).toMatchObject({ loading: false, activeModel: "provider/model", activeEffort: "high", activeProvider: "channel" });
    expect(state.bySession[key].queue).toBe(queue);
    expect(state.bySession["codex/other"]).toBe(other);
    expect(state.active).toBe(otherTab);
    expect(state.openTabs).toEqual([otherTab]);
    expect(state.drafts[key]).toBe("Keep my draft");
  });

  it("keeps the previous render intact while loading and after a read failure", async () => {
    const messages = [row(1, "Existing answer")];
    const usage = { input_tokens: 42 };
    const pending = Promise.withResolvers<any>();
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages, usage } } });
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const refresh = useChatStore.getState().reloadSession(target);
    expect(useChatStore.getState().bySession[key].messages).toBe(messages);
    expect(useChatStore.getState().bySession[key].loading).toBe(true);
    pending.reject(new Error("Transcript was removed"));
    await refresh;
    expect(useChatStore.getState().bySession[key].messages).toBe(messages);
    expect(useChatStore.getState().bySession[key].usage).toBe(usage);
    expect(useChatStore.getState().bySession[key].loading).toBe(false);
    expect(useChatStore.getState().actionError).toContain("Transcript was removed");
  });

  it("does not replace a live turn that starts while the file is being read", async () => {
    const pending = Promise.withResolvers<any>();
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Before refresh")] } } });
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const refresh = useChatStore.getState().reloadSession(target);
    const current = useChatStore.getState().bySession[key];
    const live = [row(1, "Before refresh"), { ...row(2, "New live answer"), live: true }];
    useChatStore.setState({ bySession: { [key]: { ...current, messages: live, streaming: true } }, streamingByKey: { [key]: true } });
    pending.resolve({ messages: [row(1, "Old disk snapshot")], nextBefore: null, subagentHistory: [] });
    await refresh;
    expect(useChatStore.getState().bySession[key].messages).toBe(live);
    expect(useChatStore.getState().bySession[key].streaming).toBe(true);
    expect(useChatStore.getState().bySession[key].loading).toBe(false);
  });

  it("does not resurrect a session removed while refresh is in flight", async () => {
    const pending = Promise.withResolvers<any>();
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Before deletion")] } } });
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(pending.promise);
    const refresh = useChatStore.getState().reloadSession(target);
    useChatStore.setState({ bySession: {}, sessions: [] });
    pending.resolve({ messages: [row(1, "Deleted transcript")], nextBefore: null, subagentHistory: [] });
    await refresh;
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(useChatStore.getState().sessions).toEqual([]);
  });

  it("an empty edited transcript clears the old messages and token usage", async () => {
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Removed answer")], usage: { input_tokens: 42 }, turnUsage: { output_tokens: 8 } } } });
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages: [], nextBefore: null, subagentHistory: [] });
    await useChatStore.getState().reloadSession(target);
    expect(useChatStore.getState().bySession[key]).toMatchObject({ messages: [], usage: null, turnUsage: null, nextBefore: null, loading: false });
  });
});

describe("reloadSession on a session that still shows as running", () => {
  const target: SessionMeta = {
    engine: "claude", sessionId: "stuck", workspacePath: WS,
    filePath: "/home/me/.claude/projects/ws/stuck.jsonl",
    fileSize: 10, fileMtimeMs: 1, title: "Stuck session", preview: "",
    createdAt: 1, updatedAt: 1, messageCount: 2, pinned: false, customTitle: null,
  };
  const key = "claude/stuck";
  const tab = { engine: "claude", sessionId: "stuck", workspacePath: WS };
  const row = (seq: number, text: string, live = false) => ({ seq, role: "assistant", text, ts: null, ...(live ? { live } : {}) });

  beforeEach(() => {
    resetStore();
    runRouting.clear();
    vi.mocked(ipc.liveRuns).mockReset();
    vi.mocked(ipc.loadSessionPage).mockReset();
    vi.mocked(ipc.listPlanReviews).mockResolvedValue([]);
    useChatStore.setState({
      sessions: [target],
      actionError: null,
      bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Half an answer", true)], streaming: true } },
      streamingByKey: { [key]: true },
    });
  });

  afterEach(() => {
    runRouting.clear();
    useChatStore.setState({ actionError: null, bySession: {}, streamingByKey: {} });
  });

  it("settles a run the host no longer runs and shows the turns written after it", async () => {
    routeRun("run-dead", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [row(1, "Full answer"), row(2, "Follow-up after a background task")],
      nextBefore: null,
      subagentHistory: [],
    });

    await useChatStore.getState().reloadSession(target);

    const state = useChatStore.getState();
    expect(ipc.liveRuns).toHaveBeenCalledWith(["run-dead"]);
    expect(runRouting.has("run-dead")).toBe(false);
    expect(state.streamingByKey[key]).toBeFalsy();
    expect(state.bySession[key]).toMatchObject({ streaming: false, loading: false });
    expect(state.bySession[key].messages.map((message) => message.text)).toEqual([
      "Full answer",
      "Follow-up after a background task",
    ]);
    expect(state.actionError).toBeNull();
  });

  it("refuses while the host still runs the session's turn", async () => {
    routeRun("run-live", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce(["run-live"]);
    const before = useChatStore.getState().bySession[key];

    await useChatStore.getState().reloadSession(target);

    const state = useChatStore.getState();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-live")).toBe(key);
    expect(state.streamingByKey[key]).toBe(true);
    expect(state.bySession[key]).toBe(before);
    expect(state.actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
  });

  it("keeps the session running when the host cannot answer", async () => {
    routeRun("run-unknown", key);
    vi.mocked(ipc.liveRuns).mockRejectedValueOnce(new Error("host unreachable"));

    await useChatStore.getState().reloadSession(target);

    const state = useChatStore.getState();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-unknown")).toBe(key);
    expect(state.streamingByKey[key]).toBe(true);
    expect(state.actionError).toContain("host unreachable");
  });

  it("leaves a turn that starts during the host check running", async () => {
    routeRun("run-dead", key);
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);

    const refresh = useChatStore.getState().reloadSession(target);
    routeRun("run-new", key);
    answer.resolve([]);
    await refresh;

    const state = useChatStore.getState();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-new")).toBe(key);
    expect(state.streamingByKey[key]).toBe(true);
    expect(state.bySession[key].streaming).toBe(true);
    expect(state.actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
  });

  it("does not ask the host while a send still waits for its run id", async () => {
    await useChatStore.getState().reloadSession(target);

    expect(ipc.liveRuns).not.toHaveBeenCalled();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
  });

  const event = { engine: "claude", sessionId: "stuck" } as const;
  const texts = () => useChatStore.getState().bySession[key].messages.map((message) => message.text);
  const emptyPage = { messages: [], nextBefore: null, subagentHistory: [] };

  describe("sends that wait for their acknowledgment", () => {
    beforeEach(() => {
      vi.mocked(ipc.loadSessionPage).mockResolvedValue(emptyPage);
      useChatStore.setState({ activeEngine: "claude", openTabs: [tab], active: tab });
    });

    it("keeps a send whose provisional run id the host does not know yet", async () => {
      useChatStore.setState({
        bySession: { [key]: { ...EMPTY_SESSION, messages: [row(1, "Earlier answer")] } },
        streamingByKey: {},
      });
      const finished: string[] = [];
      const dispose = registerTurnHooks("test.refresh-unacked", {
        afterTurn: (turn) => { finished.push(turn.status); },
      });
      const launch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
      vi.mocked(ipc.liveRuns).mockResolvedValue([]);
      try {
        const sending = useChatStore.getState().send("Next question", []);
        await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
        const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
        expect(runRouting.get(runId)).toBe(key);

        await useChatStore.getState().reloadSession(target);

        let state = useChatStore.getState();
        expect(ipc.liveRuns).not.toHaveBeenCalled();
        expect(state.actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
        expect(runRouting.get(runId)).toBe(key);
        expect(state.streamingByKey[key]).toBe(true);
        expect(texts()).toContain("Next question");

        launch.resolve({ runId, sessionId: "stuck" });
        await sending;
        handleEngineEvents([
          { ...event, runId, seq: 1, kind: "delta", data: "Fresh reply" },
          { ...event, runId, seq: 2, kind: "done", data: { usage: null } },
        ], engineDeps());
        await Promise.resolve();

        state = useChatStore.getState();
        expect(texts()).toEqual(["Earlier answer", "Next question", "Fresh reply"]);
        expect(state.streamingByKey[key]).toBeFalsy();
        expect(finished).toEqual(["completed"]);
      } finally {
        launch.resolve({ runId: "unused", sessionId: null });
        dispose();
        vi.mocked(ipc.liveRuns).mockReset();
      }
    });

    it.each(["before", "during"] as const)(
      "keeps a replacement still in beforeTurn when it starts %s the host check", async (when) => {
        routeRun("run-dead", key);
        const preparation = Promise.withResolvers<void>();
        let preparing = 0;
        const dispose = registerTurnHooks("test.refresh-before-turn", {
          beforeTurn: () => {
            preparing++;
            return preparation.promise;
          },
        });
        const answer = Promise.withResolvers<string[]>();
        vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);
        let sending: Promise<boolean> | undefined;
        try {
          if (when === "before") {
            sending = useChatStore.getState().send("Replacement", []);
            await vi.waitFor(() => expect(preparing).toBe(1));
          }
          const refresh = useChatStore.getState().reloadSession(target);
          if (when === "during") {
            sending = useChatStore.getState().send("Replacement", []);
            await vi.waitFor(() => expect(preparing).toBe(1));
          }
          answer.resolve([]);
          await refresh;

          const state = useChatStore.getState();
          if (when === "before") expect(ipc.liveRuns).not.toHaveBeenCalled();
          expect(state.actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
          expect(runRouting.get("run-dead")).toBe(key);
          expect(state.streamingByKey[key]).toBe(true);
          expect(state.bySession[key].streaming).toBe(true);
          expect(texts()).toContain("Replacement");
        } finally {
          preparation.resolve();
          await sending;
          dispose();
        }
      });
  });

  it("discards a host answer when the same run resumes and streams during the check", async () => {
    routeRun("run-dead", key);
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);

    const refresh = useChatStore.getState().reloadSession(target);
    handleEngineEvents([
      { ...event, runId: "run-dead", seq: 1, kind: "turn_resumed", data: null },
      { ...event, runId: "run-dead", seq: 2, kind: "delta", data: " and fresh text" },
    ], engineDeps());
    answer.resolve([]);
    await refresh;

    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-dead")).toBe(key);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(useChatStore.getState().actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
    handleEngineEvents([{ ...event, runId: "run-dead", seq: 3, kind: "done", data: { usage: null } }], engineDeps());
    expect(texts().join("")).toContain("and fresh text");
    expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
  });

  it("discards a host answer when a replacement starts and finishes during the check", async () => {
    routeRun("run-dead", key);
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);

    const refresh = useChatStore.getState().reloadSession(target);
    handleEngineEvents([
      { ...event, runId: "run-quick", seq: 1, kind: "delta", data: "Quick reply" },
      { ...event, runId: "run-quick", seq: 2, kind: "done", data: { usage: null } },
    ], engineDeps());
    expect(runRouting.has("run-quick")).toBe(false);
    answer.resolve([]);
    await refresh;

    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(runRouting.get("run-dead")).toBe(key);
    expect(texts().join("")).toContain("Quick reply");
    expect(useChatStore.getState().actionError).toBe(i18n.t("chat.sessionRefreshRunning"));
  });

  it("retires only the questions and tool approvals of the confirmed dead run", async () => {
    const card = (seq: number, runId: string, permission = false) => ({
      seq, role: "question", text: permission ? "Bash" : "Pick one", ts: null,
      question: {
        runId, requestId: `req-${seq}`, questions: [],
        ...(permission ? { permission: { toolName: "Bash", input: { command: "ls" } } } : {}),
        status: "pending" as const,
      },
    });
    useChatStore.setState({
      bySession: {
        [key]: {
          ...EMPTY_SESSION,
          streaming: true,
          messages: [row(1, "Half an answer", true), card(2, "run-dead"), card(3, "run-dead", true), card(4, "run-elsewhere")],
        },
      },
    });
    routeRun("run-dead", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages: [row(1, "Full answer")], nextBefore: null, subagentHistory: [] });

    await useChatStore.getState().reloadSession(target);

    const messages = useChatStore.getState().bySession[key].messages;
    expect(messages.filter((message) => message.question?.status === "pending").map((message) => message.question?.runId))
      .toEqual(["run-elsewhere"]);
    expect(messages.map((message) => message.text)).toEqual(["Full answer", "Pick one"]);
    expect(useChatStore.getState().actionError).toBeNull();
  });

  it("refreshes the requested window even when an older page is loading", async () => {
    const older = Promise.withResolvers<SessionPage>();
    const { loadEarlier, reloadSession } = useChatStore.getState();
    useChatStore.setState((s) => ({
      active: tab, openTabs: [tab],
      bySession: { [key]: { ...s.bySession[key], nextBefore: 10 } },
    }));
    routeRun("stuck", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(older.promise)
      .mockResolvedValueOnce({ ...emptyPage, messages: [row(1, "Fresh")] });

    const paging = loadEarlier();
    await reloadSession(target);
    expect(ipc.loadSessionPage).toHaveBeenLastCalledWith("claude", "stuck", 101, null, true);
    older.resolve({ ...emptyPage, messages: [row(1, "Stale")] });
    await paging;
    expect(texts()).toEqual(["Fresh"]);
    expect(useChatStore.getState().bySession[key].loading).toBe(false);
  });

  it("never overwrites a whole follow-up between host confirmation and reading history", async () => {
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(emptyPage);
    routeRun("parked", key);
    const reload = useChatStore.getState().reloadSession(target);
    answer.resolve([]);
    queueMicrotask(() => handleEngineEvents([
      { ...event, runId: "parked", seq: 1, kind: "turn_resumed", data: null },
      { ...event, runId: "parked", seq: 2, kind: "delta", data: "续答🙂" },
      { ...event, runId: "parked", seq: 3, kind: "done", data: {} },
    ], engineDeps()));
    await reload;
    expect(texts().join("")).toContain("续答🙂");
  });

  it("keeps both recovered run identities through eviction and a new send to a parked Claude run", async () => {
    routeRun("first", key);
    routeRun("second", key);
    vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
    vi.mocked(ipc.loadSessionPage).mockResolvedValue({ ...emptyPage, messages: [row(1, "Saved")] });
    useChatStore.setState({ active: tab, openTabs: [tab] });
    const { reloadSession, closeTab, selectSession, send } = useChatStore.getState();
    await reloadSession(target);
    closeTab("claude", "stuck", WS);
    for (let i = 0; i < 4; i++) {
      await selectSession("claude", "other-" + i, WS);
      closeTab("claude", "other-" + i, WS);
    }
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    for (const runId of ["first", "second"]) {
      handleEngineEvents([{ ...event, runId, seq: 1, kind: "delta", data: "late" }], engineDeps());
      expect(runRouting.has(runId)).toBe(false);
      expect(settledRuns.get(runId)?.evictedKey).toBe(key);
    }
    await selectSession("claude", "stuck", WS);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "second", sessionId: "stuck" });
    await send("New question", []);
    handleEngineEvents([
      { ...event, runId: "second", seq: 2, kind: "turn_resumed", data: null },
      { ...event, runId: "second", seq: 3, kind: "delta", data: "Fresh answer" },
      { ...event, runId: "second", seq: 4, kind: "done", data: {} },
    ], engineDeps());
    expect(texts()).toEqual(["Saved", "New question", "Fresh answer"]);
    expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
  });

  it.each(["before", "after"])("keeps a replacement when old done beats Stop, refreshing %s launch ACK", async (when) => {
    routeRun("old", key);
    const stop = Promise.withResolvers<boolean>();
    const ack = Promise.withResolvers<{ runId: string; sessionId: string }>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
    useChatStore.setState({ active: tab, openTabs: [tab] });
    const { interrupt, send, reloadSession } = useChatStore.getState();
    const stopping = interrupt();
    const sending = send("Replacement", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    const result = { runId, sessionId: "stuck" };
    try {
      handleEngineEvents([{ ...event, runId: "old", seq: 1, kind: "done", data: {} }], engineDeps());
      expect(useChatStore.getState().streamingByKey[key]).toBe(true);
      stop.resolve(true);
      await stopping;
      if (when === "after") {
        ack.resolve(result);
        await sending;
      }
      // Even a stale idle indicator must not authorize a disk replacement.
      useChatStore.setState((s) => ({
        streamingByKey: {}, bySession: { [key]: { ...s.bySession[key], streaming: false } },
      }));
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([runId]);
      vi.mocked(ipc.loadSessionPage).mockClear();
      await reloadSession(target);
      expect(ipc.liveRuns).toHaveBeenCalledTimes(when === "after" ? 1 : 0);
      expect(ipc.loadSessionPage).not.toHaveBeenCalled();
      expect(texts()).toContain("Replacement");
    } finally {
      stop.resolve(true);
      ack.resolve(result);
      await Promise.all([sending, stopping]);
      handleEngineEvents([{ ...event, runId, seq: 1, kind: "done", data: {} }], engineDeps());
    }
  });

  it("ignores the host reply after another client archives the session", async () => {
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);
    routeRun("archived", key);
    const onAccepted = vi.fn();
    const reload = useChatStore.getState().reloadSession(target, { onAccepted });
    vi.mocked(ipc.listArchivedSessions).mockResolvedValueOnce([target]);
    await useChatStore.getState().refreshSessions();
    answer.resolve([]);
    await reload;
    expect(onAccepted).not.toHaveBeenCalled();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
  });

  describe("the selection callback", () => {
    it.each([
      ["the host still runs the turn", () => vi.mocked(ipc.liveRuns).mockResolvedValueOnce(["run-x"])],
      ["the host check fails", () => vi.mocked(ipc.liveRuns).mockRejectedValueOnce(new Error("host unreachable"))],
    ])("is not called when %s", async (_case, answer) => {
      routeRun("run-x", key);
      answer();
      const onAccepted = vi.fn();

      await useChatStore.getState().reloadSession(target, { onAccepted });

      expect(onAccepted).not.toHaveBeenCalled();
      expect(useChatStore.getState().actionError).toBeTruthy();
    });

    it("is called once the refresh is accepted", async () => {
      routeRun("run-dead", key);
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
      vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(emptyPage);
      const onAccepted = vi.fn(() => {
        expect(useChatStore.getState().bySession[key].loading).toBe(true);
      });

      await useChatStore.getState().reloadSession(target, { onAccepted });

      expect(onAccepted).toHaveBeenCalledTimes(1);
    });
  });

  it("drops the check when the session is deleted while the host is asked", async () => {
    routeRun("run-dead", key);
    const answer = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(answer.promise);
    const onAccepted = vi.fn();

    const refresh = useChatStore.getState().reloadSession(target, { onAccepted });
    await useChatStore.getState().deleteSession("claude", "stuck");
    answer.resolve([]);
    await refresh;

    const state = useChatStore.getState();
    expect(state.bySession[key]).toBeUndefined();
    expect(state.streamingByKey[key]).toBeUndefined();
    expect(ipc.loadSessionPage).not.toHaveBeenCalled();
    expect(onAccepted).not.toHaveBeenCalled();
    expect(state.actionError).toBeNull();
  });

  describe("the global Esc-to-stop", () => {
    beforeEach(() => vi.mocked(ipc.computerUseSetActive!).mockClear());

    it("targets the remaining computer-use run after sidebar recovery, even if a third chat finishes", async () => {
      await useChatStore.getState().init();
      const escape = vi.mocked(listenComputerUseEscape).mock.calls.at(-1)![0];
      const other = { ...target, sessionId: "other" };
      useChatStore.setState((s) => ({
        sessions: [target, other], active: { ...tab, sessionId: "other" }, openTabs: [tab, { ...tab, sessionId: "other" }],
        bySession: {
          [key]: { ...EMPTY_SESSION, streaming: true },
          "claude/other": { ...EMPTY_SESSION, streaming: true, activeComputerUse: true, computerUseRunId: "driving" },
        },
        streamingByKey: { ...s.streamingByKey, [key]: true, "claude/other": true },
      }));
      routeRun("stale", key);
      routeRun("driving", "claude/other");
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
      vi.mocked(ipc.loadSessionPage).mockResolvedValue(emptyPage);
      await useChatStore.getState().reloadSession(target, {
        onAccepted: () => void useChatStore.getState().selectSession("claude", "stuck", WS),
      });
      expect(useChatStore.getState().active?.sessionId).toBe("stuck");
      handleEngineEvents([{ ...event, sessionId: "third", runId: "third", seq: 1, kind: "done", data: {} }], engineDeps());
      expect(ipc.computerUseSetActive).not.toHaveBeenCalledWith(false);
      escape();
      await vi.waitFor(() => expect(ipc.computerUseSetActive).toHaveBeenCalledWith(false));
      expect(ipc.interruptSession).toHaveBeenCalledExactlyOnceWith("driving");
      expect(useChatStore.getState().streamingByKey["claude/other"]).toBeFalsy();
    });

    it("is released when refresh settles the last computer-use turn", async () => {
      useChatStore.setState((s) => ({
        bySession: { [key]: { ...s.bySession[key], activeComputerUse: true } },
      }));
      routeRun("run-dead", key);
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
      vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(emptyPage);

      await useChatStore.getState().reloadSession(target);

      expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
      expect(ipc.computerUseSetActive).toHaveBeenCalledWith(false);
    });

    it("stays armed while another computer-use turn still runs", async () => {
      const other = "claude/other";
      useChatStore.setState((s) => ({
        bySession: {
          [key]: { ...s.bySession[key], activeComputerUse: true },
          [other]: { ...EMPTY_SESSION, streaming: true, activeComputerUse: true },
        },
        streamingByKey: { [key]: true, [other]: true },
      }));
      routeRun("run-dead", key);
      routeRun("run-other", other);
      vi.mocked(ipc.liveRuns).mockResolvedValueOnce([]);
      vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(emptyPage);

      await useChatStore.getState().reloadSession(target);

      expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
      expect(ipc.computerUseSetActive).not.toHaveBeenCalled();
    });
  });
});

describe("session://activated emissions", () => {
  beforeEach(resetStore);

  function watch() {
    const seen: unknown[] = [];
    const dispose = pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) => seen.push(data));
    return { seen, dispose };
  }

  /** What a plugin that finishes loading right now would replay. */
  function retained() {
    const replay: unknown[] = [];
    pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) => replay.push(data))();
    return replay;
  }

  it("startNewChat announces the switch, but not a re-focus of the same pending tab", () => {
    const { seen, dispose } = watch();
    try {
      const existing = { engine: "claude", sessionId: "s-1", workspacePath: WS };
      useChatStore.setState({
        activeEngine: "claude",
        active: existing,
        openTabs: [existing],
      });

      useChatStore.getState().startNewChat(WS);
      expect(seen.at(-1)).toEqual({
        engine: "claude",
        sessionId: null,
        provider: null,
        model: null,
      });

      // Re-focusing the existing pending tab is not a switch: no event.
      const count = seen.length;
      useChatStore.getState().startNewChat(WS);
      expect(seen.length).toBe(count);
    } finally {
      dispose();
    }
  });

  it("keeps the retained activation current when the send response brings the native id", async () => {
    const { seen, dispose } = watch();
    try {
      useChatStore.setState({ activeEngine: "omp", sessions: [] });
      useChatStore.getState().startNewChat(WS);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({
        runId: "run-adopt",
        sessionId: "s-9",
      });

      await useChatStore.getState().send("hi", []);
      expect(useChatStore.getState().active?.sessionId).toBe("s-9");
      // The adoption re-emits the activation with the native id...
      expect(seen.at(-1)).toEqual({
        engine: "omp",
        sessionId: "s-9",
        provider: null,
        model: "kimi-k3",
      });

      // ...so a later model change can repair the retained snapshot.
      await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
      expect(retained()).toEqual([
        {
          engine: "omp",
          sessionId: "s-9",
          provider: null,
          model: "fufei/kimi-k3",
        },
      ]);
    } finally {
      dispose();
    }
  });

  it("keeps the retained activation current when a session event names the native id", async () => {
    const { seen, dispose } = watch();
    try {
      useChatStore.setState({ activeEngine: "omp", sessions: [] });
      useChatStore.getState().startNewChat(WS);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({
        runId: "run-named",
        sessionId: null,
      });
      await useChatStore.getState().send("hi", []);

      handleEngineEvents(
        [
          {
            runId: "run-named",
            sessionId: null,
            engine: "omp",
            seq: 1,
            kind: "session",
            data: "s-9",
          },
        ],
        engineDeps(),
      );

      expect(useChatStore.getState().active?.sessionId).toBe("s-9");
      expect(seen.at(-1)).toEqual({
        engine: "omp",
        sessionId: "s-9",
        provider: null,
        model: "kimi-k3",
      });

      await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
      expect(retained()).toEqual([
        {
          engine: "omp",
          sessionId: "s-9",
          provider: null,
          model: "fufei/kimi-k3",
        },
      ]);
    } finally {
      dispose();
    }
  });

  it("publishes the hydrated default model on the startup activation", async () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: WS };
    localStorage.setItem(OPEN_TABS_KEY, JSON.stringify([tab]));
    localStorage.setItem("ccgui-next.activeSession:v1", JSON.stringify(tab));
    vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([
      {
        id: "w-1",
        path: WS,
        name: "ws",
        lastOpenedAt: null,
        sortOrder: null,
        groupId: null,
      },
    ]);
    vi.mocked(ipc.getAppSettings).mockResolvedValueOnce({
      defaultModels: { claude: "claude-default-x" },
    } as never);

    await useChatStore.getState().init();

    // The activation was emitted AFTER settings hydration, so a plugin
    // loading late replays the default model instead of null.
    expect(retained()).toEqual([
      {
        engine: "claude",
        sessionId: null,
        provider: null,
        model: "claude-default-x",
      },
    ]);
  });
});

describe("session://selection-changed emissions", () => {
  beforeEach(resetStore);

  function watch(topic: string) {
    const seen: unknown[] = [];
    const dispose = pluginBus.on(topic, (data) => seen.push(data));
    return { seen, dispose };
  }

  function retained() {
    const replay: unknown[] = [];
    pluginBus.on(SESSION_ACTIVATED_TOPIC, (data) => replay.push(data))();
    return replay;
  }

  it("announces the adoption once when the session event beats the send response", async () => {
    useChatStore.setState({ activeEngine: "omp", sessions: [] });
    useChatStore.getState().startNewChat(WS);
    const activated = watch(SESSION_ACTIVATED_TOPIC);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        handleEngineEvents(
          [
            {
              runId: "run-race",
              sessionId: null,
              engine: "omp",
              seq: 1,
              kind: "session",
              data: "s-7",
            },
          ],
          engineDeps(),
        );
        return { runId: "run-race", sessionId: "s-7" };
      });

      await useChatStore.getState().send("hi", []);

      expect(useChatStore.getState().active?.sessionId).toBe("s-7");
      expect(
        activated.seen.filter(
          (p) => (p as { sessionId: unknown }).sessionId === "s-7",
        ),
      ).toEqual([
        { engine: "omp", sessionId: "s-7", provider: null, model: "kimi-k3" },
      ]);
      // Adopting the native id is an activation, not a selection change.
      expect(changed.seen).toEqual([]);
    } finally {
      activated.dispose();
      changed.dispose();
    }
  });

  it("does not read the adoption's half-applied tab strip as a model change", async () => {
    useChatStore.setState({ activeEngine: "omp", sessions: [] });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().setModel("omp", "fufei/kimi-k3");
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({
      runId: "run-reported",
      sessionId: null,
    });
    await useChatStore.getState().send("hi", []);
    const activated = watch(SESSION_ACTIVATED_TOPIC);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      // The engine names the concrete model before the session id: the
      // tab's pick still wins on the composer, so nothing changed for plugins.
      handleEngineEvents(
        [
          { runId: "run-reported", sessionId: null, engine: "omp", seq: 1, kind: "model", data: "glm-5" },
          { runId: "run-reported", sessionId: null, engine: "omp", seq: 2, kind: "session", data: "s-9" },
        ],
        engineDeps(),
      );

      expect(useChatStore.getState().active?.sessionId).toBe("s-9");
      expect(changed.seen).toEqual([]);
      expect(activated.seen.at(-1)).toEqual({
        engine: "omp",
        sessionId: "s-9",
        provider: null,
        model: "fufei/kimi-k3",
      });
    } finally {
      activated.dispose();
      changed.dispose();
    }
  });

  it("follows a default-channel edit made outside the picker (Settings)", async () => {
    useChatStore.setState({ activeEngine: "omp", providers: { omp: "chan-a" } });
    useChatStore.getState().startNewChat(WS);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      vi.mocked(ipc.getCliConfig).mockResolvedValueOnce({
        omp: { current: "chan-b", providers: [] },
      } as never);

      await useChatStore.getState().refreshEngines();

      expect(changed.seen).toEqual([
        { engine: "omp", sessionId: null, provider: "chan-b", model: "kimi-k3" },
      ]);
      expect(retained()).toEqual([
        { engine: "omp", sessionId: null, provider: "chan-b", model: "kimi-k3" },
      ]);
    } finally {
      changed.dispose();
    }
  });

  it("publishes the model the loaded history reveals", async () => {
    useChatStore.setState({
      activeEngine: "omp",
      sessions: [
        {
          engine: "omp",
          sessionId: "s-old",
          workspacePath: WS,
          title: "old",
          updatedAt: 0,
        } as SessionMeta,
      ],
    });
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [
        { role: "user", text: "q", ts: "2026-01-01T00:00:00Z" },
        {
          role: "assistant",
          text: "a",
          ts: "2026-01-01T00:00:01Z",
          model: "glm-5",
        },
      ],
      nextBefore: null,
      subagentHistory: [],
    } as never);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      await useChatStore.getState().selectSession("omp", "s-old", WS);

      expect(changed.seen).toEqual([
        { engine: "omp", sessionId: "s-old", provider: null, model: "glm-5" },
      ]);
      expect(retained()).toEqual([
        { engine: "omp", sessionId: "s-old", provider: null, model: "glm-5" },
      ]);
    } finally {
      changed.dispose();
    }
  });

  it("emits a picker change exactly once", async () => {
    const tab = { engine: "omp", sessionId: "s-1", workspacePath: WS };
    useChatStore.setState({ activeEngine: "omp", active: tab, openTabs: [tab] });
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      await useChatStore.getState().setModel("omp", "fufei/kimi-k3");

      expect(changed.seen).toEqual([
        {
          engine: "omp",
          sessionId: "s-1",
          provider: null,
          model: "fufei/kimi-k3",
        },
      ]);
    } finally {
      changed.dispose();
    }
  });

  it("leaves tab switches to session://activated", async () => {
    const a = { engine: "omp", sessionId: "s-1", workspacePath: WS, model: "m-a" };
    const b = { engine: "omp", sessionId: "s-2", workspacePath: WS, model: "m-b" };
    useChatStore.setState({ activeEngine: "omp", active: a, openTabs: [a, b] });
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      useChatStore.getState().focusTab("omp", "s-2", WS);
      useChatStore.getState().startNewChat(WS);

      expect(changed.seen).toEqual([]);
    } finally {
      changed.dispose();
    }
  });
});

/** 会话分叉的点击入口（真机反馈：点分支后当前窗口变空白）。
 *
 *  分叉是**点击即落盘**的（后端在 `fork_session` 里就写好继承过来的前缀转录本
 *  并登记 `sessions` 行），所以分支页签从出现的第一刻起就有历史可读。这里盯的
 *  是**页签**：如果 `openTabs` 里没有它，页签条上就看不到这条分支，用户无法切回
 *  原会话，观感就是"当前窗口被清空了"。 */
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
    expect(useChatStore.getState().parkedPendingChats[key]?.selectedBot?.id).toBe("draft");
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
    expect(useChatStore.getState().parkedPendingChats[key]?.selectedBot?.block).toBe("PRIVATE ORDINARY ROLE");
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
    useChatStore.setState({ pendingRevert: null });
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

describe("workspace default engine", () => {
  beforeEach(() => {
    resetStore();
    useChatStore.setState({
      workspaces: [{ id: "a", path: WS, name: "a", groupId: null, sortOrder: null, lastOpenedAt: null }],
      engines: [{ id: "codex", enabled: true, available: true, supportsImages: true, permissions: [] }],
      workspaceDefaultEngines: { a: "codex" },
    });
  });

  it("publishes workspaces with their preferences when settings load slowly", async () => {
    const { workspaces, engines } = useChatStore.getState();
    useChatStore.setState({ workspaces: [], engines: [], workspaceDefaultEngines: {} });
    const settings = Promise.withResolvers<Awaited<ReturnType<typeof ipc.getAppSettings>>>();
    vi.mocked(ipc.getAppSettings).mockReturnValueOnce(settings.promise);
    vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce(workspaces);
    vi.mocked(ipc.listEngines).mockResolvedValueOnce(engines);
    const unsubscribe = useChatStore.subscribe((state, previous) => {
      if (state.workspaces.length && !previous.workspaces.length) state.startNewChat(WS);
    });
    try {
      const initialization = useChatStore.getState().init();
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(useChatStore.getState().workspaces).toEqual([]);
      settings.resolve({ ...await ipc.getAppSettings(), workspaceDefaultEngines: { a: "codex" } });
      await initialization;
      expect(useChatStore.getState().active?.engine).toBe("codex");
      await useChatStore.getState().send("hello", []);
      expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ engine: "codex" }));
    } finally {
      unsubscribe();
    }
  });

  it("uses the workspace engine for the pending tab, picker and first send", async () => {
    const store = useChatStore.getState();
    store.startNewChat(WS);
    store.startNewChat(WS);
    expect(useChatStore.getState()).toMatchObject({
      activeEngine: "codex",
      openTabs: [{ engine: "codex", sessionId: null, workspacePath: WS }],
    });
    await store.send("hello", []);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ engine: "codex" }));
  });

  it.each(["workspace", "override", "picker"])("tracks a runtime switch only for the picker (%s)", (source) => {
    useChatStore.setState({
      active: { engine: "claude", sessionId: "old-session", workspacePath: WS },
      activeEngine: source === "picker" ? "codex" : "claude",
      workspaceDefaultEngines: source === "workspace" ? { a: "codex" } : {},
    });
    useChatStore.getState().startNewChat(WS, source === "override" ? "codex" : undefined);
    const state = useChatStore.getState();
    expect(state.active?.engine).toBe("codex");
    if (source === "picker") {
      expect(state.pendingRuntimeSwitch).toMatchObject({ sourceSessionId: "old-session", targetEngine: "codex" });
    } else {
      expect(state.pendingRuntimeSwitch).toBeNull();
    }
  });

  it("keeps workspaces independent and permits a one-time override", () => {
    const store = useChatStore.getState();
    const workspace = store.workspaces[0]!;
    useChatStore.setState({
      workspaces: [workspace, { ...workspace, id: "b", path: "/other" }],
      workspaceDefaultEngines: { a: "codex", b: "claude" },
      engines: [...store.engines, { ...store.engines[0]!, id: "claude" }],
    });
    store.startNewChat(WS);
    expect(useChatStore.getState().active?.engine).toBe("codex");
    store.startNewChat("/other");
    expect(useChatStore.getState().active?.engine).toBe("claude");
    store.startNewChat(WS, "claude");
    expect(useChatStore.getState().active?.engine).toBe("claude");
    expect(useChatStore.getState().workspaceDefaultEngines).toEqual({ a: "codex", b: "claude" });
    store.startNewChat(WS);
    expect(useChatStore.getState().active?.engine).toBe("codex");
  });

  it.each([
    [false, true, null, false],
    [true, false, null, false],
    [true, false, ["codex"], true],
    [false, false, ["codex"], false],
    [true, true, [], false],
  ] as const)("checks availability for enabled=%s, installed=%s, delegated=%j", (enabled, available, delegated, accepted) => {
    const store = useChatStore.getState();
    useChatStore.setState({ engines: [{ ...store.engines[0]!, enabled, available }] });
    window.__ccguiWorkspaceUI!.registerHooks({
      allowedEngines: () => delegated === null ? null : [...delegated],
      labelSuffix: () => null,
    });
    try {
      store.startNewChat(WS);
      const next = useChatStore.getState();
      expect(next.active?.engine ?? null).toBe(accepted ? "codex" : null);
      expect(next.unavailableNewChat?.engine ?? null).toBe(accepted ? null : "codex");
      expect(next.workspaceDefaultEngines).toEqual({ a: "codex" });
      expect(ipc.sendMessage).not.toHaveBeenCalled();
    } finally {
      window.__ccguiWorkspaceUI!.registerHooks(null);
    }
  });

  it("runs new-chat cleanup only when creation succeeds", () => {
    const store = useChatStore.getState();
    const onOpened = vi.fn();
    useChatStore.setState({ engines: [] });
    store.startNewChat(WS, undefined, onOpened);
    expect(onOpened).not.toHaveBeenCalled();
    store.dismissUnavailableNewChat();
    expect(onOpened).not.toHaveBeenCalled();

    store.startNewChat(WS, undefined, onOpened);
    const request = useChatStore.getState().unavailableNewChat;
    store.startNewChat(WS, "claude", request?.onOpened);
    expect(onOpened).toHaveBeenCalledTimes(1);
  });

  it("keeps the previous tab and draft when the default cannot be used", () => {
    const store = useChatStore.getState();
    store.startNewChat("/other");
    const previous = useChatStore.getState().active;
    useChatStore.setState({ engines: [], drafts: { untouched: "draft" } });
    store.startNewChat(WS);
    expect(useChatStore.getState()).toMatchObject({
      active: previous,
      drafts: { untouched: "draft" },
      unavailableNewChat: { workspacePath: WS, engine: "codex" },
    });
    store.dismissUnavailableNewChat();
    expect(useChatStore.getState().active).toBe(previous);
  });

  it("lets a picker change on an established chat win over the default in that workspace only", () => {
    const codex = useChatStore.getState().engines[0]!;
    const established = (workspacePath: string) => ({
      active: { engine: "claude", sessionId: "old-session", workspacePath },
      activeEngine: "gemini",
    });
    useChatStore.setState({
      ...established(WS),
      engines: [codex, { ...codex, id: "claude" }, { ...codex, id: "gemini" }],
    });
    useChatStore.getState().startNewChat(WS);
    expect(useChatStore.getState().active?.engine).toBe("gemini");
    expect(useChatStore.getState().pendingRuntimeSwitch).toMatchObject({
      sourceSessionId: "old-session",
      targetEngine: "gemini",
    });

    useChatStore.setState({ ...established("/other"), pendingRuntimeSwitch: null });
    useChatStore.getState().startNewChat(WS);
    expect(useChatStore.getState().active?.engine).toBe("codex");
    expect(useChatStore.getState().pendingRuntimeSwitch).toBeNull();
  });

  it("keeps the first request's cleanup when the dialog is requested again", () => {
    const store = useChatStore.getState();
    const first = vi.fn();
    const second = vi.fn();
    useChatStore.setState({ engines: [] });
    store.startNewChat(WS, undefined, first);
    store.startNewChat(WS, undefined, second);
    store.startNewChat(WS, "claude", useChatStore.getState().unavailableNewChat?.onOpened);
    expect(first).toHaveBeenCalledTimes(1);
    expect(second).not.toHaveBeenCalled();
  });

  it("runs the open callback before the new tab activates", () => {
    let activeDuringCallback: unknown = "unset";
    useChatStore.getState().startNewChat(WS, undefined, () => {
      activeDuringCallback = useChatStore.getState().active;
    });
    expect(activeDuringCallback).toBeNull();
    expect(useChatStore.getState().active?.engine).toBe("codex");
  });
});

describe("selectSession tab-switch stability", () => {
  it("preserves openTabs and stored tab references when switching between open tabs", async () => {
    const tabA = { engine: "codex", sessionId: "s-a", workspacePath: "/ws" };
    const tabB = { engine: "codex", sessionId: "s-b", workspacePath: "/ws" };
    useChatStore.setState({
      openTabs: [tabA, tabB],
      active: tabA,
      activeEngine: "codex",
      restoredSessionKeys: { "codex/s-a": true, "codex/s-b": true },
      bySession: {
        "codex/s-a": {
          ...EMPTY_SESSION,
          messages: [{ seq: 1, role: "user", text: "hi A", ts: null }],
        },
        "codex/s-b": {
          ...EMPTY_SESSION,
          messages: [{ seq: 1, role: "user", text: "hi B", ts: null }],
        },
      },
    });
    const openTabsBefore = useChatStore.getState().openTabs;
    await useChatStore.getState().selectSession("codex", "s-b", "/ws");
    expect(useChatStore.getState().openTabs).toBe(openTabsBefore);
    expect(useChatStore.getState().active).toBe(tabB);
  });
});

describe("Claude parked send ownership", () => {
  const tab = { engine: "claude", sessionId: "ownership", workspacePath: WS };
  const key = "claude/ownership";
  const get = useChatStore.getState;
  beforeEach(() => {
    resetStore();
    useChatStore.setState({ active: tab, openTabs: [tab], composerAttachments: {},
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
  });

  it.each([true, false])("resends only the original computer-use grant (%s)", async original => {
    const guard = vi.spyOn(await import("./computer-use"), "computerUseRefusalKey").mockReturnValue(null);
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
        handleEngineEvents([{ ...tab, runId: runId!, kind: "done", seq: 1, data: {} }], engineDeps());
        return { runId: runId!, sessionId: tab.sessionId };
      }).mockRejectedValueOnce(Error("CCGUI_FOLLOWUP_CHANGED"));
      await get().send("original", [], { computerUse: original });
      await get().send("withdrawn", [], { computerUse: !original });
      await get().resendLastUser(key);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: "original", computerUse: original }));
    } finally {
      guard.mockRestore();
    }
  });

  it.each(["CCGUI_FOLLOWUP_CHANGED", "invalid image"])("restores the rejected send before releasing the queue (%s)", async failure => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const e = { ...tab, runId: "parked-owner" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().setDraft(key, "new");
      get().queueMessage("queued", [], undefined, tab);
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }]);
      throw Error(failure);
    }).mockImplementationOnce(async ({runId}) => ({runId: runId!, sessionId: tab.sessionId}));
    await get().send("unsent", ["old.png"]);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background", "queued"]);
    expect(get().drafts[key]).toBe("unsent\nnew");
    expect(get().composerAttachments[key].images).toEqual(["old.png"]);
    expect(get().bySession[key].streaming).toBe(true);
  });

  it("restores a late rejection without disturbing a replacement send", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().setDraft(key, "new");
      await get().send("replacement", []);
      throw Error("invalid image");
    }).mockImplementationOnce(async ({ runId }) => ({ runId: runId!, sessionId: tab.sessionId }));
    await get().send("unsent", ["old.png"]);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["replacement"]);
    expect(get().drafts[key]).toBe("unsent\nnew");
    expect(get().composerAttachments[key].images).toEqual(["old.png"]);
    expect(get().bySession[key].streaming).toBe(true);
  });

  it.each(["success", "stop"])("holds the queue across the old done and the new launch (%s)", async outcome => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const old = { ...tab, runId: "parked-owner" };
    const ack = Promise.withResolvers<void>();
    const ready = Promise.withResolvers<void>();
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      get().queueMessage("queued", [], undefined, tab);
      emit([{ ...old, seq: 2, kind: "turn_resumed", data: null },
        { ...old, seq: 3, kind: "delta", data: "background" },
        { ...old, seq: 4, kind: "done", data: {} }]);
      ready.resolve();
      await ack.promise;
      return { runId: runId!, sessionId: tab.sessionId };
    });
    const send = get().send("interject", []);
    await ready.promise;
    const next = { ...tab, runId: vi.mocked(ipc.sendMessage).mock.calls[0][0].runId! };
    try {
      expect(get().bySession[key].streaming).toBe(true);
      expect(get().streamingByKey[key]).toBe(true);
      expect(get().bySession[key].queue.map(item => item.text)).toEqual(["queued"]);
      emit([{ ...next, seq: 1, kind: "launch", data: { model: "claude" } }]);
      if (outcome === "stop") await get().interrupt();
    } finally {
      ack.resolve();
      await send;
    }
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    emit([{ ...next, seq: 2, kind: "delta", data: "new answer" },
      { ...next, seq: 3, kind: "done", data: {} }]);
    if (outcome === "stop") {
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(get().bySession[key].queue.map(item => item.text)).toEqual(["queued"]);
    } else {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
      expect(get().bySession[key].messages.slice(-2).map(m => m.text)).toEqual(["new answer", "queued"]);
    }
  });

  it("restores missing images even when the old reply has already finished", async () => {
    const e = { ...tab, runId: "parked-owner" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }], engineDeps());
      throw Error("image not found");
    });
    await get().send("unsent", ["missing.png"]);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background"]);
    expect(get().drafts[key]).toBe("unsent");
    expect(get().composerAttachments[key].images).toEqual(["missing.png"]);
    expect(get().bySession[key].streaming).toBe(false);
  });

  it.each([true, false])("keeps uncertain delivery visible without retrying (old error first %s)", async early => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const e = { ...tab, runId: "parked-owner" };
    const failOld = () => emit([{ ...e, seq: 4, kind: "error", data: "old failed" }]);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().queueMessage("later", [], undefined, tab);
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" }]);
      if (early) failOld();
      throw Error("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
    });
    await get().send("possibly sent", []);
    if (!early) failOld();
    emit([{ ...e, seq: 5, kind: "warn", data: "late stderr" }]);
    const session = get().bySession[key];
    expect(session.error).toBe(i18n.t("chat.followupDeliveryUnknown"));
    expect(session.messages.map(m => m.text)).toContain("possibly sent");
    expect(get().drafts[key]).toBeFalsy();
    expect(session.queue.map(item => item.text)).toEqual(["later"]);
    expect(session.streaming).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  });

  it("replays a foreign provisional done, resumption and answer in order", async () => {
    const e = { ...tab, runId: "other-auto" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
        { ...e, seq: 2, kind: "delta", data: "first" },
        { ...e, seq: 3, kind: "done", data: { awaitingFollowup: true } }], engineDeps());
      handleEngineEvents([{ ...e, seq: 4, kind: "turn_resumed", data: null },
        { ...e, seq: 5, kind: "delta", data: "last" },
        { ...e, seq: 6, kind: "done", data: {} }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["first", "last"]);
    expect(get().bySession[key].streaming).toBe(false);
  });

  it("routes an unidentified prefix once a different session is known", async () => {
    const e = { ...tab, sessionId: "other-session", runId: "other-prefix" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, sessionId: null, seq: 1, kind: "delta", data: "prefix" },
        { ...e, seq: 2, kind: "done", data: {} }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession["claude/other-session"].messages.map(m => m.text)).toEqual(["prefix"]);
  });

  it("does not drain between a buffered provisional done and its resumption", async () => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
    const e = { ...tab, runId: "remote-resuming" };
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().queueMessage("later", [], undefined, tab);
      emit([{ ...e, seq: 1, kind: "delta", data: "first" },
        { ...e, seq: 2, kind: "done", data: { awaitingFollowup: true } },
        { ...e, seq: 3, kind: "turn_resumed", data: null },
        { ...e, seq: 4, kind: "delta", data: "final" }]);
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    expect(get().bySession[key].queue.map(item => item.text)).toEqual(["later"]);
    emit([{ ...e, seq: 5, kind: "done", data: {} }]);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(get().bySession[key].messages.map(m => m.text)).toEqual(["first", "final", "later"]);
  });

  it("replays foreign question and plan settlements after the cards", async () => {
    const e = { ...tab, runId: "other-approval" };
    const plan = { ...e, planId: "p", revision: 1, title: "Plan", content: "Steps", status: "awaiting_review" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
        { ...e, seq: 2, kind: "question", data: { requestId: "r", permission: { toolName: "Read", input: {} } } },
        { ...e, seq: 3, kind: "question_settled", data: { requestId: "r", decision: "deny" } },
        { ...e, seq: 4, kind: "plan_review", data: plan },
        { ...e, seq: 5, kind: "done", data: {} },
        { ...e, seq: 6, kind: "plan_review_settled", data: { ...plan, status: "expired" } }], engineDeps());
      throw Error("CCGUI_FOLLOWUP_CHANGED");
    });
    await get().send("unsent", []);
    const rows = get().bySession[key].messages;
    expect(rows.find(m => m.question)?.question?.status).toBe("dismissed");
    expect(rows.find(m => m.planReview)?.planReview?.status).toBe("expired");
  });

  it("replays a legacy backend's early answer after its ACK confirms ownership", async () => {
    const finished = vi.fn();
    const dispose = registerTurnHooks("test.legacy-owner", { afterTurn: finished });
    const e = { ...tab, runId: "legacy-owner" };
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        handleEngineEvents([
          ...Array.from({ length: 300 }, (_, seq) => ({ ...e, seq, kind: "delta" as const, data: "字" })),
          { ...e, seq: 300, kind: "done", data: {} },
        ], engineDeps());
        expect(finished).not.toHaveBeenCalled();
        return { runId: e.runId, sessionId: e.sessionId };
      });
      await get().send("local", []);
      await vi.waitFor(() => expect(finished).toHaveBeenCalledTimes(1));
      expect(finished.mock.calls[0][0]).toMatchObject({ status: "completed", runId: e.runId });
      expect(get().bySession[key].messages.map(m => m.text)).toEqual(["local", "字".repeat(300)]);
    } finally {
      dispose();
    }
  });

  it.each(["beforeSwitch", "beforeTurn"])("withdraws a send replaced during %s without losing its draft", async hook => {
    await get().init();
    useChatStore.setState({ active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, settledRunIds: ["parked-owner"] } } });
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const gate = Promise.withResolvers<void>();
    const entered = Promise.withResolvers<void>();
    const pause = () => { entered.resolve(); return gate.promise; };
    if (hook === "beforeSwitch") {
      useChatStore.setState({ pendingRuntimeSwitch: {
        sourceEngine: "codex", sourceSessionId: "source", targetEngine: tab.engine,
        targetSessionId: tab.sessionId, workspacePath: tab.workspacePath,
      } });
    }
    const dispose = hook === "beforeSwitch"
      ? registerRuntimeSwitchHooks("test.prepare-queue", { beforeSwitch: pause })
      : registerTurnHooks("test.prepare-queue", { beforeTurn: pause });
    try {
      const first = get().send("unsent", ["lost.png"]);
      await entered.promise;
      get().queueMessage("queued", [], undefined, tab);
      const e = { ...tab, runId: "parked-owner" };
      emit([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" },
        { ...e, seq: 4, kind: "done", data: {} }]);
      gate.resolve();
      await first;
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      expect(get().bySession[key].messages.map(m => m.text)).toEqual(["background", "queued"]);
      expect(get().drafts[key]).toBe("unsent");
      expect(get().composerAttachments[key].images).toEqual(["lost.png"]);
    } finally {
      gate.resolve();
      dispose();
    }
  });

  it("keeps an automatically resumed run alive after an image error", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      const e = { ...tab, runId: "parked-owner" };
      handleEngineEvents([{ ...e, seq: 2, kind: "turn_resumed", data: null },
        { ...e, seq: 3, kind: "delta", data: "background" }], engineDeps());
      throw Error("image not found");
    });
    await get().send("rejected", ["missing.png"]);
    expect(get().bySession[key].streaming).toBe(true);
    expect(get().streamingByKey[key]).toBe(true);
    expect(get().drafts[key]).toBe("rejected");
    handleEngineEvents([{ ...tab, runId: "parked-owner", seq: 3, kind: "done", data: {} }], engineDeps());
  });

  it("settles an oversized early answer and marks the local history for recovery", async () => {
    const e = { ...tab, runId: "large-legacy" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...e, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
        { ...e, seq: 1, kind: "done", data: {} },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    expect(get().bySession[key].streaming).toBe(false);
    expect(get().bySession[key].historyEvicted).toBe(true);
  });

  it.each(["before", "after", "queued"])("recovers oversized early replies on error (%s ACK / successor)", async timing => {
    const event = { ...tab, runId: "large-error-" + timing };
    const failure = { ...event, seq: 1, kind: "error" as const, data: "disconnected" };
    const meta = { ...tab, title: "existing", updatedAt: 1, messageCount: 1 };
    useChatStore.setState({ sessions: [meta] as SessionMeta[] });
    const page = vi.mocked(ipc.loadSessionPage);
    const reloads = () => page.mock.calls.filter(call => call[4] === true);
    page.mockClear().mockResolvedValue({
      messages: [{ seq: 1, role: "assistant", text: "补回的回答🙂", ts: null }],
      nextBefore: null, subagentHistory: [],
    });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...event, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
        ...(timing === "before" ? [failure] : []),
      ], engineDeps());
      return { runId: event.runId, sessionId: event.sessionId };
    });
    await get().send("local", []);
    if (timing !== "before") {
      expect(get().bySession[key].historyEvicted).toBe(true);
      expect(reloads()).toHaveLength(0);
      const deps = engineDeps();
      if (timing === "queued") {
        deps.drainQueue = () => {
          routeRun("queued-recovery", key);
          useChatStore.setState(s => ({
            streamingByKey: { [key]: true },
            bySession: { [key]: { ...s.bySession[key], streaming: true } },
          }));
        };
      }
      handleEngineEvents([failure, failure], deps);
      if (timing === "queued") {
        await Promise.resolve();
        expect(reloads()).toHaveLength(0);
        handleEngineEvents([{ ...event, runId: "queued-recovery", seq: 2, kind: "done", data: {} }], engineDeps());
      }
    }
    await vi.waitFor(() => expect(get().bySession[key].historyEvicted).toBe(false));
    expect(reloads()).toHaveLength(1);
    expect(get().bySession[key].messages.at(-1)?.text).toBe("补回的回答🙂");
    if (timing !== "queued") expect(get().bySession[key].error).toBe("disconnected");
  });

  it("reloads history after done when oversized early events arrived before ACK", async () => {
    const e = { ...tab, runId: "large-still-streaming" };
    const meta = {
      engine: tab.engine,
      sessionId: tab.sessionId,
      workspacePath: "/w",
      title: "t",
      updatedAt: new Date().toISOString(),
      messageCount: 1,
    };
    const originalReload = get().reloadSession;
    const reloadSession = vi.fn().mockResolvedValue(undefined);
    useChatStore.setState({ sessions: [meta] as never, reloadSession });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        { ...e, seq: 0, kind: "delta", data: "大".repeat(1024 * 1024) },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    await Promise.resolve();
    expect(get().bySession[key].streaming).toBe(true);
    expect(get().bySession[key].historyEvicted).toBe(true);
    expect(reloadSession).not.toHaveBeenCalled();

    handleEngineEvents([{ ...e, seq: 1, kind: "done", data: {} }], engineDeps());
    await Promise.resolve();
    expect(get().bySession[key].streaming).toBe(false);
    expect(reloadSession).toHaveBeenCalledTimes(1);
    expect(reloadSession).toHaveBeenCalledWith(meta);
    useChatStore.setState({ reloadSession: originalReload });
  });

  it("preserves alternating early thinking and text beyond the old event cap", async () => {
    const e = { ...tab, runId: "mixed-legacy" };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      handleEngineEvents([
        ...Array.from({ length: 300 }, (_, seq) => ({ ...e, seq,
          kind: seq % 2 ? "thinking" as const : "delta" as const, data: String(seq) + "|" })),
        { ...e, seq: 300, kind: "done", data: {} },
      ], engineDeps());
      return { runId: e.runId, sessionId: e.sessionId };
    });
    await get().send("local", []);
    const rows = get().bySession[key].messages.slice(1);
    for (const [offset, role] of ["assistant", "thinking"].entries()) {
      expect(rows.filter(m => m.role === role).map(m => m.text).join("")).toBe(
        Array.from({ length: 150 }, (_, i) => (2 * i + offset) + "|").join(""),
      );
    }
    expect(get().bySession[key].streaming).toBe(false);
  });

  it("does not give a foreign turn the local afterTurn hook", async () => {
    const finished = vi.fn();
    const dispose = registerTurnHooks("test.foreign", { afterTurn: finished });
    const e = { ...tab, runId: "foreign-owner" };
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        handleEngineEvents([{ ...e, seq: 1, kind: "launch", data: {} },
          { ...e, seq: 2, kind: "delta", data: "remote" }], engineDeps());
        throw Error("CCGUI_FOLLOWUP_CHANGED");
      });
      await get().send("local", []);
      handleEngineEvents([{ ...e, seq: 3, kind: "done", data: {} }], engineDeps());
      await vi.waitFor(() => expect(finished).toHaveBeenCalledTimes(1));
      expect(finished.mock.calls[0][0].status).toBe("failed");
      expect(get().bySession[key].messages.map(m => m.text)).toContain("remote");
    } finally {
      dispose();
    }
  });
});
