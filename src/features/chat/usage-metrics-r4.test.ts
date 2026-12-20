import { beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(),
    interruptSession: vi.fn(async () => true),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    liveRuns: vi.fn(async () => []),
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
      getItem: (key: string) => memory.get(key) ?? null,
      setItem: (key: string, value: string) => void memory.set(key, String(value)),
      removeItem: (key: string) => void memory.delete(key),
      clear: () => memory.clear(),
    },
  });
}

const { ipc } = await import("@/lib/ipc");
const { useChatStore } = await import("./store");
const { sessionKey } = await import("./store/persistence");
const { EMPTY_SESSION, rememberSettledRun, routeRun, runRouting, settledRuns, untrackRun } =
  await import("./store/stream");
const { handleEngineEvents } = await import("./store/engine-events");

const WS = "/tmp/ws";
const ENGINE = "claude";
const SESSION = "late-ack";
const KEY = sessionKey(ENGINE, SESSION, WS);
const TAB = { engine: ENGINE, sessionId: SESSION, workspacePath: WS };
const LATE_RUN = "backend-late-run";
const CONCURRENT_RUN = "concurrent-run";

function resetStore() {
  localStorage.clear();
  for (const id of runRouting.keys()) untrackRun(id);
  runRouting.clear();
  settledRuns.clear();
  vi.mocked(ipc.interruptSession).mockClear();
  vi.mocked(ipc.sendMessage).mockReset();
  vi.mocked(ipc.sendMessage).mockImplementation(async ({ runId }) => ({
    runId: runId!, sessionId: SESSION,
  }));
  useChatStore.setState({
    openTabs: [TAB], active: TAB, activeEngine: ENGINE,
    models: {}, providers: {}, efforts: {},
    bySession: { [KEY]: { ...EMPTY_SESSION } },
    streamingByKey: {}, unseen: {}, drafts: {},
  });
}

function markBackendSettled(kind: "done" | "error", error: string | null = null) {
  useChatStore.setState((state) => {
    const session = state.bySession[KEY] ?? EMPTY_SESSION;
    return {
      bySession: {
        ...state.bySession,
        [KEY]: {
          ...session,
          messages: [...session.messages, { seq: session.messages.length + 1, role: "assistant" as const, text: "early reply", ts: null }],
          streaming: true,
          error,
          settledRunIds: rememberSettledRun(session, LATE_RUN),
        },
      },
      streamingByKey: { ...state.streamingByKey, [KEY]: true },
    };
  });
  settledRuns.set(LATE_RUN, { kind, sessionId: SESSION });
}

describe("late backend acknowledgement after an early terminal", () => {
  beforeEach(resetStore);

  it.each(["done", "error"] as const)(
    "retires P and R and restores idle after early text + %s under R",
    async (kind) => {
      const earlyError = kind === "error" ? "early failure" : null;
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
        expect(runRouting.get(runId!)).toBe(KEY);
        markBackendSettled(kind, earlyError);
        return { runId: LATE_RUN, sessionId: SESSION };
      });

      await useChatStore.getState().send("hello", []);
      const provisional = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
      const state = useChatStore.getState();
      expect(runRouting.has(provisional)).toBe(false);
      expect(runRouting.has(LATE_RUN)).toBe(false);
      expect(state.bySession[KEY]?.streaming).toBe(false);
      expect(state.streamingByKey[KEY]).toBeUndefined();
      expect(state.bySession[KEY]?.error).toBe(earlyError);
      expect(state.bySession[KEY]?.messages.at(-1)?.text).toBe("early reply");
      expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    },
  );

  it("drains the queue exactly once after retiring P and R", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      markBackendSettled("done");
      useChatStore.getState().queueMessage("queued", [], undefined, TAB);
      return { runId: LATE_RUN, sessionId: SESSION };
    });

    await useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(vi.mocked(ipc.sendMessage).mock.calls[1][0].prompt).toBe("queued");
    expect(useChatStore.getState().bySession[KEY]?.queue).toEqual([]);
    await Promise.resolve();
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
  });

  it("preserves a genuinely concurrent run when the late ACK retires P and R", async () => {
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
      markBackendSettled("done");
      routeRun(CONCURRENT_RUN, KEY);
      useChatStore.getState().queueMessage("later", [], undefined, TAB);
      return { runId: LATE_RUN, sessionId: SESSION };
    });

    await useChatStore.getState().send("hello", []);
    const provisional = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    const state = useChatStore.getState();
    expect(runRouting.has(provisional)).toBe(false);
    expect(runRouting.has(LATE_RUN)).toBe(false);
    expect(runRouting.get(CONCURRENT_RUN)).toBe(KEY);
    expect(state.bySession[KEY]?.streaming).toBe(true);
    expect(state.streamingByKey[KEY]).toBe(true);
    expect(state.bySession[KEY]?.queue.map((item) => item.text)).toEqual(["later"]);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
  });
});

describe("usage_step_id revision replacement", () => {
  beforeEach(resetStore);

  it("replaces an earlier usage report with the same usage_step_id instead of double-counting", () => {
    const runId = "usage-rev-run";
    routeRun(runId, KEY);
    const deps = {
      get: () => useChatStore.getState(),
      set: useChatStore.setState,
      drainQueue: () => {},
      markUnseenIfBackground: () => {},
      upsertSessionMeta: () => {},
    };
    const base = {
      engine: ENGINE,
      runId,
      sessionId: SESSION,
    };
    handleEngineEvents(
      [
        {
          ...base,
          seq: 1,
          kind: "usage",
          data: {
            input_tokens: 100,
            output_tokens: 20,
            cache_read_input_tokens: 40,
            model_context_window: 128000,
            usage_step_id: "step-1",
          },
        },
        {
          ...base,
          seq: 2,
          kind: "usage",
          data: {
            input_tokens: 120,
            output_tokens: 30,
            cache_read_input_tokens: 60,
            model_context_window: 128000,
            usage_step_id: "step-1",
          },
        },
        {
          ...base,
          seq: 3,
          kind: "usage",
          data: {
            input_tokens: 50,
            output_tokens: 10,
            cache_read_input_tokens: 20,
            usage_step_id: "step-2",
          },
        },
        {
          ...base,
          seq: 4,
          kind: "delta",
          data: "done reply",
        },
        {
          ...base,
          seq: 5,
          kind: "done",
          data: { usage: null },
        },
      ],
      deps,
    );

    const lastUsage = useChatStore.getState().bySession[KEY]?.messages.at(-1)?.usage as Record<string, unknown> | undefined;
    expect(lastUsage?.input_tokens).toBe(170);
    expect(lastUsage?.output_tokens).toBe(40);
    expect(lastUsage?.cache_read_input_tokens).toBe(80);
    expect(lastUsage?.model_context_window).toBe(128000);
  });
});
