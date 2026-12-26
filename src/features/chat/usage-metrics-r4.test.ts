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
const { handleEngineEvents, hasRunGenerationMetrics, settleOrphanedRuns } = await import("./store/engine-events");
const { turnPerformance } = await import("./components/turn-performance");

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

  const deps = {
    get: useChatStore.getState,
    set: useChatStore.setState,
    drainQueue: () => {},
    markUnseenIfBackground: () => {},
    upsertSessionMeta: () => {},
  };

  it.each(["error", "interrupt", "orphan"] as const)("releases keyed metrics on %s", async (end) => {
    const runId = `metrics-${end}`;
    const base = { engine: ENGINE, runId, sessionId: SESSION };
    handleEngineEvents([{
      ...base, seq: 1, kind: "usage", genMs: 100,
      data: { usage_step_id: "a", input_tokens: 10, output_tokens: 10 },
    }], deps);
    expect(hasRunGenerationMetrics(runId)).toBe(true);
    if (end === "orphan") settleOrphanedRuns(deps.set, [[runId, KEY]]);
    else if (end === "interrupt") await useChatStore.getState().interrupt(TAB, runId);
    else handleEngineEvents([{ ...base, seq: 2, kind: "error", data: "failed" }], deps);
    expect(hasRunGenerationMetrics(runId)).toBe(false);
    expect(useChatStore.getState().bySession[KEY].turnUsage).toBeNull();
  });

  it.each(["done", "error", "interrupt", "orphan"] as const)(
    "keeps a newer run's live usage when the previous run ends via %s", async (end) => {
      const first = { engine: ENGINE, runId: `first-${end}`, sessionId: SESSION };
      const second = { ...first, runId: `second-${end}` };
      const data = { usage_step_id: "a", input_tokens: 10, output_tokens: 10 };
      handleEngineEvents([
        { ...first, seq: 1, kind: "usage", genMs: 100, data },
        { ...second, seq: 1, kind: "usage", genMs: 200, data: { ...data, output_tokens: 30 } },
      ], deps);
      const live = useChatStore.getState().bySession[KEY].turnUsage;
      expect(live).toMatchObject({ output_tokens: 30 });
      if (end === "orphan") settleOrphanedRuns(deps.set, [[first.runId, KEY]]);
      else if (end === "interrupt") await useChatStore.getState().interrupt(TAB, first.runId);
      else handleEngineEvents([{ ...first, seq: 2, kind: end, data: end === "done" ? {} : "failed" }], deps);
      expect(hasRunGenerationMetrics(first.runId)).toBe(false);
      expect(hasRunGenerationMetrics(second.runId)).toBe(true);
      expect(useChatStore.getState().bySession[KEY].turnUsage).toBe(live);
      handleEngineEvents([{ ...second, seq: 2, kind: "done", data: {} }], deps);
      expect(useChatStore.getState().bySession[KEY].turnUsage).toBeNull();
    },
  );

  it.each([
    { firstMs: 100, secondMs: 200, expected: 300 },
    { firstMs: undefined, secondMs: 200, expected: undefined },
    { firstMs: 100, secondMs: undefined, expected: undefined },
  ])("requires timing for new output in each revision ($firstMs, $secondMs)", ({ firstMs, secondMs, expected }) => {
    const base = { engine: "opencode", runId: `timing-${firstMs}-${secondMs}`, sessionId: SESSION };
    const key = sessionKey(base.engine, SESSION, WS);
    const first = { usage_step_id: "a", input_tokens: 10, output_tokens: 10, cache_read_input_tokens: 90 };
    const second = { usage_step_id: "a", input_tokens: 90, output_tokens: 20 };
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "reply" },
      { ...base, seq: 2, kind: "usage", genMs: firstMs, data: first },
      { ...base, seq: 3, kind: "usage", genMs: secondMs, data: second },
      { ...base, seq: 4, kind: "done", data: { usage: second } },
    ], deps);
    const reply = useChatStore.getState().bySession[key].messages.at(-1)!;
    expect(reply.generationMs).toBe(expected);
    expect(reply.usage).toMatchObject({ output_tokens: 20 });
    expect(reply.usage).not.toHaveProperty("cache_read_input_tokens");
    expect(reply.cacheReadReported).toBe(false);
  });

  it.each([
    { name: "revised", secondId: "a", initialRead: 90, output: 20, cache: 10 },
    { name: "distinct", secondId: "b", initialRead: 90, output: 30, cache: 50 },
    { name: "repaired cache", secondId: "a", initialRead: undefined, output: 20, cache: 10 },
    { name: "incomplete cache", secondId: "b", initialRead: undefined, output: 30, cache: null },
  ])("accounts for $name OpenCode steps and ignores the final untimed echo", ({
    name, secondId, initialRead, output, cache,
  }) => {
    const base = { engine: "opencode", runId: `metrics-${name}`, sessionId: SESSION };
    const key = sessionKey(base.engine, SESSION, WS);
    const first = {
      usage_step_id: "a", input_tokens: 10, output_tokens: 10,
      ...(initialRead != null && { cache_read_input_tokens: initialRead }),
    };
    const second = { usage_step_id: secondId, input_tokens: 90, output_tokens: 20, cache_read_input_tokens: 10 };
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "reply" },
      { ...base, seq: 2, kind: "usage", genMs: 100, data: first },
      { ...base, seq: 3, kind: "usage", genMs: 200, data: second },
    ], deps);
    expect(useChatStore.getState().bySession[key].turnUsage).toMatchObject({ output_tokens: output });
    expect(hasRunGenerationMetrics(base.runId)).toBe(true);
    handleEngineEvents([{ ...base, seq: 4, kind: "done", data: { usage: second } }], deps);
    const reply = useChatStore.getState().bySession[key].messages.at(-1)!;
    expect(reply.usage).toMatchObject({ output_tokens: output });
    expect(reply).toMatchObject({ generationOutputTokens: output, generationMs: 300 });
    const metrics = turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported, reply.generationOutputTokens);
    expect(metrics.tokensPerSecond).toBeCloseTo(output === 20 ? 66.7 : 100, 1);
    expect(metrics.cacheHitPercent).toBe(cache);
    expect(hasRunGenerationMetrics(base.runId)).toBe(false);
  });

  it("replaces an earlier usage report with the same usage_step_id instead of double-counting", () => {
    const runId = "usage-rev-run";
    routeRun(runId, KEY);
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
          genMs: 100,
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
          genMs: 200,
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
          genMs: 100,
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

    const reply = useChatStore.getState().bySession[KEY].messages.at(-1)!;
    const lastUsage = reply.usage as Record<string, unknown> | undefined;
    expect(lastUsage?.input_tokens).toBe(170);
    expect(lastUsage?.output_tokens).toBe(40);
    expect(lastUsage?.cache_read_input_tokens).toBe(80);
    expect(lastUsage?.model_context_window).toBe(128000);
    const metrics = turnPerformance(reply.usage, reply.generationMs, reply.cacheReadReported, reply.generationOutputTokens);
    expect(metrics.tokensPerSecond).toBe(100);
    expect(metrics.cacheHitPercent).toBe(32);
  });
});
