import { beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "mock-run", sessionId: null })),
    interruptSession: vi.fn(async () => true),
    bindSessionProviderIfAbsent: vi.fn(async () => true),
    rememberSessionProvider: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

if (!globalThis.localStorage) {
  const memory = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (k: string) => memory.get(k) ?? null,
      setItem: (k: string, v: string) => void memory.set(k, String(v)),
      removeItem: (k: string) => void memory.delete(k),
      clear: () => memory.clear(),
    },
  });
}

const { ipc } = await import("@/lib/ipc");
const { useChatStore } = await import("./store");
const { handleEngineEvents, interruptingRunTerminals, settledRuns } = await import("./store/engine-events");
type EngineEventDeps = import("./store/engine-events").EngineEventDeps;
const { sessionKey } = await import("./store/persistence");
const { EMPTY_SESSION, flushPendingStreams, runRouting, stoppingRuns } = await import("./store/stream");

function deps(): EngineEventDeps {
  return {
    set: useChatStore.setState,
    get: useChatStore.getState,
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };
}

function ev(
  runId: string,
  kind: EngineEventPayload["kind"],
  seq: number,
  data: unknown,
  sessionId: string | null,
): EngineEventPayload {
  return { runId, sessionId, engine: "codex", seq, kind, data };
}

function resetStore() {
  localStorage.clear();
  vi.clearAllMocks();
  runRouting.clear();
  stoppingRuns.clear();
  settledRuns.clear();
  interruptingRunTerminals.clear();
  useChatStore.setState({
    openTabs: [],
    active: null,
    activeEngine: "codex",
    providers: {},
    sessions: [],
    models: {},
    efforts: {},
    bySession: {},
    streamingByKey: {},
    unseen: {},
    drafts: {},
  });
}

async function sendWithEarlyEvents(sessionId: string | null, emit: (runId: string) => void) {
  const ack = Promise.withResolvers<void>();
  const backendId = (requested: string) => `${requested}-backend`;
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
    await ack.promise;
    return { runId: backendId(runId!), sessionId };
  });
  const sending = useChatStore.getState().send("hello", []);
  try {
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const backendRunId = backendId(vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!);
    emit(backendRunId);
    return backendRunId;
  } finally {
    ack.resolve();
    await sending;
  }
}

describe("engine events ownership regressions", () => {
  beforeEach(resetStore);

  it.each([false, true])("adopts only the stopped launch's identity after a null ACK (backend chose run id: %s)", async (remapped) => {
    const ws = "/tmp/ws-stop-id";
    const pending = sessionKey("codex", null, ws);
    const native = sessionKey("codex", "stopped-id", ws);
    useChatStore.setState({ providers: { codex: "A" }, models: { codex: "A-model" } });
    useChatStore.getState().startNewChat(ws, "codex");
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({
      runId: remapped ? `${runId}-backend` : runId!, sessionId: null,
    }));
    await useChatStore.getState().send("first", []);
    const requested = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    const old = remapped ? `${requested}-backend` : requested;
    const detached = `launch:${requested}:${pending}`;
    handleEngineEvents([ev(old, "delta", 1, "prefix", null)], deps());

    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const stopping = useChatStore.getState().interrupt();
    const handlers = { ...deps(), drainQueue: vi.fn(), upsertSessionMeta: vi.fn(), cancelSubagentStatusRefresh: vi.fn() };
    const queue = [{ id: "next", text: "queued", images: [], queuedAt: 1 }];
    const assertRetry = () => {
      const retry = vi.mocked(ipc.sendMessage).mock.calls[1][0].runId!;
      const state = useChatStore.getState();
      expect(state.active).toMatchObject({ sessionId: null, launchId: retry });
      expect(state.openTabs).toEqual([state.active]);
      expect(state.bySession[pending]).toMatchObject({ activeRunId: retry, streaming: true, interrupted: false, queue });
      expect(state.bySession[pending].messages.map(m => m.text)).toEqual(["retry"]);
      expect(state.streamingByKey).toEqual({ [pending]: true });
      expect(state.drafts[pending]).toBe("draft");
      expect(runRouting.get(retry)).toBe(pending);
    };
    try {
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(old));
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({ runId: runId!, sessionId: null }));
      await useChatStore.getState().send("retry", []);
      useChatStore.setState(s => ({
        bySession: { ...s.bySession, [pending]: { ...s.bySession[pending], queue } },
        drafts: { [pending]: "draft" },
      }));
      expect(runRouting.get(old)).toBe(detached);
      const identity = ev(old, "session", 2, "stopped-id", remapped ? null : "stopped-id");
      handleEngineEvents([
        ev(old, "delta", 1, "late text", null),
        identity,
        ev(old, "message", 3, { role: "assistant", text: "late snapshot" }, "stopped-id"),
        ev(old, "done", 4, {}, "stopped-id"),
        ev(old, "error", 5, "late error", "stopped-id"),
      ], handlers);
      flushPendingStreams(useChatStore.setState);
      const state = useChatStore.getState();
      expect(state.bySession[detached]).toBeUndefined();
      expect(state.bySession[native]?.messages.map(m => m.text)).toEqual(["first", "prefix"]);
      expect(state.bySession[native]).toMatchObject({ interrupted: true, streaming: false, activeProvider: "A", error: null });
      expect(state.bySession[native].observedTurn).toBeUndefined();
      expect(runRouting.get(old)).toBe(native);
      expect(settledRuns.has(old)).toBe(false);
      assertRetry();
      if (remapped) {
        handleEngineEvents([identity, ev(old, "session", 6, "different", "different")], handlers);
        expect(useChatStore.getState().bySession[native]).toBe(state.bySession[native]);
        expect(useChatStore.getState().bySession["codex/different"]).toBeUndefined();
      }
      expect(handlers.upsertSessionMeta).toHaveBeenCalledTimes(1);
      expect(handlers.cancelSubagentStatusRefresh).not.toHaveBeenCalled();
      expect(handlers.drainQueue).not.toHaveBeenCalled();
      expect(ipc.bindSessionProviderIfAbsent).toHaveBeenCalledExactlyOnceWith("codex", "stopped-id", "A", "A-model");
      expect(ipc.rememberSessionProvider).not.toHaveBeenCalled();
      expect(ipc.rememberSessionModel).not.toHaveBeenCalled();
    } finally {
      stop.resolve(true);
      await stopping;
    }
    expect(runRouting.has(old)).toBe(false);
    expect(useChatStore.getState().bySession[native].settledRunIds).toContain(old);
    expect(useChatStore.getState().bySession[native].activeRunId).toBeUndefined();
    assertRetry();
    const retry = vi.mocked(ipc.sendMessage).mock.calls[1][0].runId!;
    handleEngineEvents([ev(retry, "delta", 1, "new reply", null), ev(retry, "done", 2, {}, null)], handlers);
    expect(useChatStore.getState().bySession[pending].messages.at(-1)?.text).toBe("new reply");
    expect(handlers.drainQueue).toHaveBeenCalledExactlyOnceWith(pending, retry);
  });

  it("rejects malformed, foreign and misrouted identities while Stop owns the pending tab", async () => {
    const ws = "/tmp/ws-stop-owner";
    const pending = sessionKey("codex", null, ws);
    useChatStore.getState().startNewChat(ws, "codex");
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({ runId: runId!, sessionId: null }));
    await useChatStore.getState().send("first", []);
    const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const stopping = useChatStore.getState().interrupt();
    try {
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(runId));
      const identity = ev(runId, "session", 1, "native", "native");
      useChatStore.setState(s => ({
        bySession: { ...s.bySession, "codex/busy": { ...EMPTY_SESSION, activeRunId: "other", streaming: true } },
        streamingByKey: { "codex/busy": true },
      }));
      const before = useChatStore.getState().bySession;
      stoppingRuns.add("foreign");
      runRouting.set("foreign", pending);
      handleEngineEvents([
        { ...identity, runId: "foreign" },
        { ...identity, engine: "claude" },
        { ...identity, sessionId: "other" },
        { ...identity, sessionId: "busy", data: "busy" },
        ...[null, 123, "", "  ", "invalid/id", "界".repeat(86)].map(data => ({ ...identity, data, sessionId: null })),
      ], deps());
      expect(useChatStore.getState().bySession).toBe(before);
      expect(runRouting.get(runId)).toBe(pending);
      expect(ipc.bindSessionProviderIfAbsent).not.toHaveBeenCalled();
      handleEngineEvents([identity], deps());
      expect(useChatStore.getState().active?.sessionId).toBe("native");
      expect(useChatStore.getState().bySession["codex/native"]).toMatchObject({ streaming: false, interrupted: true });
      expect(useChatStore.getState().bySession["codex/busy"]).toBe(before["codex/busy"]);
      expect(useChatStore.getState().streamingByKey).toEqual({ "codex/busy": true });
    } finally {
      stoppingRuns.delete("foreign");
      runRouting.delete("foreign");
      stop.resolve(true);
      await stopping;
    }
  });

  it("settles an observed continuation after this client stopped the previous turn", async () => {
    const ws = "/tmp/ws-stop";
    const native = sessionKey("codex", "tid-stop", ws);
    useChatStore.getState().startNewChat(ws);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "pc-run-1", sessionId: null });
    await useChatStore.getState().send("first", []);
    handleEngineEvents([ev("pc-run-1", "session", 1, "tid-stop", "tid-stop")], deps());
    expect(useChatStore.getState().bySession[native]?.streaming).toBe(true);

    await useChatStore.getState().interrupt();
    expect(useChatStore.getState().bySession[native]?.streaming).toBe(false);

    // The phone continues the same session with a fresh run id.
    handleEngineEvents([ev("phone-run-2", "delta", 1, "hello", "tid-stop")], deps());
    expect(useChatStore.getState().bySession[native]?.streaming).toBe(true);

    handleEngineEvents([ev("phone-run-2", "done", 2, { usage: null }, "tid-stop")], deps());
    expect(useChatStore.getState().bySession[native]?.streaming).toBe(false);
    expect(useChatStore.getState().streamingByKey[native]).toBeUndefined();
  });

  it("drops late text from a stopped run while a retry owns the session", async () => {
    const ws = "/tmp/ws-retry";
    const native = sessionKey("codex", "tid-retry", ws);
    useChatStore.getState().startNewChat(ws);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "old-run", sessionId: null });
    await useChatStore.getState().send("first", []);
    handleEngineEvents([ev("old-run", "session", 1, "tid-retry", "tid-retry")], deps());

    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const stopping = useChatStore.getState().interrupt(null, "old-run");
    try {
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledTimes(1));

      vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "new-run", sessionId: null });
      await useChatStore.getState().send("retry", []);

      // Late OLD text from the stopped run lands before the stop IPC resolves.
      handleEngineEvents([ev("old-run", "delta", 2, "OLD", "tid-retry")], deps());
    } finally {
      stop.resolve(true);
      await stopping;
    }
    handleEngineEvents([ev("old-run", "delta", 3, "OLD2", "tid-retry")], deps());

    handleEngineEvents([ev("new-run", "delta", 1, "NEW", "tid-retry")], deps());
    handleEngineEvents([ev("new-run", "done", 2, { usage: null }, "tid-retry")], deps());

    const assistant = (useChatStore.getState().bySession[native]?.messages ?? [])
      .filter((m) => m.role === "assistant")
      .map((m) => m.text)
      .join("");
    expect(assistant).toBe("NEW");
  });

  it("keeps the pending turn visible when backend events use a different run id", async () => {
    const ws = "/tmp/ws-early";
    const pending = sessionKey("codex", null, ws);
    const native = sessionKey("codex", "tid-early", ws);
    useChatStore.getState().startNewChat(ws);
    const backendRunId = await sendWithEarlyEvents(null, (runId) => {
      handleEngineEvents(
        [
          ev(runId, "session", 1, "tid-early", "tid-early"),
          ev(runId, "message", 2, { role: "assistant", text: "hi there" }, "tid-early"),
        ],
        deps(),
      );
    });
    handleEngineEvents([ev(backendRunId, "done", 3, { usage: null }, "tid-early")], deps());

    const s = useChatStore.getState();
    expect(s.bySession[pending]).toBeUndefined();
    expect(s.bySession[native]?.streaming).toBe(false);
    expect(s.streamingByKey[pending]).toBeUndefined();
    expect((s.bySession[native]?.messages ?? []).some((m) => m.role === "user")).toBe(true);
  });

  it("does not route a finished turn back to pending when backend uses a different run id", async () => {
    const ws = "/tmp/ws-early-done";
    const pending = sessionKey("codex", null, ws);
    useChatStore.getState().startNewChat(ws);
    const backendRunId = await sendWithEarlyEvents(null, (runId) => {
      handleEngineEvents(
        [
          ev(runId, "session", 1, "tid-early-done", "tid-early-done"),
          ev(runId, "message", 2, { role: "assistant", text: "complete" }, "tid-early-done"),
          ev(runId, "done", 3, { usage: null }, "tid-early-done"),
        ],
        deps(),
      );
    });

    expect(runRouting.has(backendRunId)).toBe(false);
    handleEngineEvents([ev(backendRunId, "warn", 4, "shutdown notice", "tid-early-done")], deps());
    expect(useChatStore.getState().bySession[pending]).toBeUndefined();
    expect(useChatStore.getState().streamingByKey).toEqual({});
  });

  it("reconciles a backend-chosen run id emitted during sendMessage", async () => {
    const ws = "/tmp/ws-early-invoke";
    const pending = sessionKey("codex", null, ws);
    useChatStore.getState().startNewChat(ws);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async (args) => {
      const backendRunId = `${args.runId!}-chosen`;
      handleEngineEvents(
        [
          ev(backendRunId, "message", 1, { role: "assistant", text: "快 🧪" }, null),
          ev(backendRunId, "done", 2, { usage: null }, null),
        ],
        deps(),
      );
      return { runId: backendRunId, sessionId: null };
    });
    await useChatStore.getState().send("hello", []);
    const s = useChatStore.getState();
    expect(s.bySession[pending]?.messages.at(-1)?.text).toBe("快 🧪");
    expect(s.bySession[pending]?.streaming).toBe(false);
    expect(s.bySession[pending]?.activeRunId).toBeUndefined();
    expect(s.streamingByKey).toEqual({});
    expect(runRouting.size).toBe(0);
  });

  it("reconciles backend-chosen run events that beat the send response", async () => {
    const ws = "/tmp/ws-early-invoke-native";
    const pending = sessionKey("codex", null, ws);
    const native = sessionKey("codex", "tid-invoke-native", ws);
    useChatStore.getState().startNewChat(ws);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async (args) => {
      const backendRunId = `${args.runId!}-chosen`;
      handleEngineEvents(
        [
          ev(backendRunId, "session", 1, "tid-invoke-native", "tid-invoke-native"),
          ev(backendRunId, "message", 2, { role: "assistant", text: "hi there" }, "tid-invoke-native"),
        ],
        deps(),
      );
      return { runId: backendRunId, sessionId: null };
    });
    await useChatStore.getState().send("hello", []);
    const s = useChatStore.getState();
    expect(s.bySession[pending]).toBeUndefined();
    expect(s.bySession[native]?.streaming).toBe(true);
    expect(s.bySession[native]?.messages.at(-1)?.text).toBe("hi there");
  });

  it("reconciles backend-chosen early events when sendMessage returns the native id", async () => {
    const ws = "/tmp/ws-early-ack-native";
    const pending = sessionKey("codex", null, ws);
    const native = sessionKey("codex", "tid-ack-native", ws);
    useChatStore.getState().startNewChat(ws);
    const backendRunId = await sendWithEarlyEvents("tid-ack-native", (runId) => {
      handleEngineEvents(
        [
          ev(runId, "session", 1, "tid-ack-native", "tid-ack-native"),
          ev(runId, "message", 2, { role: "assistant", text: "hi there" }, "tid-ack-native"),
        ],
        deps(),
      );
    });

    const s = useChatStore.getState();
    expect(s.bySession[pending]).toBeUndefined();
    expect(s.bySession[native]?.streaming).toBe(true);
    expect(s.bySession[native]?.messages.at(-1)?.text).toBe("hi there");

    handleEngineEvents([ev(backendRunId, "done", 3, { usage: null }, "tid-ack-native")], deps());
    expect(useChatStore.getState().bySession[native]?.streaming).toBe(false);
    expect(useChatStore.getState().bySession[native]?.activeRunId).toBeUndefined();
  });

  it("settles a backend-chosen run whose early error beats the send response", async () => {
    const ws = "/tmp/ws-early-error";
    const pending = sessionKey("codex", null, ws);
    useChatStore.getState().startNewChat(ws);
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async (args) => {
      const backendRunId = `${args.runId!}-chosen`;
      handleEngineEvents([ev(backendRunId, "error", 1, "early failure", null)], deps());
      return { runId: backendRunId, sessionId: null };
    });
    await useChatStore.getState().send("hello", []);
    const s = useChatStore.getState();
    expect(s.bySession[pending]?.error).toBe("early failure");
    expect(s.bySession[pending]?.streaming).toBe(false);
    expect(s.streamingByKey).toEqual({});
    expect(runRouting.size).toBe(0);
  });

  it("settles an observed continuation error after this client stopped the previous turn", async () => {
    const ws = "/tmp/ws-stop-error";
    const native = sessionKey("codex", "tid-stop-error", ws);
    useChatStore.getState().startNewChat(ws);
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "pc-run-e", sessionId: null });
    await useChatStore.getState().send("first", []);
    handleEngineEvents([ev("pc-run-e", "session", 1, "tid-stop-error", "tid-stop-error")], deps());
    await useChatStore.getState().interrupt();

    handleEngineEvents([ev("phone-run-e", "delta", 1, "partial", "tid-stop-error")], deps());
    expect(useChatStore.getState().bySession[native]?.streaming).toBe(true);
    handleEngineEvents([ev("phone-run-e", "error", 2, "boom", "tid-stop-error")], deps());
    expect(useChatStore.getState().bySession[native]?.streaming).toBe(false);
    expect(useChatStore.getState().streamingByKey[native]).toBeUndefined();
  });

  it("isolates a foreign run from a pending send on the same session", async () => {
    const ws = "/tmp/ws-isolation";
    const native = sessionKey("codex", "tid-isolation", ws);
    const tab = { engine: "codex", sessionId: "tid-isolation", workspacePath: ws };
    useChatStore.setState({
      active: tab,
      openTabs: [tab],
      bySession: { [native]: { ...EMPTY_SESSION } },
      streamingByKey: {},
    });
    const backendRunId = await sendWithEarlyEvents("tid-isolation", (runId) => {
      handleEngineEvents(
        [
          ev(runId, "session", 1, "tid-isolation", "tid-isolation"),
          ev(runId, "delta", 2, "MINE", "tid-isolation"),
        ],
        deps(),
      );
      // Another client starts a run on the same session while our send is pending.
      handleEngineEvents(
        [
          ev("foreign-run", "delta", 1, "FOREIGN", "tid-isolation"),
          ev("foreign-run", "message", 2, { role: "assistant", text: "FOREIGNMSG" }, "tid-isolation"),
          ev("foreign-run", "done", 3, { usage: null }, "tid-isolation"),
        ],
        deps(),
      );
    });
    handleEngineEvents([ev(backendRunId, "done", 4, { usage: null }, "tid-isolation")], deps());

    const assistant = (useChatStore.getState().bySession[native]?.messages ?? [])
      .filter((m) => m.role === "assistant")
      .map((m) => m.text)
      .join("");
    expect(assistant).toBe("MINE");
    expect(useChatStore.getState().bySession[native]?.streaming).toBe(false);
  });
});
