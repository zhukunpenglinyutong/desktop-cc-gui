import { beforeEach, describe, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import { getSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { ipc, type Message, type PlanReview } from "@/lib/ipc";
import { deriveActiveMonitorItems, selectActiveMonitorStatuses } from "../active-monitor";
import { handleEngineEvents, type EngineEventDeps } from "./engine-events";
import type { ActiveSession } from "./persistence";
import { EMPTY_SESSION, type SessionState } from "./stream";
import { dropComposerState, NO_ATTACHMENT_MOVES, resolveAttachmentKey } from "./attachments";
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
    composerAttachmentMoves: NO_ATTACHMENT_MOVES,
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
  store.subscribe(actions.onClosedTabChange);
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

  it("includes delegation history in the budget, preserving pending input and actionable cards", () => {
    const question: Message = {
      seq: 2, role: "question", text: "choose", ts: null,
      question: { status: "pending", runId: "q", requestId: "1", questions: [] },
    };
    const queue = [{ id: "next", text: "next", images: ["image"], queuedAt: 0 }];
    const historySource = { workspacePath: "/ws", remote: true, remotePath: "/remote/s1.jsonl" };
    const session = {
      ...makeSession(1), subagentHistory: makeSession(8_000_000).messages,
      interrupted: true, queue, requestedModel: "model", historySource,
    };
    session.messages.push(question);
    const { store, actions } = setup([makeTab("s1")], { "omp/s1": session });
    actions.closeTab("omp", "s1", "/ws");
    expect(store.getState().bySession["omp/s1"]).toMatchObject({
      historyEvicted: true, historySource, messages: [question], subagentHistory: [],
      queue, interrupted: true, requestedModel: "model",
    });
  });

  it("keeps an unsent queue even without any pending cards", () => {
    const queue = [{ id: "1", text: "draft", images: [], queuedAt: 0 }];
    const { store, actions } = setup([makeTab("s1")], { "omp/s1": { ...makeSession(8_000_000), queue } });
    actions.closeTab("omp", "s1", "/ws");
    expect(store.getState().bySession["omp/s1"]).toMatchObject({ historyEvicted: true, messages: [], queue });
  });

  it("keeps shared native history until the last workspace tab closes", () => {
    const session = makeSession(8_000_000);
    const { store, actions } = setup([makeTab("s1"), { ...makeTab("s1"), workspacePath: "/other" }],
      { "omp/s1": session });
    const cancel = vi.fn();
    store.setState({ cancelSubagentStatusRefresh: cancel });
    actions.closeTab("omp", "s1", "/other");
    expect(store.getState().bySession["omp/s1"]).toBe(session);
    expect(cancel).not.toHaveBeenCalled();
    actions.closeTab("omp", "s1", "/ws");
    expect(store.getState().bySession["omp/s1"]).toBeUndefined();
    expect(cancel).toHaveBeenCalledExactlyOnceWith("omp/s1");
  });

  it("counts closed histories even when an engine refresh has already retired their attachments", () => {
    const tabs = ["a", "b", "c", "d", "e"].map(makeTab);
    const { store, actions } = setup(tabs, Object.fromEntries(tabs.map((tab) =>
      [`omp/${tab.sessionId}`, makeSession(10)])));
    actions.closeTab("omp", "a", "/ws");
    store.setState((s) => ({ ...dropComposerState(s, ["omp/a"]), archivedSessionKeys: { "omp/a": true } }));
    for (const tab of tabs.slice(1)) actions.closeTab("omp", tab.sessionId, "/ws");
    expect(Object.keys(store.getState().bySession)).toEqual(["omp/b", "omp/c", "omp/d", "omp/e"]);
  });

  it("does not re-price growing messages per delta and rechecks the count once all turns settle", async () => {
    const tabs = Array.from({ length: 6 }, (_, i) => makeTab(String(i)));
    const bySession = Object.fromEntries(tabs.map(({ sessionId }) =>
      ["omp/" + sessionId, { ...makeSession(10), streaming: true }]));
    const { store, actions } = setup(tabs, bySession);
    for (const tab of tabs) actions.closeTab(tab.engine, tab.sessionId, tab.workspacePath);
    expect(Object.keys(store.getState().bySession)).toHaveLength(6);
    const toJSON = vi.fn(() => "argument");
    for (let i = 0; i < 10; i++) {
      const messages = [{ ...bySession["omp/5"].messages[0], args: { toJSON }, text: String(i) }];
      store.setState({ bySession: { ...bySession, "omp/5": { ...bySession["omp/5"], messages } } });
      await Promise.resolve();
    }
    expect(toJSON).not.toHaveBeenCalled();
    for (const key of Object.keys(bySession).reverse()) {
      store.setState(s => ({ bySession: { ...s.bySession, [key]: { ...s.bySession[key], streaming: false } } }));
    }
    await Promise.resolve();
    expect(Object.keys(store.getState().bySession)).toEqual(["omp/2", "omp/3", "omp/4", "omp/5"]);
    expect(toJSON).toHaveBeenCalledTimes(1);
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
    const { actions } = setup(tabs, {
      "omp/s2": { ...EMPTY_SESSION, requestedModel: "relay/model", activeModel: "renamed-code" },
    });

    actions.focusTab("omp", "s2", "/ws");
    expect(prewarm).toHaveBeenCalledWith(
      expect.objectContaining({ workspacePath: "/ws", sessionId: "s2", model: "relay/model" }),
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
  it("bounds seven replacements like ordinary closes and reopens a clean native branch", () => {
    const branch = (n: number) => ({ ...makeTab("branch-" + n), engine: "codex" });
    const key = (n: number) => "codex/branch-" + n;
    const { store, actions } = setup([branch(0)], { [key(0)]: makeSession(10) });
    for (let n = 1; n <= 7; n++) {
      const source = branch(n - 1);
      const target = branch(n);
      const seq = store.getState().composerAttachmentMoves.seq;
      if (n > 1) {
        selectSelectedBot("/ws", source.sessionId, { id: "edit", name: "Edit", avatar: { type: "emoji", value: "E" } }, "codex");
      }
      const replaced = actions.replaceTab(source, target, (s) => ({
        bySession: { ...s.bySession, [key(n)]: { ...makeSession(10), rewindAttachments: true } },
        drafts: { ...s.drafts, [key(n)]: "edit " + n },
        composerAttachments: { ...s.composerAttachments, [key(n)]: { images: ["old.png"], previews: {}, error: null } },
      }));
      expect(replaced).toBe(true);
      const state = store.getState();
      expect(state.active).toBe(target);
      expect(state.openTabs).toEqual([target]);
      expect(Object.keys(state.drafts)).toEqual([key(n)]);
      expect(Object.keys(state.composerAttachments)).toEqual([key(n)]);
      if (n > 1) {
        expect(getSelectedBot("/ws", source.sessionId, "codex")).toBeNull();
        expect(resolveAttachmentKey(state.composerAttachmentMoves, key(n - 1), seq)).toBeNull();
      }
    }
    const state = store.getState();
    const closed = Object.keys(state.bySession).filter((k) => k !== key(7));
    expect(closed).toEqual([key(3), key(4), key(5), key(6)]);
    expect(closed.every((k) => state.bySession[k].messages.length === 1)).toBe(true);
    vi.mocked(state.selectSession).mockImplementation(async (engine, sessionId, workspacePath) => {
      const tab = { engine, sessionId, workspacePath };
      store.setState((s) => ({ active: tab, openTabs: [...s.openTabs, tab] }));
    });
    actions.focusTab("codex", "branch-6", "/ws");
    expect(store.getState().active).toEqual(branch(6));
    expect(store.getState().bySession[key(6)].rewindAttachments).toBeUndefined();
    expect(store.getState().drafts[key(6)]).toBeUndefined();
    expect(store.getState().composerAttachments[key(6)]).toBeUndefined();
  });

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

describe("closing a pending chat with an attachment upload in flight", () => {
  it("retires the reusable draft key so a late paste cannot attach to its replacement", () => {
    const tab = { engine: "claude", sessionId: null, workspacePath: "/ws" };
    const key = "new:claude:/ws";
    const { store, actions } = setup([tab], {});
    const attachments = { images: ["image://saved"], previews: {}, error: null };
    store.setState({ drafts: { [key]: "edit draft" }, composerAttachments: { [key]: attachments } });
    const uploadStartedAt = store.getState().composerAttachmentMoves.seq;
    actions.closeTab(tab.engine, tab.sessionId, tab.workspacePath);

    expect(store.getState().composerAttachmentMoves.log.at(-1)).toEqual({
      removed: new Set([key]),
      workspace: undefined,
      seq: 1,
    });
    actions.startNewChat(tab.workspacePath, tab.engine);
    expect(store.getState().drafts[key]).toBe("edit draft");
    expect(store.getState().composerAttachments[key]).toBe(attachments);
    expect(resolveAttachmentKey(store.getState().composerAttachmentMoves, key, uploadStartedAt)).toBeNull();
  });
});
