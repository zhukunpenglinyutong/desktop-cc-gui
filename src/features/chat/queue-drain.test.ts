import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION, routeRun, runRouting, settledRuns, untrackRun } from "./store/stream";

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

beforeEach(() => {
  // A drained send can still be running when the test ends. Reset its
  // routing and activity together with the session snapshot.
  for (const id of runRouting.keys()) untrackRun(id);
  runRouting.clear();
  settledRuns.clear();
});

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
    vi.clearAllMocks();
    localStorage.clear();
    useChatStore.setState({
      active: TAB,
      activeEngine: "claude",
      openTabs: [TAB],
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

  function idleSession() {
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION } },
      streamingByKey: {},
    });
  }

  function expectRunning(running: boolean) {
    const { bySession, streamingByKey } = useChatStore.getState();
    expect(bySession[KEY].streaming).toBe(running);
    expect(!!streamingByKey[KEY]).toBe(running);
    expect(bySession[KEY].turnStartedAt != null).toBe(running);
  }

  async function startStopping() {
    idleSession();
    const chat = useChatStore.getState();
    await chat.send("A", []);
    const a = [...runRouting.keys()][0];
    const ack = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockImplementation(id =>
      id === a ? ack.promise : Promise.resolve(true));
    const stop = chat.interrupt();
    return { chat, a, ack, stop };
  }

  function terminal(id: string, kind: "done" | "error") {
    const event = { runId: id, sessionId: "s-1", engine: "claude", seq: 9, kind,
      data: kind === "done" ? { usage: null } : "failed" };
    deliver?.([event, event]);
  }

  it.each((["done", "error"] as const).flatMap(kind =>
    [true, false].flatMap(early => [true, false].map(third => ({ kind, early, third }))),
  ))("releases C once on B $kind (before A stop ACK=$early, third owner=$third)", async ({ kind, early, third }) => {
    const { chat, a, ack, stop } = await startStopping();
    await chat.send("B", []);
    const b = [...runRouting.keys()].find(id => id !== a)!;
    chat.queueMessage("C", []);
    const other = `third-${++runCounter}`;
    if (third) routeRun(other, KEY);
    if (early) terminal(b, kind);
    if (early && !third) await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(3));
    ack.resolve(true);
    await stop;
    terminal(a, "done");
    if (!early) {
      expectRunning(true);
      terminal(b, kind);
    }
    if (third) {
      expectRunning(true);
      expect(queueOf()).toHaveLength(1);
      expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
      terminal(other, "done");
    }
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(3));
    expectRunning(true);
    expect(runRouting.size).toBe(1);
    terminal([...runRouting.keys()][0], "done");
    expect(vi.mocked(ipc.sendMessage).mock.calls.map(([input]) => input.prompt)).toEqual(["A", "B", "C"]);
    expect(queueOf()).toEqual([]);
    expectRunning(false);
  });

  it.each([true, false])("keeps C paused on stop acknowledgement %s", async stopped => {
    const { chat, a, ack, stop } = await startStopping();
    chat.queueMessage("C", []);
    ack.resolve(stopped);
    await stop;
    expect(runRouting.has(a)).toBe(!stopped);
    expectRunning(!stopped);
    expect(queueOf()).toHaveLength(1);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  });

  it("does not interrupt the idle tab when even C finishes before A's stop ACK", async () => {
    const { chat, a, ack, stop } = await startStopping();
    await chat.send("B", []);
    chat.queueMessage("C", []);
    terminal([...runRouting.keys()].find(id => id !== a)!, "done");
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(3));
    terminal([...runRouting.keys()].find(id => id !== a)!, "done");
    expectRunning(false);
    const settled = useChatStore.getState().bySession[KEY];
    ack.resolve(true);
    await stop;
    expect(useChatStore.getState().bySession[KEY]).toBe(settled);
    expect(settled.interrupted).toBe(false);
    expect(queueOf()).toHaveLength(0);
    expectRunning(false);
  });

  it("leaves a reused idle tab untouched on late stop ACK", async () => {
    const { a, ack, stop } = await startStopping();
    terminal(a, "done");
    idleSession();
    const replacement = useChatStore.getState().bySession[KEY];
    ack.resolve(true);
    await stop;
    expect(useChatStore.getState().bySession[KEY]).toBe(replacement);
    expectRunning(false);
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

  it("waits for the last concurrent run before draining after an error", async () => {
    routeRun(runId, KEY);
    const other = `concurrent-${++runCounter}`;
    routeRun(other, KEY);
    await settle("error");

    expect(runRouting.get(other)).toBe(KEY);
    expect(useChatStore.getState().bySession[KEY].streaming).toBe(true);
    expect(queueOf()).toHaveLength(1);
    expect(ipc.sendMessage).not.toHaveBeenCalled();

    runId = other;
    await settle("done");
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
    expect(queueOf()).toHaveLength(0);
  });

  /** Jumping the queue: the chosen row goes first, and the turn in flight is
   *  stopped because an engine takes one prompt at a time. */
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
