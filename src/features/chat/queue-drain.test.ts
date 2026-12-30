import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import { ipc, type SendResult } from "@/lib/ipc";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION, routeRun, runRouting, stoppingRuns, untrackRun } from "./store/stream";
import { interruptingRunTerminals } from "./store/engine-events";

/** Captured by the mocked listener so a test can settle a turn the way the
 *  backend does: through the store's real wiring, queue drain included. */
let deliver: ((events: EngineEventPayload[]) => void) | null = null;

vi.mock("@/lib/ipc", () => ({
  ipc: {
    listWorkspaces: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    sendMessage: vi.fn(async () => ({ runId: `queued-run-${++runCounter}`, sessionId: null })),
    interruptSession: vi.fn(async () => true),
    rememberSessionModel: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    getCliConfig: vi.fn(async () => ({})),
  },
}));

vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(
    async (cb: (events: EngineEventPayload[]) => void) => {
      deliver = cb;
      return () => {};
    },
  ),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const WS = "/tmp/ws";
const KEY = sessionKey("claude", "s-1", WS);
const TAB = { engine: "claude", sessionId: "s-1", workspacePath: WS };
let runCounter = 0;
let runId: string;

/** Deliver a terminal event; sending may still wait on asynchronous plugin
 * preparation, so positive send assertions wait for the IPC boundary. */
async function settle(kind: "done" | "error", interrupted = false) {
  useChatStore.setState((s) => ({
    bySession: {
      ...s.bySession,
      [KEY]: { ...s.bySession[KEY], interrupted },
    },
  }));
  deliver?.([
    {
      runId,
      sessionId: "s-1",
      engine: "claude",
      seq: 9,
      kind,
      data: kind === "done" ? { usage: null } : "400 upstream rejected the request",
    },
  ]);
  await Promise.resolve();
}

function queueOf(key = KEY) {
  return useChatStore.getState().bySession[key]?.queue ?? [];
}

describe("queued messages after a turn settles", () => {
  // The store wires `drainQueue` into the engine listener once, at init.
  beforeAll(async () => {
    await useChatStore.getState().init();
  });

  beforeEach(() => {
    runId = `queue-run-${++runCounter}`;
    for (const id of runRouting.keys()) untrackRun(id);
    runRouting.clear();
    vi.clearAllMocks();
    vi.mocked(ipc.interruptSession).mockReset().mockResolvedValue(true);
    localStorage.clear();
    useChatStore.setState({
      active: TAB,
      activeEngine: "claude",
      openTabs: [TAB],
      streamingByKey: {},
      models: { claude: "claude-sonnet-4" },
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          streaming: true,
          turnStartedAt: Date.now(),
          messages: [{ seq: 1, role: "user", text: "hi", ts: null }],
          queue: [{ id: "q-1", text: "继续", images: [], queuedAt: 0 }],
        },
      },
    });
  });

  it("sends the oldest queued message when the turn ends", async () => {
    await settle("done");

    expect(deliver, "engine listener registered").not.toBeNull();
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "继续" }),
    ));
    expect(queueOf()).toHaveLength(0);
  });

  /** The reported bug: a turn that dies with an engine error is still over, so
   *  the messages typed behind it must go out instead of parking forever. */
  it("sends the oldest queued message when the turn fails", async () => {
    await settle("error");

    expect(deliver, "engine listener registered").not.toBeNull();
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "继续" }),
    ));
    expect(queueOf()).toHaveLength(0);
  });

  it("keeps the queue parked when the user stopped the turn", async () => {
    await settle("error", true);

    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queueOf()).toHaveLength(1);
  });

  /** Jumping the queue: the chosen row goes first, and the turn in flight is
   *  stopped because an engine takes one prompt at a time. */
  it("keeps the real listener parked across automatic follow-up until a manual send", async () => {
    routeRun(runId, KEY);
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false).mockResolvedValueOnce(false);
    expect(await useChatStore.getState().interrupt()).toBe(false);
    const base = { ...TAB, runId };
    deliver?.([
      { ...base, seq: 1, kind: "done", data: {} },
      { ...base, seq: 2, kind: "turn_resumed", data: null },
      { ...base, seq: 3, kind: "delta", data: "自动续跑" },
      { ...base, seq: 4, kind: "done", data: {} },
    ]);
    expect(queueOf().map(item => item.id)).toEqual(["q-1"]);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(await useChatStore.getState().send("手动继续", [])).toBe(true);
    expect(useChatStore.getState().bySession[KEY].queuePaused).toBeFalsy();
    const [manual] = runRouting.keys();
    deliver?.([{ ...base, runId: manual, seq: 1, kind: "done", data: {} }]);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(queueOf()).toEqual([]);
  });

  it("sends the chosen row now and stops the running turn", async () => {
    useChatStore.setState((s) => ({
      bySession: {
        ...s.bySession,
        [KEY]: {
          ...s.bySession[KEY],
          queue: [
            { id: "q-1", text: "继续", images: [], queuedAt: 0 },
            { id: "q-2", text: "再看一遍", images: [], queuedAt: 1 },
          ],
        },
      },
    }));

    expect(await useChatStore.getState().sendQueuedNow("q-2")).toBe(true);

    expect(ipc.interruptSession).toHaveBeenCalled();
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "再看一遍" }),
    ));
    expect(queueOf().map((item) => item.text)).toEqual(["继续"]);
  });

  const get = useChatStore.getState;
  const sibling = { ...TAB, sessionId: "parallel" };
  const siblingKey = sessionKey(sibling.engine, sibling.sessionId, WS);

  function startWithSibling(sessionId: string | null) {
    const tab = { ...TAB, sessionId };
    const key = sessionKey(tab.engine, tab.sessionId, WS);
    routeRun("parallel-run", siblingKey);
    useChatStore.setState({
      active: tab, openTabs: [tab, sibling],
      streamingByKey: { [siblingKey]: true },
      bySession: {
        [key]: { ...EMPTY_SESSION, queue: [
          { id: "keep", text: "later", images: [], queuedAt: 0 },
          { id: "chosen", text: "now", images: [], queuedAt: 1 },
        ] },
        [siblingKey]: { ...EMPTY_SESSION, streaming: true },
      },
    });
    return key;
  }

  function expectChosenOnly(sessionId: string) {
    const key = sessionKey(TAB.engine, sessionId, WS);
    expect(vi.mocked(ipc.sendMessage).mock.calls.map(([m]) => [m.sessionId, m.prompt])).toEqual([
      [sessionId === TAB.sessionId ? sessionId : null, "first"], [sessionId, "now"],
    ]);
    expect(queueOf(key).map(m => m.id)).toEqual(["keep"]);
    expect(get().bySession[key]).toMatchObject({ streaming: true, queuePaused: false, interrupted: false });
    expect(runRouting.get("parallel-run")).toBe(siblingKey);
    expect(get().bySession[siblingKey].streaming).toBe(true);
    expect(stoppingRuns.size).toBe(0);
    expect(interruptingRunTerminals.size).toBe(0);
  }

  it("counts a single process stopped by its session alias before the run address returns false", async () => {
    startWithSibling(TAB.sessionId);
    const statuses: string[] = [];
    const dispose = registerTurnHooks("test.queue-alias", { afterTurn: e => { statuses.push(e.status); } });
    const runReply = Promise.withResolvers<boolean>();
    try {
      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: TAB.sessionId });
      await get().send("first", []);
      vi.mocked(ipc.interruptSession).mockResolvedValueOnce(true).mockReturnValueOnce(runReply.promise);
      const sending = get().sendQueuedNow("chosen");
      expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([[TAB.sessionId], [runId]]);
      await Promise.resolve();
      deliver!([{ ...TAB, runId, seq: 1, kind: "done", data: {} }]);
      expect(ipc.sendMessage).toHaveBeenCalledOnce();
      runReply.resolve(false);
      expect(await sending).toBe(true);
      expect(statuses).toEqual(["cancelled"]);
      expectChosenOnly(TAB.sessionId);
    } finally { runReply.resolve(false); dispose(); }
  });

  it("adopts the first native session announced while the selected send waits for Stop", async () => {
    const key = startWithSibling(null);
    const sessionId = "first-native";
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: null });
    await get().send("first", []);
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const sending = get().sendQueuedNow("chosen", key);
    deliver!([{ ...TAB, sessionId, runId, seq: 1, kind: "session", data: sessionId }]);
    stop.resolve(true);
    expect(await sending).toBe(true);
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([[runId]]);
    expectChosenOnly(sessionId);
    expect(get().bySession[key]).toBeUndefined();
  });

  it("does not assign a session stop to the last unresolved sibling after another route confirms", async () => {
    startWithSibling(TAB.sessionId);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: TAB.sessionId });
    await get().send("first", []);
    routeRun("other-on-key", KEY);
    const siblingStop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession)
      .mockResolvedValueOnce(true).mockResolvedValueOnce(true).mockReturnValueOnce(siblingStop.promise);
    const sending = get().sendQueuedNow("chosen");
    await Promise.resolve();
    siblingStop.resolve(false);
    expect(await sending).toBe(false);
    expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([[TAB.sessionId], [runId], ["other-on-key"]]);
    expect(runRouting.get("other-on-key")).toBe(KEY);
    expect(runRouting.has(runId)).toBe(false);
    expect(get().bySession[KEY]).toMatchObject({ streaming: true, queuePaused: true });
    expect(queueOf().map(item => item.id)).toEqual(["keep", "chosen"]);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(await get().interrupt()).toBe(true);
  });

  it("holds the selected send through two refusals, the launch ACK and the confirmed run retry", async () => {
    startWithSibling(TAB.sessionId);
    const ack = Promise.withResolvers<SendResult>();
    const retry = Promise.withResolvers<boolean>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(ack.promise);
    vi.mocked(ipc.interruptSession)
      .mockResolvedValueOnce(false).mockResolvedValueOnce(false).mockReturnValueOnce(retry.promise);
    const first = get().send("first", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
    const provisional = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    const finished = vi.fn();
    const sending = get().sendQueuedNow("chosen").then(result => { finished(result); return result; });
    try {
      await vi.waitFor(() => expect(stoppingRuns.has(provisional)).toBe(false));
      expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([[TAB.sessionId], [provisional]]);
      ack.resolve({ sessionId: TAB.sessionId, runId });
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledTimes(3));
      expect(finished).not.toHaveBeenCalled();
      expect(queueOf().map(m => m.id)).toEqual(["keep", "chosen"]);
      retry.resolve(true);
      expect(await first).toBe(false);
      expect(await sending).toBe(true);
      expect(vi.mocked(ipc.interruptSession).mock.calls).toEqual([[TAB.sessionId], [provisional], [runId]]);
      expectChosenOnly(TAB.sessionId);
    } finally {
      ack.resolve({ sessionId: TAB.sessionId, runId });
      retry.resolve(true);
      await Promise.all([first, sending]);
    }
  });

  it("sends without stopping when no turn is running", async () => {
    useChatStore.setState((s) => ({
      bySession: { ...s.bySession, [KEY]: { ...s.bySession[KEY], streaming: false } },
    }));

    expect(await useChatStore.getState().sendQueuedNow("q-1")).toBe(true);

    expect(ipc.interruptSession).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "继续" }),
    ));
  });

  it("does not send a replacement if the selected item is removed during Stop", async () => {
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const chat = useChatStore.getState();
    chat.queueMessage("leave queued", []);
    const sending = chat.sendQueuedNow("q-1");
    chat.removeQueued("q-1");
    stop.resolve(true);
    expect(await sending).toBe(false);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queueOf()).toMatchObject([{ text: "leave queued" }]);
  });

  it("does not report a rejected manual queue launch as accepted", async () => {
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("CCGUI_FOLLOWUP_CHANGED"));
    expect(await useChatStore.getState().sendQueuedNow("q-1")).toBe(false);
    expect(useChatStore.getState().drafts[KEY]).toContain("继续");
  });

  /** A send that never becomes a turn reports no engine event, so the queue
   *  has to keep moving on its own or the rest waits forever. */
  it("keeps draining when the send itself fails", async () => {
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("spawn failed"));
    useChatStore.setState((s) => ({
      bySession: {
        ...s.bySession,
        [KEY]: {
          ...s.bySession[KEY],
          queue: [
            { id: "q-1", text: "继续", images: [], queuedAt: 0 },
            { id: "q-2", text: "再看一遍", images: [], queuedAt: 1 },
          ],
        },
      },
    }));

    await settle("error");

    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(
      expect.objectContaining({ prompt: "再看一遍" }),
    );
    expect(queueOf()).toHaveLength(0);
  });
});

describe("queued message reorder", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    useChatStore.setState({
      active: TAB,
      activeEngine: "claude",
      openTabs: [TAB],
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          streaming: true,
          queue: ["继续", "再看一遍", "再改一版"].map((text, index) => ({
            id: `q-${index + 1}`,
            text,
            images: [],
            queuedAt: index,
          })),
        },
      },
    });
  });

  /** Screen directions: the card paints newest-first, so "down" walks a row
   *  toward the head of the send order and "up" toward its tail. */
  it("moves a row one step toward the head when asked down", () => {
    useChatStore.getState().moveQueued("q-3", "down");

    expect(queueOf().map((item) => item.id)).toEqual(["q-1", "q-3", "q-2"]);
  });

  it("moves a row one step toward the tail when asked up", () => {
    useChatStore.getState().moveQueued("q-1", "up");

    expect(queueOf().map((item) => item.id)).toEqual(["q-2", "q-1", "q-3"]);
  });

  it("ignores moves past either end and unknown ids", () => {
    const { moveQueued } = useChatStore.getState();
    moveQueued("q-1", "down");
    moveQueued("q-3", "up");
    moveQueued("q-404", "up");

    expect(queueOf().map((item) => item.id)).toEqual(["q-1", "q-2", "q-3"]);
  });
});
