import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import { ipc, type Message, type SessionPage } from "@/lib/ipc";
import { listenEngineEvents } from "@/lib/events";
import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { resetPluginBusForTests } from "@/features/plugins/runtime/events";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { deriveAgentTaskSteps } from "./components/agent-task-steps";
import { statusRowDispatches } from "./components/agent-task-steps/history";
import { useChatStore } from "./store";
import type { LoadHistoryPage } from "./store/context";
import {
  handleEngineEvents,
  interruptingRunTerminals,
  rejectedStopRuns,
  settledRuns,
  type EngineEventDeps,
} from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { createSessionActions } from "./store/sessions";
import { EMPTY_SESSION, routeRun, runRouting, untrackRun } from "./store/stream";
import { createTabActions } from "./store/tabs";
import type { ChatStore } from "./store/types";

vi.mock("@/lib/ipc", () => ({
  AGENT_STATUS_ROLE: "__agent_status__",
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    interruptSession: vi.fn(async () => true),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    listWorkspaces: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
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

function engineDeps(drainQueue: (key: string) => void = () => {}): EngineEventDeps {
  return {
    set: (fn) => useChatStore.setState(fn),
    get: () => useChatStore.getState(),
    drainQueue,
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}

describe("Item 3: rejected Stop keeps the queued message parked", () => {
  beforeEach(() => {
    localStorage.clear();
    for (const id of runRouting.keys()) untrackRun(id);
    runRouting.clear();
    settledRuns.clear();
    rejectedStopRuns.clear();
    interruptingRunTerminals.clear();
    resetPluginBusForTests();
    vi.clearAllMocks();
    vi.mocked(ipc.interruptSession).mockResolvedValue(true);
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
  });

  async function prepareRun(sessionId: string, runId: string) {
    const tab = { engine: "claude", sessionId, workspacePath: WS };
    const key = sessionKey(tab.engine, sessionId, WS);
    useChatStore.setState({ active: tab, openTabs: [tab], activeEngine: tab.engine });
    const started: string[] = [];
    const finished: Array<{ turnId: string; status: string }> = [];
    const dispose = registerTurnHooks(`test.${sessionId}`, {
      onTurnStarted: (event) => { started.push(event.turnId); },
      afterTurn: (event) => { finished.push({ turnId: event.turnId, status: event.status }); },
    });
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId });
    await useChatStore.getState().send("message 1", []);
    useChatStore.setState((state) => ({
      bySession: {
        ...state.bySession,
        [key]: {
          ...state.bySession[key],
          queue: [{ id: "q-2", text: "queued message 2", images: [], queuedAt: 1 }],
        },
      },
    }));
    return { tab, key, runId, started, finished, dispose };
  }

  it("parks through a resumed turn and only continues on an explicit queue send", async () => {
    const { tab, key, runId, finished, dispose } = await prepareRun("resume-stop", "parked-run");
    try {
      vi.mocked(ipc.interruptSession).mockResolvedValue(false);
      expect(await useChatStore.getState().interrupt(tab)).toBe(false);
      const drain = vi.fn();
      const base = { ...tab, runId };
      handleEngineEvents([
        { ...base, seq: 1, kind: "done", data: {} },
        { ...base, seq: 2, kind: "turn_resumed", data: null },
        { ...base, seq: 3, kind: "delta", data: "**中文🧪**" },
        { ...base, seq: 4, kind: "done", data: {} },
      ], engineDeps(drain));
      await Promise.resolve();
      expect(drain).not.toHaveBeenCalled();
      expect(finished).toHaveLength(1);
      expect(useChatStore.getState().bySession[key]).toMatchObject({
        queuePaused: true, streaming: false, interrupted: false, queue: [{ id: "q-2" }],
      });
      expect(await useChatStore.getState().sendQueuedNow("q-2", key)).toBe(true);
      expect(useChatStore.getState().bySession[key].queuePaused).toBeFalsy();
    } finally { dispose(); }
  });

  it.each(["false", "throw"])("keeps a refused Stop (%s) parked through eviction and resumption", async failure => {
    const get = useChatStore.getState;
    await get().init();
    const emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
    const { tab, key, runId, dispose } = await prepareRun("evict-" + failure, "evicted-run-" + failure);
    const queued = get().bySession[key].queue[0];
    try {
      if (failure === "throw") {
        vi.mocked(ipc.interruptSession).mockRejectedValue(new Error("IPC failed"));
        await expect(get().interrupt(tab)).rejects.toThrow("IPC failed");
      } else {
        vi.mocked(ipc.interruptSession).mockResolvedValue(false);
        expect(await get().interrupt(tab)).toBe(false);
      }
      const base = { ...tab, runId };
      emit([{ ...base, seq: 1, kind: "done", data: { awaitingFollowup: true } }]);
      expect(get().bySession[key]).toMatchObject({ queuePaused: true, interrupted: false, streaming: false });
      // A transport warning is independent of a refusal. Exercise the pause
      // on its own as well as retention of a separate delivery warning.
      const uncertain = failure === "throw";
      if (uncertain) useChatStore.setState(s => ({
        bySession: { ...s.bySession, [key]: { ...s.bySession[key], deliveryUncertain: true } },
      }));
      get().closeTab(tab.engine, tab.sessionId, WS);
      for (let i = 0; i < 4; i++) {
        const other = `other-${failure}-${i}`;
        await get().selectSession(tab.engine, other, WS);
        get().closeTab(tab.engine, other, WS);
      }
      expect(get().bySession[key].historyEvicted).toBe(true);
      await get().selectSession(tab.engine, tab.sessionId, WS);
      emit([
        { ...base, seq: 2, kind: "turn_resumed", data: null },
        { ...base, seq: 3, kind: "delta", data: "续答" },
        { ...base, seq: 4, kind: "done", data: {} },
      ]);
      await Promise.resolve();
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(get().bySession[key]).toMatchObject({
        queuePaused: true, deliveryUncertain: uncertain, streaming: false, interrupted: false, queue: [queued],
      });
      expect(get().bySession[key].queue[0]).toBe(queued);
      expect(await get().sendQueuedNow(queued.id, key)).toBe(true);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
        prompt: queued.text, sessionId: tab.sessionId,
      }));
      expect(get().bySession[key]).toMatchObject({ queue: [], queuePaused: false, deliveryUncertain: false });
    } finally { dispose(); }
  });

  it.each(["done", "error"] as const)("replays ordered content and one %s after both interrupts reject", async kind => {
    const { tab, key, runId, finished, dispose } = await prepareRun("buffer-" + kind, "buffer-run-" + kind);
    const ack = Promise.withResolvers<boolean>();
    try {
      vi.mocked(ipc.interruptSession).mockReturnValue(ack.promise);
      const stop = useChatStore.getState().interrupt(tab);
      const base = { ...tab, runId };
      const terminal = { ...base, seq: 7, kind, data: kind === "error" ? "provider failed" : {} };
      handleEngineEvents([
        { ...base, seq: 1, kind: "message", data: { role: "tool", text: "Agent", toolCallId: "a" } },
        { ...base, seq: 2, kind: "delta", data: "**中" },
        { ...base, seq: 3, kind: "message", data: { role: AGENT_STATUS_ROLE, result: {
          claudeTask: { id: "t", tool_use_id: "a", status: "running" },
        } } },
        { ...base, seq: 4, kind: "message", data: { role: "tool_result", text: "Agent",
          toolCallId: "a", patch: true, result: { isError: true } } },
        { ...base, seq: 5, kind: "delta", data: "文🧪**" },
        terminal, terminal,
      ], engineDeps());
      expect(useChatStore.getState().bySession[key].messages).toHaveLength(1);
      ack.resolve(false);
      expect(await stop).toBe(false);
      await Promise.resolve();
      const session = useChatStore.getState().bySession[key];
      expect(session.messages.filter(m => m.role === "assistant").map(m => m.text)).toEqual(["**中文🧪**"]);
      const tool = session.messages.find(m => m.toolCallId === "a");
      const reports = session.messages.filter(m => m.role === AGENT_STATUS_ROLE);
      expect(reports).toHaveLength(1);
      expect(tool?.result).toEqual({ isError: true });
      expect(tool!.receiptOrder).toBeGreaterThan(reports[0].receiptOrder!);
      expect(session).toMatchObject({ streaming: false, queuePaused: true, interrupted: false,
        error: kind === "error" ? "provider failed" : null });
      expect(finished.map(turn => turn.status)).toEqual([kind === "error" ? "failed" : "completed"]);
      expect(ipc.rescanSessions).toHaveBeenCalledOnce();
      expect(ipc.sendMessage).toHaveBeenCalledOnce();
    } finally { ack.resolve(false); dispose(); }
  });

  it.each([true, false])("keeps the reader's task exit while Stop is pending (accepted: %s)", async accepted => {
    const { tab, key, runId, finished, dispose } = await prepareRun("exit-" + accepted, "exit-" + accepted);
    const ack = Promise.withResolvers<boolean>();
    try {
      const base = { ...tab, runId };
      handleEngineEvents([{ ...base, seq: 1, kind: "delta", data: "**中文" }], engineDeps());
      vi.mocked(ipc.interruptSession).mockReturnValue(ack.promise);
      const stop = useChatStore.getState().interrupt(tab);
      const task = { id: "t", run_id: "r", tool_use_id: "a", status: accepted ? "stopped" : "failed" };
      handleEngineEvents([
        { ...base, seq: 2, kind: "delta", data: "🧪**" },
        { ...base, seq: 3, kind: "message", data: { role: AGENT_STATUS_ROLE, result: { claudeTask: task } } },
        { ...base, seq: 4, kind: "done", data: {} },
      ], engineDeps());
      ack.resolve(accepted);
      expect(await stop).toBe(accepted);
      await Promise.resolve();
      const { messages, streaming } = useChatStore.getState().bySession[key];
      expect(streaming).toBe(false);
      expect(messages.filter(m => m.role === AGENT_STATUS_ROLE).map(m => m.result)).toEqual([{ claudeTask: task }]);
      if (!accepted) expect(messages.filter(m => m.role === "assistant").map(m => m.text)).toEqual(["**中文🧪**"]);
      expect(finished.map(t => t.status)).toEqual([accepted ? "cancelled" : "completed"]);
    } finally { ack.resolve(accepted); dispose(); }
  });

  it("stays live when only one of two rejected runs has finished", async () => {
    const { tab, key, runId, dispose } = await prepareRun("multi-live", "first-refused");
    try {
      routeRun("second-refused", key);
      vi.mocked(ipc.interruptSession).mockResolvedValue(false);
      expect(await useChatStore.getState().interrupt(tab)).toBe(false);
      const base = { ...tab, seq: 1, kind: "done" as const, data: {} };
      handleEngineEvents([{ ...base, runId }], engineDeps());
      expect(useChatStore.getState().bySession[key].streaming).toBe(true);
      expect(useChatStore.getState().streamingByKey[key]).toBe(true);
      handleEngineEvents([{ ...base, runId: "second-refused" }], engineDeps());
      expect(useChatStore.getState().bySession[key]).toMatchObject({ streaming: false, queuePaused: true });
      expect(runRouting.size).toBe(0);
    } finally { dispose(); }
  });

  it("isolates a rejected run's delayed error after a manual replacement", async () => {
    const { tab, key, runId, started, finished, dispose } = await prepareRun("late-error", "prior-error");
    try {
      vi.mocked(ipc.interruptSession).mockResolvedValue(false);
      await useChatStore.getState().interrupt(tab);
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "current", sessionId: tab.sessionId });
      await useChatStore.getState().send("continue", []);
      handleEngineEvents([{ ...tab, runId, seq: 1, kind: "error", data: "late failure" }], engineDeps());
      await Promise.resolve();
      expect(finished).toEqual([{ turnId: started[0], status: "failed" }]);
      expect(runRouting.has(runId)).toBe(false);
      expect(useChatStore.getState().bySession[key]).toMatchObject({
        streaming: true, queuePaused: false, error: null,
      });
      handleEngineEvents([{ ...tab, runId: "current", seq: 1, kind: "done", data: {} }], engineDeps());
      await Promise.resolve();
      expect(finished[1]).toEqual({ turnId: started[1], status: "completed" });
    } finally { dispose(); }
  });

  it("does not treat a session ACK as confirmation for a rejected sibling run", async () => {
    const { tab, key, runId, finished, dispose } = await prepareRun("multi", "accepted");
    try {
      routeRun("refused", key);
      vi.mocked(ipc.interruptSession).mockImplementation(async id => id !== "refused");
      expect(await useChatStore.getState().interrupt(tab)).toBe(false);
      expect(runRouting.has(runId)).toBe(false);
      expect(runRouting.get("refused")).toBe(key);
      expect(useChatStore.getState().bySession[key]).toMatchObject({ streaming: true, queuePaused: true });
      expect(finished.map(turn => turn.status)).toEqual(["cancelled"]);
      vi.mocked(ipc.interruptSession).mockResolvedValue(true);
      expect(await useChatStore.getState().interrupt(tab)).toBe(true);
      expect(runRouting.has("refused")).toBe(false);
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
    } finally { dispose(); }
  });

  it.each([true, false])("replays a replacement prefix after the old terminal (Stop resolves first: %s)", async stopFirst => {
    const { tab, key, runId, started, finished, dispose } = await prepareRun("early-" + stopFirst, "reused-" + stopFirst);
    useChatStore.setState(s => ({ bySession: { [key]: { ...s.bySession[key], queue: [] } } }));
    const stopAck = Promise.withResolvers<boolean>();
    const sendAck = Promise.withResolvers<{ runId: string; sessionId: string }>();
    try {
      vi.mocked(ipc.interruptSession).mockReturnValue(stopAck.promise);
      const stopping = useChatStore.getState().interrupt(tab);
      const base = { ...tab, runId };
      handleEngineEvents([{ ...base, seq: 1, kind: "done", data: {} }], engineDeps());
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(sendAck.promise);
      const sending = useChatStore.getState().send("replacement", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
      handleEngineEvents([
        { ...base, seq: 1, kind: "delta", data: "new 🧪" },
        { ...base, seq: 2, kind: "done", data: {} },
      ], engineDeps());
      if (stopFirst) {
        stopAck.resolve(false);
        await stopping;
      }
      sendAck.resolve({ runId, sessionId: tab.sessionId });
      await sending;
      stopAck.resolve(false);
      expect(await stopping).toBe(false);
      await Promise.resolve();
      const session = useChatStore.getState().bySession[key];
      expect(session.messages.filter(m => m.role === "assistant").map(m => m.text)).toEqual(["new 🧪"]);
      expect(session.streaming).toBe(false);
      expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
      expect(runRouting.has(runId)).toBe(false);
      expect(finished).toHaveLength(2);
      expect(finished).toEqual(expect.arrayContaining(started.map(turnId => ({ turnId, status: "completed" }))));
    } finally { stopAck.resolve(false); dispose(); }
  });

  it.each([true, false])("isolates a late Stop ACK (%s) after a new owner binds the same id", async accepted => {
    const { tab, key, runId, started, finished, dispose } = await prepareRun("late-stop-" + accepted, "rebound-" + accepted);
    const ack = Promise.withResolvers<boolean>();
    try {
      vi.mocked(ipc.interruptSession).mockReturnValue(ack.promise);
      const stop = useChatStore.getState().interrupt(tab);
      const base = { ...tab, runId };
      handleEngineEvents([{ ...base, seq: 1, kind: "error", data: "old error" }], engineDeps());
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: tab.sessionId });
      expect(await useChatStore.getState().send("replacement", [])).toBe(true);
      ack.resolve(accepted);
      expect(await stop).toBe(accepted);
      await Promise.resolve();
      expect(runRouting.get(runId)).toBe(key);
      expect(useChatStore.getState().bySession[key]).toMatchObject({ streaming: true, error: null });
      expect(finished).toEqual([{ turnId: started[0], status: accepted ? "cancelled" : "failed" }]);
      expect(rejectedStopRuns.has(runId)).toBe(false);
      handleEngineEvents([{ ...base, seq: 2, kind: "done", data: {} }], engineDeps());
      await Promise.resolve();
      expect(finished[1]).toEqual({ turnId: started[1], status: "completed" });
      expect(finished).toHaveLength(2);
    } finally { ack.resolve(accepted); dispose(); }
  });

  it("keeps message 2 queued and reports one completion when session Stop is rejected before done", async () => {
    const { tab, key, runId, started, finished, dispose } = await prepareRun("stop-before-done", "run-before-done");
    try {
      vi.mocked(ipc.interruptSession).mockResolvedValue(false);
      await expect(useChatStore.getState().interrupt(tab)).resolves.toBe(false);

      const drainQueue = vi.fn();
      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 1,
        kind: "done", data: { usage: null },
      }], engineDeps(drainQueue));
      await Promise.resolve();

      expect(drainQueue).not.toHaveBeenCalled();
      expect(useChatStore.getState().bySession[key].queue.map((item) => item.id)).toEqual(["q-2"]);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(finished).toEqual([{ turnId: started[0], status: "completed" }]);
      expect(finished).toHaveLength(1);
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
      expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
      expect(runRouting.has(runId)).toBe(false);
      expect(rejectedStopRuns.has(runId)).toBe(false);
    } finally {
      dispose();
    }
  });

  it("keeps message 2 queued and reports one completion when done lands while session Stop is pending", async () => {
    const { tab, key, runId, started, finished, dispose } = await prepareRun("stop-after-done", "run-after-done");
    try {
      const ack = Promise.withResolvers<boolean>();
      vi.mocked(ipc.interruptSession).mockReturnValue(ack.promise);
      const stopping = useChatStore.getState().interrupt(tab);
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(runId));

      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 1,
        kind: "done", data: { usage: null },
      }], engineDeps());
      await Promise.resolve();
      expect(finished).toEqual([]);

      ack.resolve(false);
      await expect(stopping).resolves.toBe(false);
      await Promise.resolve();

      expect(useChatStore.getState().bySession[key].queue.map((item) => item.id)).toEqual(["q-2"]);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(finished).toEqual([{ turnId: started[0], status: "completed" }]);
      expect(finished).toHaveLength(1);
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
      expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
      expect(runRouting.has(runId)).toBe(false);
      expect(rejectedStopRuns.has(runId)).toBe(false);
    } finally {
      dispose();
    }
  });

  it("keeps message 2 queued and replays one error when error lands while session Stop is pending", async () => {
    const { tab, key, runId, started, finished, dispose } = await prepareRun("stop-after-error", "run-after-error");
    try {
      const ack = Promise.withResolvers<boolean>();
      vi.mocked(ipc.interruptSession).mockReturnValue(ack.promise);
      const stopping = useChatStore.getState().interrupt(tab);
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(runId));

      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 1,
        kind: "error", data: "provider failed",
      }], engineDeps());
      await Promise.resolve();

      expect(interruptingRunTerminals.get(runId)?.events).toHaveLength(1);
      expect(finished).toEqual([]);
      expect(useChatStore.getState().bySession[key].error).toBeNull();
      expect(useChatStore.getState().bySession[key].streaming).toBe(true);
      expect(useChatStore.getState().bySession[key].queue.map((item) => item.id)).toEqual(["q-2"]);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);

      ack.resolve(false);
      await expect(stopping).resolves.toBe(false);
      await Promise.resolve();

      expect(interruptingRunTerminals.has(runId)).toBe(false);
      expect(useChatStore.getState().bySession[key].queue.map((item) => item.id)).toEqual(["q-2"]);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
      expect(useChatStore.getState().bySession[key].error).toBe("provider failed");
      expect(ipc.rescanSessions).toHaveBeenCalledTimes(1);
      expect(finished).toEqual([{ turnId: started[0], status: "failed" }]);
      expect(finished).toHaveLength(1);
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
      expect(useChatStore.getState().streamingByKey[key]).toBeFalsy();
      expect(runRouting.has(runId)).toBe(false);
      expect(rejectedStopRuns.has(runId)).toBe(false);
    } finally {
      dispose();
    }
  });

  it("clears rejected-stop intent when a later turn reuses the run id", async () => {
    const { tab, key, runId, started, finished, dispose } = await prepareRun("reuse-run-id", "run-reuse");
    try {
      vi.mocked(ipc.interruptSession).mockResolvedValue(false);
      await expect(useChatStore.getState().interrupt(tab)).resolves.toBe(false);
      expect(rejectedStopRuns.has(runId)).toBe(true);

      // The backend reuses the old run id for a new turn.
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: tab.sessionId });
      await useChatStore.getState().send("message 2", []);
      expect(rejectedStopRuns.has(runId)).toBe(false);

      const drainQueue = vi.fn();
      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 2,
        kind: "done", data: { usage: null },
      }], engineDeps(drainQueue));
      await Promise.resolve();

      expect(drainQueue).toHaveBeenCalledWith(key);
      expect(finished).toEqual([{ turnId: started[1], status: "completed" }]);
      expect(finished).toHaveLength(1);
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
      expect(runRouting.has(runId)).toBe(false);
      expect(rejectedStopRuns.has(runId)).toBe(false);
    } finally {
      dispose();
    }
  });

  it("keeps interrupted true and queue parked when a rejected Stop has no terminal yet", async () => {
    const { tab, key, runId, dispose } = await prepareRun("stop-rejected-no-terminal", "run-no-term");
    try {
      vi.mocked(ipc.interruptSession).mockResolvedValue(false);
      await expect(useChatStore.getState().interrupt(tab)).resolves.toBe(false);
      expect(useChatStore.getState().bySession[key].interrupted).toBe(true);
      expect(useChatStore.getState().bySession[key].streaming).toBe(true);
      expect(rejectedStopRuns.has(runId)).toBe(true);
    } finally {
      dispose();
    }
  });

  it("does not replay a rejected Stop terminal onto a newer live send on the same key", async () => {
    const { tab, key, runId, finished, dispose } = await prepareRun("stop-rejected-superseded", "run-old");
    try {
      const ack = Promise.withResolvers<boolean>();
      vi.mocked(ipc.interruptSession).mockReturnValue(ack.promise);
      const stopping = useChatStore.getState().interrupt(tab);
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(runId));

      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 1,
        kind: "error", data: "old run failed",
      }], engineDeps());

      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "run-new", sessionId: tab.sessionId });
      await useChatStore.getState().send("replacement", []);

      ack.resolve(false);
      await expect(stopping).resolves.toBe(false);
      await Promise.resolve();

      expect(useChatStore.getState().bySession[key].streaming).toBe(true);
      expect(useChatStore.getState().bySession[key].error).toBeNull();
      expect(runRouting.has(runId)).toBe(false);
      expect(runRouting.get("run-new")).toBe(key);
      expect(finished).toHaveLength(1);
      expect(finished[0].status).toBe("failed");
    } finally {
      dispose();
    }
  });

  it("clears settled state when a later turn reuses a normally completed run id", async () => {
    const { tab, key, runId, finished, dispose } = await prepareRun("reuse-after-done", "run-reuse-done");
    try {
      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 1,
        kind: "done", data: { usage: null },
      }], engineDeps());
      await Promise.resolve();
      expect(finished).toHaveLength(1);

      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: tab.sessionId });
      await useChatStore.getState().send("turn 2", []);

      const drainQueue = vi.fn();
      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 2,
        kind: "done", data: { usage: null },
      }], engineDeps(drainQueue));
      await Promise.resolve();

      expect(drainQueue).toHaveBeenCalledWith(key);
      expect(finished).toHaveLength(2);
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
    } finally {
      dispose();
    }
  });

  it("clears a late superseded rejected-Stop entry when a replacement send reuses the same run id", async () => {
    const { tab, key, runId, finished, dispose } = await prepareRun("stop-rejected-reuse-race", "run-reuse-race");
    try {
      const stopAck = Promise.withResolvers<boolean>();
      vi.mocked(ipc.interruptSession).mockReturnValue(stopAck.promise);
      const stopping = useChatStore.getState().interrupt(tab);
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(runId));

      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 1,
        kind: "done", data: { usage: null },
      }], engineDeps());

      const sendAck = Promise.withResolvers<{ runId: string; sessionId: string }>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(sendAck.promise);
      const resend = useChatStore.getState().send("replacement", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));

      // Rejected Stop settles the old lifecycle *after* the replacement send snapshotted state.
      stopAck.resolve(false);
      await expect(stopping).resolves.toBe(false);
      await Promise.resolve();

      // Backend reuses the old run id for the replacement turn.
      sendAck.resolve({ runId, sessionId: tab.sessionId });
      await resend;

      const drainQueue = vi.fn();
      handleEngineEvents([{
        runId, sessionId: tab.sessionId, engine: tab.engine, seq: 2,
        kind: "done", data: { usage: null },
      }], engineDeps(drainQueue));
      await Promise.resolve();

      expect(drainQueue).toHaveBeenCalledWith(key);
      expect(finished).toHaveLength(2);
      expect(useChatStore.getState().bySession[key].streaming).toBe(false);
    } finally {
      dispose();
    }
  });
});

describe("Item 6: OMP same-name/same-args retry store attribution", () => {
  const KEY = "omp/session-r4";
  const TAB = { engine: "omp", sessionId: "session-r4", workspacePath: "/tmp/workspace" };

  function dispatch(seq: number, ts: string): Message {
    return {
      seq, role: "tool", text: "task · Dispatching workers", ts,
      args: { tasks: [{ name: "Worker", task: "same task" }] },
    };
  }

  function receipt(seq: number, status: string, ts: string): Message {
    return {
      seq, role: AGENT_STATUS_ROLE, text: "", ts,
      result: { details: { jobs: [{ id: "Worker", status }] } },
    };
  }

  function page(messages: Message[]): SessionPage {
    return { messages, subagentHistory: [], nextBefore: null };
  }

  function setupOmp(messages: Message[]) {
    const store = createStore<ChatStore>(() => ({
      archivedSessionKeys: {},
      pendingPlanReviewsByKey: {},
      bySession: { [KEY]: { ...EMPTY_SESSION, messages, subagentHistory: [], nextBefore: 77 } },
      openTabs: [TAB], active: TAB, activeEngine: "omp", sessions: [], unseen: {}, providers: {}, models: {},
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
      activateTab: tabs.activateTab,
      removeTab: tabs.removeTab,
      forgetClosedTab: tabs.forgetClosedTab,
      drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(),
      turnSettled: vi.fn(),
    });
    store.setState(actions);
    return { store, actions, loadHistoryPage };
  }

  const first = dispatch(1, "2026-12-16T00:09:00Z");
  const failed = receipt(2, "failed", "2026-12-16T00:09:00Z");
  const retry = dispatch(4, "2026-12-16T00:10:00Z");
  const live: Message[] = [first, failed, { seq: 3, role: "user", text: "retry", ts: null }, retry];

  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it("does not complete the 00:10 retry from a 00:09:30 receipt on a page without the old dispatch", async () => {
    const { store, actions, loadHistoryPage } = setupOmp(live);
    loadHistoryPage.mockResolvedValueOnce(page([receipt(5, "completed", "2026-12-16T00:09:30Z")]));

    await actions.refreshSubagentStatus(KEY);

    const session = store.getState().bySession[KEY];
    const folded = session.messages.find((row) => row.ts === "2026-12-16T00:09:30Z");
    expect(folded).toBeDefined();
    expect(statusRowDispatches.get(folded!)?.get("Worker")).toBeNull();
    expect(
      deriveAgentTaskSteps([...session.subagentHistory, ...session.messages], false, "omp")
        .map((step) => step.state),
    ).toEqual(["failed", "active"]);
  });

  it("attributes the 00:09:30 receipt to the matching store dispatch, not the live retry", async () => {
    const { store, actions, loadHistoryPage } = setupOmp(live);
    loadHistoryPage.mockResolvedValueOnce(page([
      dispatch(1, "2026-12-16T00:09:00Z"),
      receipt(5, "completed", "2026-12-16T00:09:30Z"),
    ]));

    await actions.refreshSubagentStatus(KEY);

    const session = store.getState().bySession[KEY];
    const folded = session.messages.find((row) => row.ts === "2026-12-16T00:09:30Z");
    expect(folded).toBeDefined();
    expect(statusRowDispatches.get(folded!)?.get("Worker")).toBe(first);
  });
});
