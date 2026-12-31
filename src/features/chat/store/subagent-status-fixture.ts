import { afterEach, beforeEach, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import { AGENT_STATUS_ROLE, type Message, type SessionMeta, type SessionPage } from "@/lib/ipc";
import type { LoadHistoryPage } from "./context";
import { createSessionActions } from "./sessions";
import { EMPTY_SESSION } from "./stream";
import { createTabActions } from "./tabs";
import type { ChatStore } from "./types";

// IPC registers listeners at import time. A real jsdom socket would leave a
// reconnect timer among the status polling timers asserted below.
vi.mock("@/lib/transport", async original => ({
  ...(await original<typeof import("@/lib/transport")>()),
  listen: vi.fn(async () => () => {}),
}));

export const KEY = "omp/session-status";
export const TAB = { engine: "omp", sessionId: "session-status", workspacePath: "/tmp/workspace" };
export const META = {
  ...TAB,
  filePath: "/tmp/session-status.jsonl",
  fileSize: 0,
  fileMtimeMs: 0,
  title: "Status",
  preview: "",
  createdAt: null,
  updatedAt: null,
  messageCount: 0,
  pinned: false,
  customTitle: null,
} satisfies SessionMeta;

export function dispatch(seq = 1, names = ["Worker"], ts: string | null = null): Message {
  return {
    seq, role: "tool", text: "task · Dispatching workers", ts,
    args: { tasks: names.map((name) => ({ name, task: `Implement ${name}` })) },
  };
}

export function tool(seq: number, args: unknown, result?: unknown, ts: string | null = null): Message {
  return { seq, role: "tool", text: "hub · Waiting for workers", args, result, ts };
}

export function status(seq: number, jobs: Array<{ id: string; status: string }>, ts: string | null = null): Message {
  return { seq, role: AGENT_STATUS_ROLE, text: "", ts, result: { details: { jobs } } };
}

export function page(messages: Message[], subagentHistory: Message[] = []): SessionPage {
  return { messages, subagentHistory, nextBefore: null };
}


export function setup(messages: Message[] = [dispatch()], subagentHistory: Message[] = []) {
  const store = createStore<ChatStore>(() => ({
    archivedSessionKeys: {}, drafts: {}, composerAttachments: {},
    pendingPlanReviewsByKey: {},
    bySession: { [KEY]: { ...EMPTY_SESSION, messages, subagentHistory, nextBefore: 77 } },
    openTabs: [TAB], active: TAB, activeEngine: "omp", sessions: [], hiddenRemoteSessions: [], unseen: {}, providers: {}, models: {},
    restoredSessionKeys: { [KEY]: true }, streamingByKey: {}, retryingByKey: {},
  }) as unknown as ChatStore);
  const loadHistoryPage = vi.fn<LoadHistoryPage>(async () => page([]));
  const tabs = createTabActions({ set: store.setState, get: store.getState });
  store.subscribe(tabs.onClosedTabChange);
  const actions = createSessionActions({
    set: store.setState,
    get: store.getState,
    loadHistoryPage,
    eventTeardowns: [],
    cancelPreparing: vi.fn(),
    activateTab: tabs.activateTab,
    removeTab: tabs.removeTab,
    forgetClosedTab: tabs.forgetClosedTab,
    drainQueue: vi.fn(),
    markUnseenIfBackground: vi.fn(),
    turnSettled: vi.fn(),
  });
  store.setState(actions);
  return { store, actions, loadHistoryPage, tabs };
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  vi.restoreAllMocks();
  vi.clearAllTimers();
  vi.useRealTimers();
});
