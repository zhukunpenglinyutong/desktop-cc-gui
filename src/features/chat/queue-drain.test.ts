import i18n from "@/lib/i18n";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION, runRouting } from "./store/stream";

/** Captured by the mocked listener so a test can settle a turn the way the
 *  backend does: through the store's real wiring, queue drain included. */
let deliver: ((events: EngineEventPayload[]) => void) | null = null;
let emergencyStop: () => void;

vi.mock("@/lib/transport", async importOriginal => ({
  ...await importOriginal<typeof import("@/lib/transport")>(),
  isWeb: false,
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    listWorkspaces: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    sendMessage: vi.fn(async () => ({ runId: `queued-run-${++runCounter}`, sessionId: null })),
    interruptSession: vi.fn(async () => true),
    computerUseSetActive: vi.fn(async () => {}),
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
  listenComputerUseEscape: vi.fn(async (cb: () => void) => {
    emergencyStop = cb;
    return () => {};
  }),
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
    runRouting.clear();
    runId = `queue-run-${++runCounter}`;
    vi.clearAllMocks();
    localStorage.clear();
    useChatStore.setState({
      active: TAB,
      activeEngine: "claude",
      openTabs: [TAB],
      engines: [],
      drafts: {},
      composerAttachments: {},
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

  it("restores a queued launch only once if a resumed reply ends before the launch fails", async () => {
    useChatStore.setState(s => ({
      bySession: { [KEY]: { ...s.bySession[KEY], queue: [{ ...queueOf()[0], images: ["invalid.png"] }] } },
    }));
    const previous = { ...TAB, runId };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      deliver?.([
        { ...previous, seq: 10, kind: "turn_resumed", data: null },
        { ...previous, seq: 11, kind: "delta", data: "background" },
        { ...previous, seq: 12, kind: "done", data: { usage: null } },
      ]);
      throw new Error("invalid image");
    });
    await settle("done");
    await vi.waitFor(() => expect(useChatStore.getState().drafts[KEY]).toBe("继续"));
    expect(useChatStore.getState().composerAttachments[KEY].images).toEqual(["invalid.png"]);
    const current = useChatStore.getState().bySession[KEY];
    expect(current.queue).toHaveLength(0);
    expect(current.failedQueue ?? []).toHaveLength(0);
    expect(current.streaming).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  });

  it("keeps the queue parked when the user stopped the turn", async () => {
    await settle("error", true);

    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queueOf()).toHaveLength(1);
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

  it("requires a confirmed stop on every attempt to replace a running turn", async () => {
    runRouting.set(runId, KEY);
    const interrupt = vi.mocked(ipc.interruptSession);
    try {
      for (let attempt = 0; attempt < 2; attempt++) {
        interrupt.mockResolvedValueOnce(false).mockRejectedValueOnce(new Error("stop failed"));
        await useChatStore.getState().sendQueuedNow("q-1", KEY);
        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(queueOf()[0].id).toBe("q-1");
        expect(useChatStore.getState().bySession[KEY].streaming).toBe(true);
        expect(useChatStore.getState().bySession[KEY].error).toBeTruthy();
        expect(runRouting.get(runId)).toBe(KEY);
      }
      await useChatStore.getState().sendQueuedNow("q-1", KEY);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    } finally {
      runRouting.delete(runId);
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

  it("settles a rejected launch after Stop was not confirmed and keeps its queue paused", async () => {
    const store = useChatStore.getState;
    const draft = { engine: "codex", sessionId: null, workspacePath: WS };
    const key = sessionKey("codex", null, WS);
    useChatStore.setState({
      active: draft, openTabs: [draft], activeEngine: "codex", streamingByKey: {}, bySession: {},
    });
    const launch = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = store().send("开始", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    store().queueMessage("继续", []);
    vi.mocked(ipc.interruptSession).mockResolvedValueOnce(false);
    await store().interrupt();
    launch.reject(new Error("failed to start"));
    await sending;
    expect(store().bySession[key]).toMatchObject({ streaming: false, interrupted: true });
    expect(store().streamingByKey[key]).toBeUndefined();
    expect(queueOf(key)).toMatchObject([{ text: "继续" }]);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  });

  it.each([true, false])("keeps the first turn's route until Stop replies after the send ACK (%s)", async confirmed => {
    const store = useChatStore.getState;
    const draft = { engine: "codex", sessionId: null, workspacePath: WS };
    const nativeKey = sessionKey("codex", "first-session", WS);
    useChatStore.setState({
      active: draft, openTabs: [draft], activeEngine: "codex", streamingByKey: {}, bySession: {},
    });
    const launch = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = store().send("开始", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const requestId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    store().queueMessage("继续", []);
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const stopping = store().interrupt();
    launch.resolve({ runId: requestId, sessionId: "first-session" });
    await sending;
    expect(runRouting.get(requestId)).toBe(nativeKey);
    stop.resolve(confirmed);
    await stopping;
    expect(ipc.interruptSession).toHaveBeenCalledExactlyOnceWith(requestId);
    expect(store().bySession[nativeKey].streaming).toBe(!confirmed);
    expect(runRouting.has(requestId)).toBe(!confirmed);
    expect(queueOf(nativeKey)).toMatchObject([{ text: "继续" }]);
    if (!confirmed) await store().interrupt();
    expect(store().streamingByKey[nativeKey]).toBeUndefined();
    expect(runRouting.has(requestId)).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  });

  describe("native Codex queue", () => {
    const tab = { ...TAB, engine: "codex" };
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    const store = useChatStore.getState;
    const session = () => store().bySession[key];
    const permission = () => {
      const { active, permission } = store();
      return active && "permission" in active ? active.permission : permission;
    };
    const send = vi.mocked(ipc.sendMessage);
    const nextTask = () => new Promise<void>(resolve => setTimeout(resolve, 0));

    beforeEach(async () => {
      useChatStore.setState({
        active: tab,
        activeEngine: tab.engine,
        openTabs: [tab],
        permission: "auto",
        streamingByKey: {},
        bySession: { [key]: EMPTY_SESSION },
      });
      send.mockImplementation(async request => ({ runId: request.runId!, sessionId: request.sessionId }));
      await store().send("开始", []);
      runId = send.mock.calls[0][0].runId!;
      expect(runRouting.get(runId)).toBe(key);
      expect(store().streamingByKey[key]).toBe(true);
      send.mockClear();
      store().queueMessage("继续", ["one.png"]);
      return () => { send.mockReset(); };
    });

    function finishTurn(id = runId) {
      deliver!([{ ...tab, runId: id, seq: 2, kind: "done", data: { usage: null } }]);
    }

    async function expectSent(prompt: string, imagePaths: string[] | null) {
      await vi.waitFor(() => expect(send).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        ...tab, prompt, imagePaths, permission: "auto",
      })));
      expect(queueOf(key)).toHaveLength(0);
      finishTurn(send.mock.calls[0][0].runId);
    }

    function changePermissionAndBack() {
      store().setPermission("plan");
      expect(permission()).toBe("plan");
      store().setPermission("auto");
      expect(permission()).toBe("auto");
    }

    function pauseHead() {
      changePermissionAndBack();
      const [head] = queueOf(key);
      expect(head).toMatchObject({ manualOnly: true, source: { permission: "auto" } });
      return head;
    }

    it.each(["before", "after"])("clears automatic compaction when done arrives %s the Stop reply", async timing => {
      const [head] = queueOf(key);
      deliver!([{ ...tab, runId, seq: 1, kind: "compaction", data: { active: true, reason: null } }]);
      expect(session().compaction?.automatic).toBe(true);

      vi.mocked(ipc.interruptSession).mockImplementationOnce(async () => {
        if (timing === "before") finishTurn();
        return true;
      });
      await store().interrupt(tab);
      expect(ipc.interruptSession).toHaveBeenCalledWith(runId);
      if (timing === "after") finishTurn();
      await nextTask();

      expect(session()).toMatchObject({
        compaction: null, streaming: false, turnStartedAt: null, interrupted: true,
      });
      expect(store().streamingByKey[key]).toBeUndefined();
      expect(runRouting.has(runId)).toBe(false);
      expect(queueOf(key)).toMatchObject([head]);
      expect(send).not.toHaveBeenCalled();
    });

    it("cancels Send Now for a manual-only row if permissions change and revert during Stop", async () => {
      const head = pauseHead();
      const reply = Promise.withResolvers<boolean>();
      vi.mocked(ipc.interruptSession).mockReturnValueOnce(reply.promise);
      const pending = store().sendQueuedNow(head.id, key);
      try {
        await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(runId));
        changePermissionAndBack();
        expect(send).not.toHaveBeenCalled();
      } finally {
        reply.resolve(true);
        await pending;
      }
      await nextTask();

      expect(send).not.toHaveBeenCalled();
      expect(queueOf(key)).toMatchObject([head]);
      expect(session().streaming).toBe(false);

      await store().sendQueuedNow(head.id, key);
      await expectSent(head.text, head.images);
    });

    it.each([false, true])("removes a manual-only head and respects Stop (stopped: %s)", async stopped => {
      const head = pauseHead();
      store().queueMessage("下一条", []);
      const next = queueOf(key)[1];
      expect(next.manualOnly).toBeFalsy();
      if (stopped) {
        await store().interrupt(tab);
        expect(ipc.interruptSession).toHaveBeenCalledWith(runId);
      }
      finishTurn();
      expect(session().streaming).toBe(false);
      expect(queueOf(key)).toMatchObject([head, next]);
      expect(send).not.toHaveBeenCalled();

      store().removeQueued(head.id, key);
      if (stopped) {
        await nextTask();
        expect(send).not.toHaveBeenCalled();
        expect(queueOf(key)).toMatchObject([next]);
        return;
      }
      await expectSent(next.text, null);
    });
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
    const state = useChatStore.getState();
    expect(state.bySession[KEY].failedQueue).toMatchObject([{ id: "q-1", text: "继续" }]);
    state.resolveFailedQueueItem(KEY, "q-1", true);
    expect(queueOf()).toMatchObject([{ id: "q-1", text: "继续", manualOnly: true }]);
    expect(useChatStore.getState().bySession[KEY].failedQueue).toHaveLength(0);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
  });

  it.each(["returns false", "throws"])(
    "keeps the message queued when interrupt() %s and send-now cannot confirm a stop",
    async failure => {
      const { interrupt, sendQueuedNow } = useChatStore.getState();
      const stop = vi.mocked(ipc.interruptSession);
      runRouting.set(runId, KEY);
      try {
        if (failure === "throws") stop.mockRejectedValue(new Error("stop failed"));
        else stop.mockResolvedValue(false);

        await interrupt();
        expect(stop).toHaveBeenCalled();
        await sendQueuedNow("q-1", KEY);
        await new Promise(resolve => setTimeout(resolve, 0));

        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(queueOf()).toMatchObject([{ id: "q-1", text: "继续" }]);
        expect(runRouting.get(runId)).toBe(KEY);

        stop.mockResolvedValue(true);
        await sendQueuedNow("q-1", KEY);
        await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
        expect(queueOf()).toHaveLength(0);
      } finally {
        stop.mockReset();
        runRouting.delete(runId);
      }
    },
  );

  it("does not send a queued message while interrupt() awaits stop confirmation", async () => {
    const { interrupt, sendQueuedNow } = useChatStore.getState();
    const reply = Promise.withResolvers<boolean>();
    const stop = vi.mocked(ipc.interruptSession).mockReturnValue(reply.promise);
    runRouting.set(runId, KEY);
    const pendingStop = interrupt();
    let pendingSend: Promise<boolean> | undefined;
    try {
      await vi.waitFor(() => expect(stop).toHaveBeenCalledWith(TAB.sessionId));
      pendingSend = sendQueuedNow("q-1", KEY);
      await new Promise(resolve => setTimeout(resolve, 0));

      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(queueOf()).toMatchObject([{ id: "q-1", text: "继续" }]);
    } finally {
      reply.resolve(true);
      await Promise.all([pendingStop, pendingSend]);
      stop.mockReset();
      runRouting.delete(runId);
    }
  });

  it.each([false, true])("Esc cancels a pending replacement even if Stop later fails (computer use: %s)", async computerUse => {
    const get = useChatStore.getState;
    useChatStore.setState(s => ({
      engines: [{ id: TAB.engine, enabled: true, available: true, supportsComputerUse: true,
        supportsImages: true, permissions: [] }],
      bySession: { [KEY]: {
        ...s.bySession[KEY], activeComputerUse: true, computerUseRunId: runId, queue: [],
      } },
    }));
    runRouting.set(runId, KEY);
    get().queueMessage("A", ["a.png"], { computerUse });
    const [target] = queueOf();
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const replacement = get().sendQueuedNow(target.id, KEY);
    try {
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledTimes(1));
      emergencyStop();
      await vi.waitFor(() => expect(get().bySession[KEY].streaming).toBe(false));
      expect(ipc.interruptSession).toHaveBeenLastCalledWith(runId);
      expect(get().bySession[KEY].interrupted).toBe(true);
    } finally {
      stop.resolve(false);
      await replacement;
    }
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queueOf()).toMatchObject([target]);
    expect(get().bySession[KEY].interrupted).toBe(true);
  });

  it.each(["remove", "save"])("keeps the queue paused after %s when done precedes the stop reply", async action => {
    const get = useChatStore.getState;
    runRouting.set(runId, KEY);
    get().queueMessage("B", []);
    const [a, b] = queueOf();
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const replacement = get().sendQueuedNow(b.id, KEY);
    try {
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledTimes(1));
      if (action === "remove") get().removeQueued(b.id, KEY);
      else {
        get().editQueued(b.id, "B2", KEY);
        get().finishQueuedEdit(b.id, true, KEY);
      }
      deliver!([{ ...TAB, runId, kind: "done", data: {}, seq: 1 }]);
    } finally {
      stop.resolve(true);
      await replacement;
    }
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(get().bySession[KEY].interrupted).toBe(true);
    await get().send("C", []);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ prompt: "C" }));
    expect(queueOf().map(item => item.text)).toEqual(action === "remove" ? [a.text] : [a.text, "B2"]);
  });

  it.each(["CCGUI_CODEX_HISTORY_RECOVERY_FAILED", "CCGUI_FOLLOWUP_CHANGED"])(
    "retries the restored images and text before a later queued prompt after %s",
    async error => {
      const get = useChatStore.getState;
      const tab = { ...TAB, engine: error.includes("CODEX") ? "codex" : "claude" };
      const key = sessionKey(tab.engine, tab.sessionId, WS);
      useChatStore.setState({ active: tab, openTabs: [tab], activeEngine: tab.engine,
        bySession: { [key]: EMPTY_SESSION }, streamingByKey: {} });
      const send = vi.mocked(ipc.sendMessage);
      send.mockImplementationOnce(async () => {
        get().queueMessage("B", []);
        throw Error(error);
      });
      expect(await get().send("A", ["a.png"])).toBe(false);
      expect(get().drafts[key]).toBe("A");
      expect(get().composerAttachments[key].images).toEqual(["a.png"]);
      const text = get().drafts[key];
      const images = get().composerAttachments[key].images;
      get().setDraft(key, "");
      get().setComposerAttachments(key, null);
      expect(await get().send(text, images)).toBe(true);
      expect(send).toHaveBeenCalledTimes(2);
      expect(send).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: "A", imagePaths: ["a.png"] }));
      expect(queueOf(key).map(item => item.text)).toEqual(["B"]);
    },
  );

  it("does not release B or dismiss the uncertain result when the user submits C", async () => {
    const get = useChatStore.getState;
    useChatStore.setState({ bySession: { [KEY]: EMPTY_SESSION }, streamingByKey: {} });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      get().queueMessage("B", []);
      throw Error("CCGUI_FOLLOWUP_DELIVERY_UNKNOWN");
    });
    await get().send("A", []);
    expect(get().bySession[KEY].deliveryUncertain).toBe(true);
    await get().send("C", []);
    expect(get().bySession[KEY].error).toBe(i18n.t("chat.followupDeliveryUnknown"));
    expect(vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.prompt)).not.toContain("B");
    expect(queueOf()[0].text).toBe("B");
    expect([
      get().drafts[KEY], ...queueOf().map(item => item.text),
      ...vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.prompt),
    ]).toContain("C");
  });

  it.each(["launch first", "stop first"])("tracks the current run across two unconfirmed stops (%s)", async timing => {
    const get = useChatStore.getState;
    useChatStore.setState({ bySession: { [KEY]: EMPTY_SESSION }, streamingByKey: {} });
    const launch = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
    const send = vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = get().send("X", []);
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    const id = send.mock.calls[0][0].runId!;
    get().queueMessage("A", []);
    const [target] = queueOf();
    const stop = Promise.withResolvers<boolean>();
    const interrupt = vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise).mockResolvedValue(false);
    const replacement = get().sendQueuedNow(target.id, KEY);
    try {
      await vi.waitFor(() => expect(interrupt).toHaveBeenCalledTimes(1));
      const ack = { runId: id, sessionId: TAB.sessionId };
      if (timing === "launch first") {
        launch.resolve(ack);
        await sending;
      }
      stop.resolve(false);
      expect(await replacement).toBe(false);
      if (timing === "stop first") {
        launch.resolve(ack);
        await sending;
      }
      expect(send).toHaveBeenCalledTimes(1);
      expect(queueOf()).toMatchObject([target]);
      expect(runRouting.get(id)).toBe(KEY);
      expect(get().bySession[KEY].streaming).toBe(true);
      deliver!([{ ...TAB, runId: id, kind: "done", data: {}, seq: 1 }]);
      expect(get().bySession[KEY].streaming).toBe(false);
      expect(runRouting.has(id)).toBe(false);
      expect(queueOf()).toMatchObject([target]);
      expect(send).toHaveBeenCalledTimes(1);
    } finally {
      launch.resolve({ runId: id, sessionId: TAB.sessionId });
      stop.resolve(false);
      await Promise.all([sending, replacement]);
      interrupt.mockReset();
    }
  });

  it("follows the selected row into the assigned session while waiting for Stop", async () => {
    const get = useChatStore.getState;
    const draft = { ...TAB, engine: "codex", sessionId: null };
    const initial = sessionKey(draft.engine, null, WS);
    const assigned = "assigned-while-stopping";
    const native = sessionKey(draft.engine, assigned, WS);
    useChatStore.setState({ active: draft, openTabs: [draft], activeEngine: draft.engine,
      streamingByKey: {}, bySession: {} });
    const launch = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
    const send = vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = get().send("X", []);
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    const id = send.mock.calls[0][0].runId!;
    get().queueMessage("A", []);
    get().queueMessage("B", ["b.png"]);
    const [a, b] = queueOf(initial);
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const replacement = get().sendQueuedNow(b.id, initial);
    try {
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(id));
      launch.resolve({ runId: id, sessionId: assigned });
      await sending;
      expect(runRouting.get(id)).toBe(native);
    } finally {
      launch.resolve({ runId: id, sessionId: assigned });
      stop.resolve(true);
      await sending;
    }
    expect(await replacement).toBe(true);
    expect(send).toHaveBeenCalledTimes(2);
    expect(send).toHaveBeenLastCalledWith(expect.objectContaining({
      ...draft, sessionId: assigned, prompt: b.text, imagePaths: b.images,
    }));
    expect(queueOf(native)).toMatchObject([a]);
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
