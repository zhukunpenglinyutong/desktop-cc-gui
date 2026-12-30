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
const { readRunDisplay } = await import("./store/engine-display");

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

  it.each(["buffer", "row"])("migrates provisional %s and its usage before settlement", async (stage) => {
    const id = "ack-" + stage;
    const deps = {
      get: useChatStore.getState, set: useChatStore.setState,
      drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
    };
    let provisional = "";
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      provisional = runId!;
      const base = { runId: provisional, engine: ENGINE, sessionId: SESSION };
      handleEngineEvents([
        { ...base, seq: 1, kind: "usage", genMs: 200, data: { input: 10, output: 7, cacheRead: 0 } },
        { ...base, seq: 2, kind: stage === "buffer" ? "delta" : "message",
          data: stage === "buffer" ? "response" : { role: "assistant", text: "response" } },
      ], deps);
      return { runId: id, sessionId: SESSION };
    });
    expect(await useChatStore.getState().send("hello", [])).toBe(true);
    handleEngineEvents([
      { runId: id, engine: ENGINE, sessionId: SESSION, seq: 3, kind: "done", data: {} },
      { runId: provisional, engine: ENGINE, sessionId: SESSION, seq: 4, kind: "delta", data: "late" },
    ], deps);
    const session = useChatStore.getState().bySession[KEY];
    expect(session.messages.at(-1)).toMatchObject({
      text: "response", runId: id, generationMs: 200, usage: { output_tokens: 7 },
    });
    expect(session.messages.some(row => row.live)).toBe(false);
    expect(session.streaming).toBe(false);
    expect(hasRunGenerationMetrics(provisional)).toBe(false);
  });

  it.each(["failed", "settled"])("retires buffered provisional output on a %s acknowledgement", async kind => {
    const deps = {
      get: useChatStore.getState, set: useChatStore.setState,
      drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
    };
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      const base = { runId: runId!, engine: ENGINE, sessionId: SESSION };
      handleEngineEvents([
        { ...base, seq: 1, kind: "usage", genMs: 200, data: { input: 10, output: 7 } },
        { ...base, seq: 2, kind: "delta", data: "partial" },
      ], deps);
      if (kind === "failed") throw new Error("launch failed");
      markBackendSettled("done");
      return { runId: LATE_RUN, sessionId: SESSION };
    });
    await useChatStore.getState().send("hello", []);
    const provisional = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    const session = useChatStore.getState().bySession[KEY];
    expect(session.messages.find(row => row.text === "partial")).toMatchObject({ live: false });
    expect(session.streaming).toBe(false);
    expect(session.turnUsage).toBeNull();
    expect(hasRunGenerationMetrics(provisional)).toBe(false);
  });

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

  it.each(["done", "error"] as const)("releases C on late B ACK after %s while A is stopping", async kind => {
    const ack = Promise.withResolvers<boolean>();
    const chat = useChatStore.getState();
    await chat.send("A", []);
    const a = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    vi.mocked(ipc.interruptSession).mockImplementation(id => id === a ? ack.promise : Promise.resolve(true));
    const stop = chat.interrupt();
    try {
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
        markBackendSettled(kind);
        chat.queueMessage("C", []);
        return { runId: LATE_RUN, sessionId: SESSION };
      });
      await chat.send("B", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(3));
      expect(useChatStore.getState().bySession[KEY].streaming).toBe(true);
    } finally {
      ack.resolve(true);
      await stop;
    }
    const c = vi.mocked(ipc.sendMessage).mock.calls[2][0].runId!;
    handleEngineEvents([{ runId: c, engine: ENGINE, sessionId: SESSION, seq: 1, kind: "done", data: {} }], {
      get: useChatStore.getState, set: useChatStore.setState,
      drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
    });
    const state = useChatStore.getState();
    expect(vi.mocked(ipc.sendMessage).mock.calls.map(([input]) => input.prompt)).toEqual(["A", "B", "C"]);
    expect(state.bySession[KEY]).toMatchObject({ streaming: false, turnStartedAt: null, queue: [] });
    expect(state.streamingByKey[KEY]).toBeUndefined();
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

  it.each((["done", "error"] as const).flatMap(kind =>
    [true, false].map(olderFirst => ({ kind, olderFirst }))),
  )("keeps A's $kind separate from tool-only B (A first=$olderFirst)", ({ kind, olderFirst }) => {
    const a = { engine: ENGINE, sessionId: SESSION, runId: `older-${kind}-${olderFirst}` };
    const b = { ...a, runId: `newer-${kind}-${olderFirst}` };
    const low = { model: "model-a", effort: "low" };
    const high = { model: "model-b", effort: "high" };
    const billA = { input_tokens: 40, output_tokens: 8 };
    const billB = { input_tokens: 200, output_tokens: 30 };
    handleEngineEvents([
      { ...a, seq: 1, kind: "launch", data: low },
      { ...a, seq: 2, kind: "delta", data: "答复🙂" },
      { ...a, seq: 3, kind: "served", data: { model: "served-a" } },
      { ...a, seq: 4, kind: "message", data: { role: "tool", text: "Read" } },
      { ...a, seq: 5, kind: "delta", data: "·" },
      { ...b, seq: 1, kind: "launch", data: high },
      { ...b, seq: 2, kind: "message", data: { role: "tool", text: "Write" } },
      { ...b, seq: 3, kind: "usage", genMs: 300, data: billB },
    ], deps);
    const finishA = () => handleEngineEvents([
      ...(kind === "error" ? [{ ...a, seq: 6, kind: "usage" as const, genMs: 80, data: billA }] : []),
      { ...a, seq: 7, kind, genMs: kind === "done" ? 80 : undefined,
        data: kind === "done" ? { usage: billA } : "failed" },
    ], deps);
    const finishB = () => handleEngineEvents([{ ...b, seq: 4, kind: "done", data: { usage: billB } }], deps);
    if (olderFirst) {
      finishA();
      expect(useChatStore.getState().bySession[KEY].turnUsage).toMatchObject(billB);
      finishB();
    } else {
      finishB();
      finishA();
    }
    const settled = useChatStore.getState().bySession[KEY];
    expect(settled.usage).toEqual(billB);
    expect(settled.turnUsage).toBeNull();
    const reply = settled.messages[0];
    expect(reply).toMatchObject({
      ...low, runId: a.runId, text: "答复🙂", usage: billA, generationMs: 80,
      responseCheck: { requested: low, served: { model: "served-a" } },
    });
    expect(settled.messages.slice(1).every(row => row.usage === undefined && !row.live)).toBe(true);
    handleEngineEvents([
      { ...a, seq: 8, kind: "turn_resumed", data: null },
      { ...a, seq: 9, kind: "delta", data: "新" },
      { ...a, seq: 10, kind: "turn_resumed", data: null },
      { ...a, seq: 11, kind: "done", genMs: 100, data: { usage: billA } },
    ], deps);
    const resumed = useChatStore.getState().bySession[KEY];
    expect(resumed.messages[0]).toBe(reply);
    const latest = resumed.messages.at(-1)!;
    expect(latest).toMatchObject({ runId: a.runId, text: "新", generationMs: 100 });
    expect(latest.runPhase).toBeGreaterThan(0);
    expect(latest.model).toBeUndefined();
    expect(latest.effort).toBeUndefined();
    expect(latest.responseCheck).toBeUndefined();
    expect(resumed.usage).toEqual(billA);
    for (const { runId } of [a, b]) {
      expect(hasRunGenerationMetrics(runId)).toBe(false);
      expect(readRunDisplay(runId)).toBeUndefined();
    }
  });

  it.each(["kimi", "minimax"])("pairs %s occupancy spans with the bill once across a done echo", engine => {
    const base = { engine, sessionId: SESSION, runId: "split-" + engine };
    const key = sessionKey(engine, SESSION, WS);
    const context = { context_usage: { input_tokens: 120 }, model_context_window: 1000 };
    const usage = { ...context, input_tokens: 100, cache_read_input_tokens: 100, output_tokens: 30 };
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "answer" },
      { ...base, seq: 2, kind: "usage", genMs: 120, data: { context_usage: { input_tokens: 75 } } },
      { ...base, seq: 3, kind: "usage", genMs: 80, data: context },
    ], deps);
    expect(useChatStore.getState().bySession[key]).toMatchObject({
      turnUsage: null, usage: { input_tokens: 120, model_context_window: 1000 },
    });
    handleEngineEvents([
      { ...base, seq: 4, kind: "usage", genMs: 100, data: usage },
      { ...base, seq: 5, kind: "done", data: { usage } },
    ], deps);
    const session = useChatStore.getState().bySession[key];
    expect(session.messages.at(-1)).toMatchObject({
      generationMs: 300, generationOutputTokens: 30, cacheReadReported: true,
      usage: { input_tokens: 100, output_tokens: 30, cache_read_input_tokens: 100 },
    });
    expect(session.usage).toMatchObject({ input_tokens: 120 });
    expect(hasRunGenerationMetrics(base.runId)).toBe(false);
  });

  it.each(["done", "interrupt", "orphan"])("discards pending occupancy timing on %s before resume", async end => {
    const base = { engine: "kimi", sessionId: SESSION, runId: "context-only-" + end };
    const key = sessionKey(base.engine, SESSION, WS);
    const context = { context_usage: { input_tokens: 45, total_tokens: 45 } };
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "first" },
      { ...base, seq: 2, kind: "usage", genMs: 800, data: context },
    ], deps);
    if (end === "interrupt") await useChatStore.getState().interrupt(null, base.runId);
    else if (end === "orphan") settleOrphanedRuns(deps.set, [[base.runId, key]]);
    else handleEngineEvents([{ ...base, seq: 3, kind: "done", data: { usage: context } }], deps);
    expect(hasRunGenerationMetrics(base.runId)).toBe(false);
    expect(readRunDisplay(base.runId)).toBeUndefined();
    const first = useChatStore.getState().bySession[key].messages[0];
    expect(first.usage).toBeUndefined();
    expect(first.generationMs).toBeUndefined();
    handleEngineEvents([
      { ...base, seq: 4, kind: "turn_resumed", data: null },
      { ...base, seq: 5, kind: "delta", data: "second" },
      { ...base, seq: 6, kind: "done", genMs: 200, data: { usage: { output_tokens: 10 } } },
    ], deps);
    const rows = useChatStore.getState().bySession[key].messages;
    expect(rows[0]).toBe(first);
    expect(rows.at(-1)).toMatchObject({ generationMs: 200, generationOutputTokens: 10 });
  });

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

  it.each([
    { name: "terminal correction", output: 20, cache: 10, ms: undefined },
    { name: "cache repair", output: 10, cache: 10, ms: 100 },
  ])("accepts a keyed $name even without additional timing", ({ name, output, cache, ms }) => {
    const base = { engine: "opencode", runId: name, sessionId: SESSION };
    const key = sessionKey(base.engine, SESSION, WS);
    const data = { usage_step_id: "a", input_tokens: 10, output_tokens: 10 };
    const usage = { ...data, input_tokens: 90, output_tokens: output, cache_read_input_tokens: cache };
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "response" },
      { ...base, seq: 2, kind: "usage", genMs: 100, data },
      { ...base, seq: 3, kind: "done", data: { usage } },
    ], deps);
    const session = useChatStore.getState().bySession[key];
    const reply = session.messages.at(-1)!;
    expect(reply.usage).toMatchObject({ output_tokens: output, cache_read_input_tokens: cache });
    expect(reply.generationMs).toBe(ms);
    expect(session.usage).toMatchObject(usage);
  });

  it.each(["empty", "revision"])("does not rewind occupancy on a late %s step", (kind) => {
    const base = { engine: "opencode", runId: "latest-" + kind, sessionId: SESSION };
    const key = sessionKey(base.engine, SESSION, WS);
    const a = { usage_step_id: "a", input: 10, output: 10, cacheRead: 90 };
    const b = { usage_step_id: "b", input: 90, output: 20, cacheRead: 10, model_context_window: 1000 };
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "response" },
      { ...base, seq: 2, kind: "usage", genMs: 100, data: a },
      { ...base, seq: 3, kind: "usage", genMs: 200, data: b },
      { ...base, seq: 4, kind: "usage", data: kind === "empty" ? {} : { ...a, input: 12, model_context_window: 500 } },
      { ...base, seq: 5, kind: "done", data: { usage: kind === "empty" ? b : { ...a, input: 12, model_context_window: 500 } } },
    ], deps);
    const session = useChatStore.getState().bySession[key];
    expect(session.usage).toEqual(b);
    const reply = session.messages.at(-1)!;
    expect(reply.usage).toMatchObject({ input_tokens: kind === "empty" ? 100 : 102, output_tokens: 30 });
    expect(reply.cacheReadReported).toBe(kind !== "empty");
    expect(reply.generationMs).toBe(kind === "empty" ? undefined : 300);
  });

  it.each(["active", "finished"])("keeps a newer %s run's occupancy on an older terminal echo", (stage) => {
    const first = { engine: "opencode", runId: "old-" + stage, sessionId: SESSION };
    const second = { ...first, runId: "new-" + stage };
    const key = sessionKey(first.engine, SESSION, WS);
    const a = { usage_step_id: "a", input: 10, output: 10, model_context_window: 500 };
    const b = { usage_step_id: "b", input: 100, output: 20, model_context_window: 1000 };
    handleEngineEvents([
      { ...first, seq: 1, kind: "delta", data: "old" },
      { ...first, seq: 2, kind: "usage", genMs: 100, data: a },
      { ...second, seq: 1, kind: "usage", genMs: 200, data: b },
    ], deps);
    const finish = () => handleEngineEvents([{ ...second, seq: 2, kind: "done", data: { usage: b } }], deps);
    if (stage === "finished") finish();
    handleEngineEvents([{ ...first, seq: 3, kind: "done", data: { usage: a } }], deps);
    const session = useChatStore.getState().bySession[key];
    if (stage === "active") finish();
    expect(session.usage).toEqual(b);
    expect(session.messages.at(-1)?.usage).toMatchObject({ output_tokens: 10, model_context_window: 500 });
  });

  it("keeps an untimed output gap through a later partial revision", () => {
    const base = { engine: "opencode", runId: "timing-gap", sessionId: SESSION };
    const data = { usage_step_id: "step", input: 10 };
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "answer" },
      { ...base, seq: 2, kind: "usage", data: { ...data, output: 10 } },
      { ...base, seq: 3, kind: "usage", data },
      { ...base, seq: 4, kind: "usage", genMs: 100, data: { ...data, output: 20 } },
      { ...base, seq: 5, kind: "done", data: {} },
    ], deps);
    const reply = useChatStore.getState().bySession[sessionKey(base.engine, SESSION, WS)].messages.at(-1)!;
    expect(reply.usage).toMatchObject({ output_tokens: 20 });
    expect(reply.generationMs).toBeUndefined();
  });

  it.each(["minimax", "claude"])("keeps %s context-only reports out of billed counters and timing", engine => {
    const base = { engine, runId: "context-" + engine, sessionId: SESSION };
    const key = sessionKey(engine, SESSION, WS);
    const context_usage = { input_tokens: 120, model_context_window: 1000 };
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "reply" },
      { ...base, seq: 2, kind: "usage", data: { context_usage } },
    ], deps);
    expect(useChatStore.getState().bySession[key].usage).toEqual(context_usage);
    expect(useChatStore.getState().bySession[key].turnUsage).toBeNull();
    handleEngineEvents([{
      ...base, seq: 3, kind: "done", genMs: 300,
      data: { usage: { input: 100, output: 30, cacheRead: 100, context_usage } },
    }], deps);
    const session = useChatStore.getState().bySession[key];
    expect(session.usage).toEqual(context_usage);
    expect(session.messages.at(-1)).toMatchObject({
      generationMs: 300, generationOutputTokens: 30, usage: { input_tokens: 100, cache_read_input_tokens: 100 },
    });
  });

  it.each(["qoder", "qoder-cn"])("uses %s terminal totals including an explicit zero output", (engine) => {
    const base = { engine, runId: "total-" + engine, sessionId: SESSION };
    const key = sessionKey(engine, SESSION, WS);
    handleEngineEvents([
      { ...base, seq: 1, kind: "delta", data: "reply" },
      { ...base, seq: 2, kind: "usage", genMs: 100, data: { input: 100, output: 5, cacheRead: 50 } },
      { ...base, seq: 3, kind: "done", data: { usage: { input: 10, output: 0, cacheRead: 0 } } },
    ], deps);
    const reply = useChatStore.getState().bySession[key].messages.at(-1)!;
    expect(reply.usage).toMatchObject({ input_tokens: 10, output_tokens: 0, cache_read_input_tokens: 0 });
    expect(reply.generationMs).toBeUndefined();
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
