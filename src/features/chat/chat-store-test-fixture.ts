import { vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { resetPluginBusForTests } from "@/features/plugins/runtime/events";
import { useChatStore } from "./store";
import { runRouting, untrackRun } from "./store/stream";
import { settledRuns, type EngineEventDeps } from "./store/engine-events";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    answerQuestion: vi.fn(async () => {}),
    grantRoot: vi.fn(async () => {}),
    interruptSession: vi.fn(async () => true),
    resolveEnabledBuiltInAgent: vi.fn(),
    closeIdleCodeBuddy: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    rememberSessionProvider: vi.fn(async () => {}),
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

export const WS = "/tmp/ws";

export function resetStore() {
  localStorage.clear();
  // Independent tests reuse mock run ids and session keys. A route left
  // by a prior launch is now sufficient to trigger a live-runs check.
  for (const id of runRouting.keys()) untrackRun(id);
  runRouting.clear();
  settledRuns.clear();
  resetPluginBusForTests();
  vi.mocked(ipc.sendMessage).mockClear();
  vi.mocked(ipc.interruptSession).mockClear();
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
    restoredSessionKeys: {},
    createdSessionKeys: {},
    sessionContributions: {},
    pendingRuntimeSwitch: null,
  });
}

export function engineDeps(): EngineEventDeps {
  return {
    set: (fn) => useChatStore.setState(fn),
    get: () => useChatStore.getState(),
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}
