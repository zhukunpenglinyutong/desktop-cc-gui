import { beforeEach, describe, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import { ipc, type Message, type PlanReview } from "@/lib/ipc";
import { deriveActiveMonitorItems, selectActiveMonitorStatuses } from "../active-monitor";
import { handleEngineEvents, type EngineEventDeps } from "./engine-events";
import type { ActiveSession } from "./persistence";
import { EMPTY_SESSION, type SessionState } from "./stream";
import { createTabActions } from "./tabs";
import type { ChatStore } from "./types";

function makeTab(id: string): ActiveSession {
  return { engine: "omp", sessionId: id, workspacePath: "/ws" };
}

function makeSession(chars: number): SessionState {
  const messages: Message[] = [
    {
      seq: 1,
      role: "tool",
      text: "bash",
      ts: null,
      result: "x".repeat(chars),
    },
  ];
  return { ...EMPTY_SESSION, messages };
}

function setup(tabs: ActiveSession[], bySession: Record<string, SessionState>) {
  const store = createStore<ChatStore>(() => ({
    openTabs: tabs,
    active: tabs[0] ?? null,
    activeEngine: "omp",
    workspaces: [],
    sessions: [],
    engines: [],
    bySession,
    pendingPlanReviewsByKey: {},
    streamingByKey: {},
    retryingByKey: {},
    forkingByKey: {},
    drafts: {},
    parkedPendingChats: {},
    composerAttachments: {},
    composerAttachmentMoves: [],
    unseen: {},
    providers: {},
    models: {},
    efforts: {},
    workspaceDefaultEngines: {},
    sessionContributions: {},
    selectSession: vi.fn(async () => {}),
    setAppSettings: vi.fn(),
  }) as unknown as ChatStore);

  const actions = createTabActions({
    set: store.setState,
    get: store.getState,
  });
  store.setState(actions);
  return { store, actions };
}

describe("closedTabCache eviction", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("keeps a finished Codex turn's approval visible after four more closes, until the plan settles", () => {
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined);
    const tabs = ["plan", "s1", "s2", "s3", "s4"].map((id) => ({ ...makeTab(id), engine: "codex" }));
    const { store, actions } = setup(tabs, Object.fromEntries(tabs.map((tab) => [`codex/${tab.sessionId}`, makeSession(10)])));
    const record: PlanReview = {
      planId: "p-1", revision: 2, status: "awaiting_review", engine: "codex", sessionId: "plan", workspacePath: "/ws",
      runId: "plan-run", title: "Review design", content: "# Design", contentHash: "hash", complete: true,
      reviewKind: "next_turn", nativePlanId: "item-1", execPermission: "auto", execution: "not_started",
      decisionIntentAt: null, appliedAt: null, createdAt: 1, updatedAt: 1, supersededBy: null,
    };
    const deps: EngineEventDeps = {
      set: store.setState,
      get: store.getState,
      drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(),
      upsertSessionMeta: vi.fn(),
    };
    const event = { runId: "plan-run", sessionId: "plan", engine: "codex" };
    handleEngineEvents([
      { ...event, seq: 1, kind: "done", data: { usage: null } },
      { ...event, seq: 2, kind: "plan_review", data: record },
    ], deps);

    for (const tab of tabs) {
      actions.closeTab(tab.engine, tab.sessionId, tab.workspacePath);
      expect(selectActiveMonitorStatuses(store.getState())).toEqual({ "codex/plan": "plan" });
    }
    const state = store.getState();
    expect(state.openTabs).toEqual([]);
    expect(state.bySession["codex/plan"]).toBeUndefined();
    expect(deriveActiveMonitorItems(state, selectActiveMonitorStatuses(state))).toMatchObject([
      { key: "codex/plan", status: "plan", workspaceName: "ws" },
    ]);

    handleEngineEvents([
      { ...event, seq: 3, kind: "plan_review_settled", data: { planId: "p-1", revision: 1, status: "expired" } },
    ], deps);
    expect(selectActiveMonitorStatuses(store.getState())).toEqual({ "codex/plan": "plan" });
    handleEngineEvents([
      { ...event, seq: 4, kind: "plan_review_settled", data: { planId: "p-1", revision: 2, status: "expired" } },
    ], deps);
    expect(selectActiveMonitorStatuses(store.getState())).toEqual({});
    expect(store.getState().bySession["codex/plan"]).toBeUndefined();
  });

  it("evicts oversized closed sessions beyond the byte budget even below count limit", () => {
    const tabs = [makeTab("s1"), makeTab("s2"), makeTab("s3")];
    const bySession: Record<string, SessionState> = {
      "omp/s1": makeSession(5_000_000),
      "omp/s2": makeSession(5_000_000),
      "omp/s3": makeSession(1_000),
    };
    const { store, actions } = setup(tabs, bySession);

    actions.closeTab("omp", "s1", "/ws");
    expect(store.getState().bySession["omp/s1"]).toBeDefined();

    // Closing s2 pushes cached closed sessions over 8M chars -> oldest (s1) evicted
    actions.closeTab("omp", "s2", "/ws");
    expect(store.getState().bySession["omp/s1"]).toBeUndefined();
    expect(store.getState().bySession["omp/s2"]).toBeDefined();
  });

  it("keeps streaming closed tabs out of byte eviction", () => {
    const tabs = [makeTab("s1"), makeTab("s2"), makeTab("s3"), makeTab("s4")];
    const bySession: Record<string, SessionState> = {
      "omp/s1": makeSession(5_000_000),
      "omp/s2": makeSession(2_000_000),
      "omp/s3": makeSession(2_000_000),
      "omp/s4": makeSession(1_000),
    };
    const { store, actions } = setup(tabs, bySession);
    store.setState({ streamingByKey: { "omp/s1": true } });

    actions.closeTab("omp", "s1", "/ws");
    actions.closeTab("omp", "s2", "/ws");
    expect(store.getState().bySession["omp/s1"]).toBeDefined();
    expect(store.getState().bySession["omp/s2"]).toBeDefined();

    // Closing s3 (2M) pushes total past 8M -> skips streaming s1 and evicts s2
    actions.closeTab("omp", "s3", "/ws");
    expect(store.getState().bySession["omp/s1"]).toBeDefined();
    expect(store.getState().bySession["omp/s2"]).toBeUndefined();
    expect(store.getState().bySession["omp/s3"]).toBeDefined();
  });
});

describe("OMP ACP daemon prewarm and close lifecycle", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.restoreAllMocks();
  });

  it("prewarms on new OMP chat, session switch, and closes session on tab close", () => {
    const prewarm = vi.spyOn(ipc, "prewarmOmpSession").mockResolvedValue(undefined);
    const closeOmp = vi.spyOn(ipc, "closeOmpSession").mockResolvedValue(undefined);
    const tabs = [makeTab("s1"), makeTab("s2")];
    const { actions } = setup(tabs, {});

    actions.focusTab("omp", "s2", "/ws");
    expect(prewarm).toHaveBeenCalledWith(
      expect.objectContaining({ workspacePath: "/ws", sessionId: "s2" }),
    );

    prewarm.mockClear();
    actions.startNewChat("/ws", "omp");
    expect(prewarm).toHaveBeenCalledWith(
      expect.objectContaining({ workspacePath: "/ws", sessionId: null }),
    );

    actions.closeTab("omp", "s1", "/ws");
    expect(closeOmp).toHaveBeenCalledWith("s1");
  });
});

describe("closing an unsent native rewind draft", () => {
  it("clears composer text and images but retains the native branch history", () => {
    const tab = { engine: "claude", sessionId: "native-rewind", workspacePath: "/ws" };
    const key = "claude/native-rewind";
    const history = [{ seq: 1, role: "user" as const, text: "persisted prefix", ts: null }];
    const { store, actions } = setup([tab], { [key]: {
      ...EMPTY_SESSION, messages: history, rewindAttachments: true, continuation: "private edit context",
    } });
    store.setState({
      drafts: { [key]: "unsent edit" },
      composerAttachments: { [key]: { images: ["image://draft"], previews: {}, error: null } },
    });
    actions.closeTab(tab.engine, tab.sessionId, tab.workspacePath);
    expect(store.getState().drafts[key]).toBeUndefined();
    expect(store.getState().composerAttachments[key]).toBeUndefined();
    expect(store.getState().bySession[key].messages).toEqual(history);
    expect(store.getState().bySession[key].continuation).toBeUndefined();
    expect(store.getState().bySession[key].rewindAttachments).toBeUndefined();
    actions.focusTab(tab.engine, tab.sessionId, tab.workspacePath);
    expect(store.getState().bySession[key].messages).toEqual(history);
    expect(store.getState().drafts[key]).toBeUndefined();
    expect(store.getState().composerAttachments[key]).toBeUndefined();
  });

  it("preserves a streaming native branch's current composer when its tab closes", () => {
    const tab = { engine: "claude", sessionId: "streaming-rewind", workspacePath: "/ws" };
    const key = "claude/streaming-rewind";
    const { store, actions } = setup([tab], { [key]: { ...EMPTY_SESSION, rewindAttachments: true, streaming: true } });
    const attachments = { images: ["image://next"], previews: {}, error: null };
    store.setState({ drafts: { [key]: "next prompt" }, composerAttachments: { [key]: attachments }, streamingByKey: { [key]: true } });
    actions.closeTab(tab.engine, tab.sessionId, tab.workspacePath);
    expect(store.getState().drafts[key]).toBe("next prompt");
    expect(store.getState().composerAttachments[key]).toBe(attachments);
  });
});
