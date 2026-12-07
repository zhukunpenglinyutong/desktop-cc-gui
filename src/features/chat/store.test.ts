import { clearSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type ForkPlan, type SessionMeta } from "@/lib/ipc";
import { sha256Hex } from "@/lib/sha256";
import { PSEUDO_LOCAL } from "@/features/settings/providers";
import {
  pluginBus,
  resetPluginBusForTests,
  SESSION_ACTIVATED_TOPIC,
  SESSION_SELECTION_CHANGED_TOPIC,
} from "@/features/plugins/runtime/events";
import { setPluginSessionEffort, useChatStore } from "./store";
import { OPEN_TABS_KEY, persistTabs, sessionKey } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";
import { handleEngineEvents, type EngineEventDeps } from "./store/engine-events";
import { registerSessionHooks, registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { startPluginChatRun, interruptPluginChatRun } from "@/features/plugins/runtime/session-run-bridge";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { getConversationModeState } from "@/features/plugins/conversation/state";
import { buildRewindContext, promptStringBytes } from "./store/rewind-context";
import { engineSupportsFork } from "./fork";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    interruptSession: vi.fn(async () => true),
    captureTurnSnapshot: vi.fn(async () => true),
    restoreTurnFiles: vi.fn(async () => ({ reverted: [], conflicts: [] })),
    resolveEnabledBuiltInAgent: vi.fn(),
    closeIdleCodeBuddy: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    rememberSessionProvider: vi.fn(async () => {}),
    listWorkspaces: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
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
  resetPluginBusForTests();
  vi.mocked(ipc.sendMessage).mockClear();
  vi.mocked(ipc.interruptSession).mockClear();
  vi.mocked(ipc.archiveSession).mockClear();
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
    providerIds: {},
    efforts: {},
    archivedSessionKeys: {},
    bySession: {},
    streamingByKey: {},
    retryingByKey: {},
    forkingByKey: {},
    unseen: {},
    drafts: {},
    parkedPendingChats: {},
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

  it.each(["codex", "claude", "opencode"])("sends legacy Windows session labels as native paths to %s", async (engine) => {
    useChatStore.setState({ activeEngine: engine });
    useChatStore.getState().startNewChat(WS);
    const id = useChatStore.getState().active;
    expect(id?.engine).toBe(engine);
    const prompt = 'Review @"/C:/Users/Test User/sessions/rollout-1.jsonl" and @/D:/session.jsonl';
    const expected = 'Review @"C:/Users/Test User/sessions/rollout-1.jsonl" and @D:/session.jsonl';
    await useChatStore.getState().send(prompt, []);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ engine, prompt: expected, sessionId: null }));
  });

  it("a tab without overrides sends with the engine default", async () => {
    useChatStore.setState({ activeEngine: "omp", models: { omp: "kimi-k3" } });
    useChatStore.getState().startNewChat(WS);

    await useChatStore.getState().send("hi", []);
    expect(vi.mocked(ipc.sendMessage)).toHaveBeenCalledWith(
      expect.objectContaining({ model: "kimi-k3", effort: null }),
    );
  });

  it("sends with the repaired channel model and clears a stale override for an empty list", async () => {
    useChatStore.setState({
      activeEngine: "claude",
      models: { claude: "old-channel-model" },
      providers: { claude: "new-channel" },
      providerIds: { claude: ["new-channel"] },
    });
    useChatStore.getState().startNewChat(WS);
    const tab = useChatStore.getState().active!;
    useChatStore.getState().resetTabModel(tab, "new-channel-model");
    // A late reset for the previous tab snapshot must not overwrite the new pick.
    useChatStore.getState().resetTabModel(tab, "stale-model");
    expect(useChatStore.getState().models.claude).toBe("old-channel-model");
    await useChatStore.getState().send("hi", []);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
      model: "new-channel-model",
      providerId: "new-channel",
    }));
    useChatStore.getState().resetTabModel(useChatStore.getState().active!, "");
    expect(useChatStore.getState().active?.model).toBe("");
    expect(useChatStore.getState().openTabs[0]?.model).toBe("");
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
    await sending;

    // sendPrompt saw the interrupted flag once the ids materialized and
    // killed the run that Stop could not reach.
    expect(vi.mocked(ipc.interruptSession)).toHaveBeenCalledWith("run-9");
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

  it("continues a session on the model that session actually ran", async () => {
    const a = sess("s-a");
    useChatStore.setState({
      activeEngine: "omp",
      openTabs: [a],
      active: a,
      models: { omp: "kimi-k3" },
      bySession: {
        "omp/s-a": {
          ...EMPTY_SESSION,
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
        "omp/s-a": { ...EMPTY_SESSION, activeModel: "gpt-5.6-luna" },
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
    useChatStore.setState({
      activeEngine: "omp", providers: { omp: "chan-a" }, providerIds: { omp: ["chan-a"] },
    });
    useChatStore.getState().startNewChat(WS);
    const changed = watch(SESSION_SELECTION_CHANGED_TOPIC);
    try {
      vi.mocked(ipc.getCliConfig).mockResolvedValueOnce({
        omp: { current: "chan-b", providers: { "chan-b": {} } },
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
    expect(ipc.forkSession).toHaveBeenCalledWith("claude", SRC, FORK_ANCHOR, true);
    // 原地换页签：标签页数量不变，源会话的位置被新分支顶替，另一条标签页不受影响。
    expect(s.openTabs).toHaveLength(2);
    expect(s.openTabs.some((t) => t.sessionId === SRC)).toBe(false);
    expect(s.openTabs.some((t) => t.sessionId === "other")).toBe(true);
    expect(s.openTabs.some((t) => t.sessionId === "target-session")).toBe(true);
    expect(s.active?.sessionId).toBe("target-session");
    // 文件还原按「原始会话」查找，不是刚切过去的新分支。
    expect(ipc.restoreTurnFiles).toHaveBeenCalledWith("claude", SRC, WS, TURN_ANCHOR);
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

    expect(ipc.forkSession).toHaveBeenCalledTimes(1);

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

describe("engine-independent turn rewind", () => {
  const rows = [
    { seq: 1, role: "user", text: "Previous question", ts: null },
    { seq: 2, role: "assistant", text: "Previous answer", ts: null },
    { seq: 3, role: "user", text: "Discard this turn", ts: null, images: ["original.png"] },
    { seq: 4, role: "assistant", text: "Discard this answer", ts: null },
  ];

  beforeEach(() => {
    resetStore();
    vi.mocked(ipc.forkSession).mockClear();
    vi.mocked(ipc.restoreTurnFiles).mockClear();
    vi.mocked(ipc.captureTurnSnapshot).mockClear();
    useChatStore.setState({ sessions: [], composerAttachments: {}, pendingRevert: null });
  });

  function open(engine: string, messages = rows, nextBefore: number | null = null) {
    const tab = { engine, sessionId: "source", workspacePath: WS };
    const key = sessionKey(engine, tab.sessionId, WS);
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, messages, nextBefore } },
    });
    return { tab, key, pendingKey: sessionKey(engine, null, WS) };
  }

  it.each(["claude", "codex", "dsh", "grok", "qoder-cn", "pi", "omp", "opencode", "codebuddy"])(
    "edits the first turn in %s and resends with a valid channel",
    async (engine) => {
    const { tab, key, pendingKey } = open(engine);
    useChatStore.setState((state) => ({
      bySession: { [key]: { ...state.bySession[key], activeProvider: "deleted-uuid" } },
      providers: { [engine]: "working-channel" },
      providerIds: { [engine]: ["working-channel"] },
    }));
    const turnAnchor = { seqHint: 1, userTextSha256: sha256Hex(rows[0].text) };
    useChatStore.getState().requestRevert({
      ...tab, mode: "edit", text: "First draft", images: ["first.png"], turnAnchor, forkAnchor: null,
    });
    expect(await useChatStore.getState().confirmPendingRevert()).toBe(pendingKey);
    const state = useChatStore.getState();
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).toHaveBeenCalledWith(engine, tab.sessionId, WS, turnAnchor);
    expect(state.openTabs).toEqual([{ ...tab, sessionId: null }]);
    expect(state.bySession[pendingKey]?.messages ?? []).toEqual([]);
    expect(state.drafts[pendingKey]).toBe("First draft");
    expect(state.composerAttachments[pendingKey]?.images).toEqual(["first.png"]);

    vi.mocked(ipc.sendMessage).mockImplementationOnce(async (args) => ({ runId: args.runId!, sessionId: "replacement" }));
    await useChatStore.getState().send(state.drafts[pendingKey], state.composerAttachments[pendingKey]!.images);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      engine, sessionId: null, providerId: "working-channel", imagePaths: ["first.png"], prompt: "First draft",
    }));
    expect(ipc.rememberSessionProvider).toHaveBeenCalledWith(engine, "replacement", "working-channel");
    expect(useChatStore.getState().active).toMatchObject({ engine, sessionId: "replacement" });
  });

  it.each([
    "claude", "codex", "dsh", "kimi", "minimax", "codebuddy", "grok",
    "pi", "omp", "agy", "opencode", "qoder", "qoder-cn",
  ])("bounds a large rewind before it reaches %s", async (engine) => {
    const repeated = ('😀汉字"\\\n\u0000').repeat(600);
    const old = Array.from({ length: 55 }, (_, turn) => [
      { seq: turn * 2 + 1, role: "user", text: `Old question ${turn} ${repeated}`, ts: null },
      { seq: turn * 2 + 2, role: "assistant", text: `Old answer ${turn} ${repeated}`, ts: null },
    ]).flat();
    const huge = "NEVER_REPLAY_THIS".repeat(150_000);
    const recent = [
      { seq: 111, role: "user", text: "Recent question", ts: null, images: ["historical.png"] },
      {
        seq: 112, role: "tool", text: "Read historic file", path: "src/file.ts", ts: null,
        args: { fullDocument: huge }, result: { output: huge, exitCode: 0 },
      },
      {
        seq: 113, role: "tool", text: "Shell", args: { command: `git ${huge}` },
        result: { isError: true, error: { message: "repository unavailable\n" + huge } }, ts: null,
      },
      { seq: 114, role: "assistant", text: "Recent answer", ts: null },
    ];
    const target = { seq: 115, role: "user", text: "Discarded message", ts: null };
    const { tab, key, pendingKey } = open(engine, [...old, ...recent, target]);
    if (engineSupportsFork(engine)) {
      vi.mocked(ipc.forkSession).mockRejectedValueOnce("rewind_native_context_too_large");
    }
    await useChatStore.getState().revertTurn(
      engine, tab.sessionId, WS,
      { seqHint: target.seq, userTextSha256: sha256Hex(target.text) },
      { seqHint: recent[0].seq, userTextSha256: sha256Hex(recent[0].text) },
    );
    expect(useChatStore.getState().bySession[key].messages.at(-1)).toBe(target);
    expect(useChatStore.getState().bySession[pendingKey].messages[111]).toBe(recent[1]);

    vi.mocked(ipc.sendMessage).mockImplementationOnce(async (args) => ({ runId: args.runId!, sessionId: "bounded" }));
    await useChatStore.getState().send("Edited text", ["current.png", "current.png"]);
    const payload = vi.mocked(ipc.sendMessage).mock.lastCall![0];
    expect(payload).toMatchObject({ engine, sessionId: null, prompt: "Edited text", imagePaths: ["current.png"] });
    const context = payload.promptContributions.find((part) => part.id === "ccgui:reverted-context")!.content;
    expect(promptStringBytes(context)).toBeLessThanOrEqual(24 * 1024);
    expect(new TextEncoder().encode(JSON.stringify(payload)).length).toBeLessThan(25 * 1024);
    expect(context).toMatch(/\d+ earlier or lower-priority records omitted/);
    expect(context).not.toMatch(/NEVER_REPLAY_THIS|Old question 0|Discarded message|historical.png/);
    expect(context).toContain("Recent question");
    expect(context).toContain("Recent answer");
    expect(context.indexOf("Recent question")).toBeLessThan(context.indexOf("Recent answer"));
    expect(useChatStore.getState().bySession[sessionKey(engine, "bounded", WS)].continuation).toBeUndefined();

    const short = buildRewindContext(recent);
    expect(short).toContain("Read src/file.ts — completed (output omitted)");
    expect(short).toContain("Shell git — failed: repository unavailable");
    expect(short).not.toMatch(/NEVER_REPLAY_THIS|args|result|historical.png/);
  });

  it("loads older history and sends the small prefix once as internal context", async () => {
    const { tab, pendingKey } = open("opencode", rows.slice(2), 3);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: rows.slice(0, 2), nextBefore: null, subagentHistory: [],
    });
    const turnAnchor = { seqHint: 3, userTextSha256: sha256Hex(rows[2].text) };
    useChatStore.getState().requestRevert({
      ...tab, mode: "edit", text: rows[2].text, images: rows[2].images!, turnAnchor, forkAnchor: null,
    });
    await useChatStore.getState().confirmPendingRevert();
    expect(ipc.loadSessionPage).toHaveBeenCalledWith("opencode", tab.sessionId, 500, 3);
    expect(ipc.forkSession).not.toHaveBeenCalled();
    expect(ipc.restoreTurnFiles).toHaveBeenCalledWith("opencode", tab.sessionId, WS, turnAnchor);
    expect(useChatStore.getState().bySession[pendingKey].messages.map((message) => message.role))
      .toEqual(["user", "assistant", "revert_notice"]);
    expect(useChatStore.getState().drafts[pendingKey]).toBe(rows[2].text);
    expect(useChatStore.getState().composerAttachments[pendingKey]?.images).toEqual(rows[2].images);

    vi.mocked(ipc.sendMessage).mockImplementationOnce(async (args) => ({ runId: args.runId!, sessionId: "continued" }));
    await useChatStore.getState().send("My new prompt", []);
    const send = vi.mocked(ipc.sendMessage).mock.calls[0][0];
    expect(send).toMatchObject({ sessionId: null, prompt: "My new prompt" });
    expect(send.promptContributions[0]).toMatchObject({ placement: "request-tail", visibility: "internal" });
    expect(send.promptContributions[0].content).toContain("Previous answer");
    expect(send.promptContributions[0].content).not.toContain("Discard this");
    expect(ipc.captureTurnSnapshot).toHaveBeenCalledWith("opencode", null, WS, { userTextSha256: sha256Hex("My new prompt") }, "before", send.runId);
    expect(vi.mocked(ipc.captureTurnSnapshot).mock.invocationCallOrder[0])
      .toBeLessThan(vi.mocked(ipc.sendMessage).mock.invocationCallOrder[0]);
    const nativeKey = sessionKey("opencode", "continued", WS);
    expect(useChatStore.getState().bySession[nativeKey].messages.at(-1)?.text).toBe("My new prompt");
    handleEngineEvents([{ kind: "done", engine: "opencode", runId: send.runId!, sessionId: "continued", seq: 1, data: {} }], engineDeps());
    expect(ipc.captureTurnSnapshot).toHaveBeenCalledWith("opencode", "continued", WS, { userTextSha256: sha256Hex("My new prompt") }, "after", send.runId);
    await useChatStore.getState().send("Another prompt", []);
    expect(vi.mocked(ipc.sendMessage).mock.lastCall?.[0].promptContributions).toEqual([]);
  });

  it("does not send a deleted Codex channel when editing and resuming a native fork", async () => {
    const { tab, key } = open("codex");
    const deletedId = "8ceb5a82-f714-42c2-868f-1fa779fe22b8";
    useChatStore.setState((state) => ({
      bySession: { [key]: { ...state.bySession[key], activeProvider: deletedId } },
      providerIds: { claude: [deletedId], codex: [] },
      providers: { codex: PSEUDO_LOCAL },
    }));
    const forkAnchor = { seqHint: 1, userTextSha256: sha256Hex(rows[0].text), tailOccurrence: 0 };
    const turnAnchor = { seqHint: 3, userTextSha256: sha256Hex(rows[2].text), tailOccurrence: 0 };
    vi.mocked(ipc.forkSession).mockResolvedValueOnce({
      sourceSessionId: tab.sessionId, sourceEngine: "codex", targetSessionId: "rewound",
      atTip: false, keepRecords: 2, sourceTitle: "Source",
    });
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: rows.slice(0, 2), nextBefore: null, subagentHistory: [],
    });

    useChatStore.getState().requestRevert({
      ...tab, mode: "edit", text: rows[2].text, images: rows[2].images!, turnAnchor, forkAnchor,
    });
    const target = await useChatStore.getState().confirmPendingRevert();
    expect(target).toBe("codex/rewound");
    expect(ipc.forkSession).toHaveBeenCalledWith("codex", tab.sessionId, forkAnchor, true);
    expect(ipc.restoreTurnFiles).toHaveBeenCalledWith("codex", tab.sessionId, WS, turnAnchor);
    const state = useChatStore.getState();
    expect(state.bySession[target!].messages).toEqual(rows.slice(0, 2));
    expect(state.drafts[target!]).toBe(rows[2].text);
    await state.send("Send again", state.composerAttachments[target!]!.images);
    expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      engine: "codex", sessionId: "rewound", providerId: PSEUDO_LOCAL,
    }));
    expect(vi.mocked(ipc.sendMessage).mock.lastCall![0].promptContributions)
      .not.toEqual(expect.arrayContaining([expect.objectContaining({ id: "ccgui:reverted-context" })]));
  });

  it("finds a repeated turn by its position from the end after its sequence number changes", async () => {
    const duplicate = [
      ...rows.slice(0, 2),
      { seq: 7, role: "user", text: rows[0].text, ts: null },
      { seq: 8, role: "assistant", text: "Discard this reply", ts: null },
      { seq: 9, role: "user", text: rows[0].text, ts: null },
    ];
    const { tab, pendingKey } = open("omp", duplicate.slice(2), 7);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: duplicate.slice(0, 2), nextBefore: null, subagentHistory: [],
    });
    const anchor = { seqHint: 4, userTextSha256: sha256Hex(rows[0].text), tailOccurrence: 1 };
    await useChatStore.getState().revertTurn("omp", tab.sessionId, WS, anchor, null);
    expect(ipc.restoreTurnFiles).toHaveBeenCalledWith("omp", tab.sessionId, WS, anchor);
    expect(useChatStore.getState().bySession[pendingKey].continuation).toBe(buildRewindContext(rows.slice(0, 2)));
  });

  it("rechecks the channel after a snapshot if the channel is deleted mid-send", async () => {
    const { tab, key } = open("codex");
    const snapshot = Promise.withResolvers<boolean>();
    useChatStore.setState((state) => ({
      providers: { codex: "to-delete" }, providerIds: { codex: ["to-delete"] },
      bySession: { [key]: { ...state.bySession[key], activeProvider: "to-delete" } },
    }));
    vi.mocked(ipc.captureTurnSnapshot).mockReturnValueOnce(snapshot.promise);
    const sending = useChatStore.getState().send("Check", []);
    await vi.waitFor(() => expect(ipc.captureTurnSnapshot).toHaveBeenCalled());
    vi.mocked(ipc.getCliConfig).mockResolvedValueOnce({
      codex: { current: "replacement", providers: { replacement: {} } },
    } as never);
    await useChatStore.getState().refreshEngines();
    snapshot.resolve(true);
    await sending;

    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
      sessionId: tab.sessionId, providerId: "replacement",
    }));
    expect(useChatStore.getState().bySession[key].activeProvider).toBe("replacement");
  });

  it("keeps the context for retry when launching the first request fails", async () => {
    const { tab, pendingKey } = open("pi");
    await useChatStore.getState().revertTurn("pi", tab.sessionId, WS, { seqHint: 3, userTextSha256: sha256Hex(rows[2].text) }, null);
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("unavailable"));
    await useChatStore.getState().send("Try again", []);
    expect(useChatStore.getState().bySession[pendingKey].continuation).toBe(buildRewindContext(rows.slice(0, 2)));
    await useChatStore.getState().send("Try again", []);
    expect(vi.mocked(ipc.sendMessage).mock.lastCall?.[0].promptContributions[0].content).toContain("Previous answer");
  });

  it("keeps a displaced new-chat draft separate from the rewind and restores it on New Chat", async () => {
    const { tab, pendingKey } = open("pi");
    useChatStore.setState({
      openTabs: [tab, { ...tab, sessionId: null }],
      drafts: { [pendingKey]: "Unrelated draft" },
      composerAttachments: { [pendingKey]: { images: ["unrelated.png"], previews: {}, error: null } },
    });
    await useChatStore.getState().revertTurn("pi", tab.sessionId, WS, { seqHint: 1, userTextSha256: sha256Hex(rows[0].text) }, null);
    expect(useChatStore.getState().drafts[pendingKey]).toBeUndefined();
    expect(useChatStore.getState().composerAttachments[pendingKey]).toBeUndefined();
    useChatStore.getState().closeTab("pi", null, WS);
    useChatStore.getState().startNewChat(WS, "pi");
    expect(useChatStore.getState().drafts[pendingKey]).toBe("Unrelated draft");
    expect(useChatStore.getState().composerAttachments[pendingKey]?.images).toEqual(["unrelated.png"]);
  });

  it("continues from the exact prefix if a native fork fails", async () => {
    const { tab, pendingKey } = open("claude");
    const turn = { seqHint: 3, userTextSha256: sha256Hex(rows[2].text) };
    const previous = { seqHint: 1, userTextSha256: sha256Hex(rows[0].text), tailOccurrence: 0 };
    vi.mocked(ipc.forkSession).mockRejectedValueOnce(new Error("transcript format changed"));
    await useChatStore.getState().revertTurn("claude", tab.sessionId, WS, turn, previous);
    expect(ipc.forkSession).toHaveBeenCalledWith("claude", tab.sessionId, previous, true);
    expect(ipc.restoreTurnFiles).toHaveBeenCalledWith("claude", tab.sessionId, WS, turn);
    expect(useChatStore.getState().bySession[pendingKey].continuation).toBe(buildRewindContext(rows.slice(0, 2)));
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

    await useChatStore.getState().confirmPendingRevert();

    const s = useChatStore.getState();
    // 确认框已经关闭。
    expect(s.pendingRevert).toBeNull();
    // Fork 的截断点是前一轮锚点，不是目标自己的锚点。
    expect(ipc.forkSession).toHaveBeenCalledWith("claude", SRC, FORK_ANCHOR, true);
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
      providerIds: { [target.engine]: ["session-channel"] },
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

  it.each([true, false])("待发键共享时只停止插件轮次（终态早于回执：%s）", async (early) => {
    const pendingKey = `new:${target.engine}:${WS}`;
    vi.mocked(ipc.sendMessage)
      .mockResolvedValueOnce({ runId: "user-pending-run", sessionId: null })
      .mockResolvedValueOnce({ runId: "plugin-pending-run", sessionId: null });
    useChatStore.getState().startNewChat(WS);
    await useChatStore.getState().send("用户的新聊天", []);
    const scope = { engine: target.engine, workspacePath: WS };
    await startPluginChatRun("pending-owner", { ...scope, prompt: "插件的新聊天" });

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
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(bot.promise);
    selectSelectedBot(WS, target.sessionId, { id: "builtin", name: "内置助手", source: "builtIn", avatar: { type: "emoji", value: "🤖" } });
    try {
      const start = startPluginChatRun("loading-owner", def);
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalled());
      const before = useChatStore.getState().bySession[key].messages;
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
    const stop = () => interruptPluginChatRun("retry-stop-owner", scope);
    vi.mocked(ipc.interruptSession).mockRejectedValueOnce(new Error("IPC unavailable"));
    await expect(stop()).rejects.toThrow("IPC unavailable");
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false);
    await expect(stop()).rejects.toThrow();
    expect(useChatStore.getState().streamingByKey[`new:${target.engine}:${WS}`]).toBe(true);
    await stop();
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([["retry-stop"], ["retry-stop"], ["retry-stop"]]);
  });

  it("停止已知会话期间不停止后发的用户轮次", async () => {
    await startPluginChatRun("known-stop-owner", def);
    const ack = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(ack.promise);
    const stop = interruptPluginChatRun("known-stop-owner", def);
    await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(target.sessionId));
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "replacement-user", sessionId: target.sessionId });
    await useChatStore.getState().send("停止期间发送的新消息", [], undefined, def);
    ack.resolve(true);
    await stop;
    expect(ipc.interruptSession).not.toHaveBeenCalledWith("replacement-user");
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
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
