import { conversationIpc } from "./chat-ipc-test-fixture";
import { vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { resetPluginBusForTests } from "@/features/plugins/runtime/events";
import { useChatStore } from "./store";
import { runRouting, untrackRun } from "./store/stream";
import { settledRuns, type EngineEventDeps } from "./store/engine-events";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    ...conversationIpc(),
    answerQuestion: vi.fn(async () => {}),
    grantRoot: vi.fn(async () => {}),
    previewRewindFork: vi.fn(async () => {}),
    previewTurnFiles: vi.fn(async () => ({
      available: true, incomplete: false, otherRunning: false, files: [".env"], conflicts: [],
    })),
    restoreTurnFiles: vi.fn(async () => ({ reverted: [], conflicts: [] })),
    resolveEnabledBuiltInAgent: vi.fn(),
    closeIdleCodeBuddy: vi.fn(async () => {}),
    rememberSessionProvider: vi.fn(async () => {}),
    listWorkspaces: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    liveRuns: vi.fn(async () => []),
    computerUseSetActive: vi.fn(async () => {}),
    renameSession: vi.fn(async () => {}),
    // 回显被要求分叉的那个会话（真后端就是这样返回的）。
    forkSession: vi.fn(async (_engine: string, sessionId: string) => ({
      sourceSessionId: sessionId,
      sourceEngine: "claude",
      targetSessionId: "target-session",
      atTip: false,
      keepRecords: 6,
      sourceTitle: "甲会话",
    })),
    getCliConfig: vi.fn(async () => null),
  },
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

export function engineDeps(): EngineEventDeps {
  return {
    set: (fn) => useChatStore.setState(fn),
    get: () => useChatStore.getState(),
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}
