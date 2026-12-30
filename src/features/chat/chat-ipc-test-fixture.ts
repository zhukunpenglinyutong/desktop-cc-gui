import { vi } from "vitest";
import type { EngineInfo } from "@/lib/ipc";

// Import this fixture before the store. Suites that drive the real listener
// (queue drain, reference delivery) register their own events instead.
// No store import here: some tests must seed storage before loading it.
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

// Return fresh mocks per suite, exposing only the commands used by that
// fixture. An unexpected call must still fail rather than quietly succeed.
export function historyIpc() {
  return {
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    rescanSessions: vi.fn(async () => {}),
  };
}

export function sendIpc() {
  return {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    bindSessionProviderIfAbsent: vi.fn(async () => true),
    rememberSessionProvider: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
  };
}

export function conversationIpc() {
  return {
    ...sendIpc(),
    interruptSession: vi.fn(async () => true),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
    archiveSession: vi.fn(async () => {}),
    restoreSession: vi.fn(async () => {}),
    loadRemoteSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    deleteSession: vi.fn(async () => {}),
    deleteRemoteSession: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
  };
}

// Draft fixtures intentionally use a legacy page without subagentHistory.
// Resolve the run id on send, after beforeEach has assigned it.
export function draftIpc(runId = () => "r") {
  return {
    sendMessage: vi.fn(async () => ({ runId: runId(), sessionId: null })),
    interruptSession: vi.fn(async () => true),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
  };
}

export function computerUseIpc() {
  return {
    ...sendIpc(),
    interruptSession: vi.fn(async () => true),
    computerUseSetActive: vi.fn(async () => {}),
    listSessions: vi.fn(async () => []),
    rescanSessions: vi.fn(async () => {}),
    refreshSessionUsage: vi.fn(async () => null),
  };
}

export function engine(id: string, supportsComputerUse: boolean): EngineInfo {
  return { id, available: true, enabled: true, supportsImages: true, supportsComputerUse, permissions: ["auto"] };
}
