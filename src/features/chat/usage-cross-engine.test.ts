import { conversationIpc } from "./chat-ipc-test-fixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import fc from "fast-check";
import { deps, resetTurn } from "./chat-turn-test-fixture";
import { useChatStore } from "./store";
import { type ChatEngineEvent, handleEngineEvents, hasRunGenerationMetrics } from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION, routeRun } from "./store/stream";
import { turnPerformance } from "./components/turn-performance";
import { hasReportedInput, hasReportedOutput, parseUsage } from "./usage";

vi.mock("@/lib/ipc", () => ({ ipc: conversationIpc() }));

// Payloads at the Rust reader → chat boundary. A total, a response and an
// occupancy update have different scopes even if their numbers coincide.
const snake = { input_tokens: 40, output_tokens: 20, cache_read_input_tokens: 50, cache_creation_input_tokens: 10 };
const pi = { input: 40, output: 20, cacheRead: 50, cacheWrite: 10 };
const acp = { inputTokens: 40, outputTokens: 20, cacheRead: 50, cacheWrite: 10 };
const context = { context_usage: { input_tokens: 63 }, model_context_window: 1000 };
const matrix = [
  { engine: "claude", mode: "terminal", bill: snake },
  { engine: "codex", mode: "steps", bill: {
    input_tokens: 100, cached_input_tokens: 50, cache_write_input_tokens: 10,
    output_tokens: 20, reasoning_output_tokens: 4, total_tokens: 120,
  }, reasoning: 4 },
  { engine: "opencode", mode: "steps", bill: { ...snake, reasoning_tokens: 4, total_tokens: 124 }, reasoning: 4 },
  { engine: "pi", mode: "steps", bill: pi },
  { engine: "omp", mode: "combined", bill: { ...acp, ...context, totalTokens: 120 } },
  { engine: "kimi", mode: "split", bill: { ...acp, ...context } },
  { engine: "minimax", mode: "split", bill: { ...acp, ...context } },
  { engine: "qoder", mode: "echo", bill: {
    inputTokens: 40, outputTokens: 20, cachedReadTokens: 50, cachedWriteTokens: 10,
  } },
  { engine: "grok", mode: "echo", bill: acp },
  { engine: "codebuddy", mode: "terminal", bill: snake },
  { engine: "dsh", mode: "steps", bill: {
    inputTokens: 40, outputTokens: 20, cacheReadTokens: 50, cacheWriteTokens: 10, totalTokens: 120,
  } },
  { engine: "agy", mode: "echo", bill: { input_tokens: 100, output_tokens: 20 } },
];

let nextRun = 0;
function fixture(engine: string) {
  const tab = { engine, sessionId: "session", workspacePath: "/workspace" };
  const key = sessionKey(engine, tab.sessionId, tab.workspacePath);
  const runId = `matrix-${engine}-${++nextRun}`;
  const previous = { ...snake, output_tokens: 999 };
  resetTurn({
    active: tab, openTabs: [tab], activeEngine: engine,
    bySession: { [key]: { ...EMPTY_SESSION, usage: previous } },
  });
  routeRun(runId, key);
  const session = () => useChatStore.getState().bySession[key];
  const reply = () => session().messages.at(-1)!;
  let seq = 0;
  function send(kind: ChatEngineEvent["kind"], data: unknown, genMs?: number) {
    handleEngineEvents([{ engine, runId, sessionId: tab.sessionId, seq: ++seq, kind, data, genMs }], deps());
  }
  function metrics() {
    const row = reply();
    return turnPerformance(row.usage, row.generationMs, row.cacheReadReported, row.generationOutputTokens);
  }
  send("launch", { model: "example" });
  return { send, session, reply, metrics, runId, tab };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(10000);
});
afterEach(() => vi.useRealTimers());

describe.each(matrix)("$engine turn accounting", ({ engine, mode, bill, reasoning }) => {
  it("pairs the reported scope with generation spans, excluding wait time", () => {
    const { send, session, reply, metrics, runId } = fixture(engine);
    vi.setSystemTime(10500);
    send("thinking", "thinking");
    if (mode === "steps") send("usage", bill, 100);
    if (mode === "split") send("usage", context, 100);
    send("message", { role: "tool", text: "Read", toolCallId: "tool" });
    vi.setSystemTime(15000);
    send("delta", "answer 🙂");
    if (mode !== "terminal") send("usage", bill, mode === "split" || mode === "steps" ? 100 : 200);
    vi.setSystemTime(15200);
    send("done", { usage: engine === "pi" ? null : bill }, mode === "terminal" ? 200 : undefined);
    const n = mode === "steps" ? 2 : 1;
    const cache = engine !== "agy";
    expect(reply()).toMatchObject({ text: "answer 🙂", durationMs: 5200, generationMs: 200, generationOutputTokens: 20 * n });
    expect(parseUsage(reply().usage)).toMatchObject({
      input: (cache ? 40 : 100) * n, output: 20 * n, cacheRead: cache ? 50 * n : 0,
      cacheWrite: cache ? 10 * n : 0, total: (engine === "opencode" ? 124 : 120) * n,
    });
    expect(parseUsage(reply().usage)?.reasoning).toBe(reasoning == null ? undefined : n * reasoning);
    expect(metrics()).toEqual({
      tokensPerSecond: 100 * n, cacheHitPercent: cache ? 50 : null, cacheReadTokens: cache ? 50 * n : null,
    });
    expect(parseUsage(session().usage)?.total).toBe(
      mode === "split" || mode === "combined" ? 63 : engine === "opencode" ? 124 : 120,
    );
    expect(session().turnUsage).toBeNull();
    expect(hasRunGenerationMetrics(runId)).toBe(false);
  });

  it("leaves unreported counters and timing absent on a snapshot-only response", () => {
    const { send, reply, metrics } = fixture(engine);
    send("message", { role: "assistant", text: "snapshot" });
    send("done", { usage: { totalTokens: 35, inputTokens: NaN, outputTokens: -1, cacheRead: Infinity } });
    expect(reply().usage).toEqual({ total_tokens: 35 });
    expect(reply().generationMs).toBeUndefined();
    expect(metrics()).toEqual({ tokensPerSecond: null, cacheHitPercent: null, cacheReadTokens: null });
  });

  it("keeps a measured partial reply on failure and rejects late usage", () => {
    const { send, reply, session, runId } = fixture(engine);
    send("delta", "partial");
    send("usage", bill, 200);
    send("error", "failed");
    const settled = reply();
    expect(settled).toMatchObject({ text: "partial", generationOutputTokens: 20, generationMs: 200 });
    send("usage", { output_tokens: 999 }, 900);
    expect(reply()).toBe(settled);
    expect(session().turnUsage).toBeNull();
    expect(hasRunGenerationMetrics(runId)).toBe(false);
  });

  it("releases interrupted metrics and ignores a late completion", async () => {
    const { send, session, reply, runId, tab } = fixture(engine);
    send("delta", "aborted");
    send("usage", bill, 300);
    await useChatStore.getState().interrupt(tab, runId);
    expect(hasRunGenerationMetrics(runId)).toBe(false);
    expect(session().turnUsage).toBeNull();
    const stopped = reply();
    expect(stopped.generationMs).toBeUndefined();
    send("done", { usage: bill }, 100);
    expect(reply()).toBe(stopped);
    expect(hasRunGenerationMetrics(runId)).toBe(false);
  });

  it("keeps a tool-only follow-up off the completed reply", () => {
    const { send, reply, session } = fixture(engine);
    send("delta", "first");
    send("done", { usage: bill }, 200);
    const first = reply();
    send("turn_resumed", null);
    send("message", { role: "tool", text: "Agent", toolCallId: "child" });
    send("usage", { input_tokens: 8, output_tokens: 9 }, 100);
    send("done", {});
    expect(session().messages[0]).toBe(first);
    expect(reply().role).toBe("tool");
    expect(reply().usage).toBeUndefined();
    expect(reply().generationMs).toBeUndefined();
  });
});

describe("cross-engine edge cases", () => {
  it("bills only the latest revision of each response regardless of replay order", () => {
    const step = fc.record({
      usage_step_id: fc.constantFrom("a", "b", "c"),
      input: fc.nat(1000), output: fc.nat(200), cacheRead: fc.nat(500), cacheWrite: fc.nat(200),
      reasoningTokens: fc.nat(100),
    });
    fc.assert(fc.property(
      fc.constantFrom("opencode", "pi", "omp", "dsh", "codex"),
      fc.array(step, { minLength: 1, maxLength: 12 }),
      (engine, steps) => {
        const { send, reply } = fixture(engine);
        send("delta", "answer");
        for (const reading of steps) send("usage", reading, 100);
        send("done", { usage: engine === "omp" || engine === "pi" ? null : steps.at(-1) });
        const latest = [...new Map(steps.map(report => [report.usage_step_id, report])).values()];
        const sum = (key: "input" | "output" | "cacheRead" | "cacheWrite" | "reasoningTokens") =>
          latest.reduce((n, reading) => n + reading[key], 0);
        expect(parseUsage(reply().usage)).toMatchObject({
          input: sum("input"), output: sum("output"), cacheRead: sum("cacheRead"),
          cacheWrite: sum("cacheWrite"), reasoning: sum("reasoningTokens"),
          total: sum("input") + sum("output") + sum("cacheRead") + sum("cacheWrite"),
        });
        expect(reply().generationMs).toBe(sum("output") ? 100 * steps.length : undefined);
      },
    ), { seed: 1607, numRuns: 60 });
  });

  it("uses the owning run's wall clock for intermediate snapshots during overlap", () => {
    const { session, send, tab } = fixture("kimi");
    const base = { engine: tab.engine, sessionId: tab.sessionId, runId: "other-snapshot" };
    vi.setSystemTime(12000);
    handleEngineEvents([{ ...base, kind: "launch", seq: 1, data: {} }], deps());
    vi.setSystemTime(12500);
    handleEngineEvents([
      { ...base, kind: "message", seq: 2, data: { role: "assistant", text: "intermediate" } },
      { ...base, kind: "message", seq: 3, data: { role: "tool", text: "read" } },
      { ...base, kind: "delta", seq: 4, data: "final" },
      { ...base, kind: "done", seq: 5, data: {} },
    ], deps());
    send("done", {});
    expect(session().messages[0]).toMatchObject({ text: "intermediate", durationMs: 500 });
  });

  it("keeps a window-bearing, unreported tool step out of the next response's speed", () => {
    const { send, metrics, session } = fixture("opencode");
    send("delta", "reply");
    send("usage", { usage_step_id: "tool", model_context_window: 1000 }, 100);
    send("usage", { usage_step_id: "answer", ...pi }, 200);
    send("done", {});
    expect(parseUsage(session().usage)?.contextWindow).toBe(1000);
    expect(metrics()).toEqual({ tokensPerSecond: null, cacheHitPercent: null, cacheReadTokens: null });
  });

  it.each(["done", "error"] as const)("rejects a final unbilled interval on %s", end => {
    const { send, metrics } = fixture("codex");
    const usage = { usage_step_id: "one", output_tokens: 20 };
    send("delta", "first");
    send("usage", usage, 200);
    send("delta", "unfinished");
    send(end, end === "done" ? { usage } : "failed", 100);
    expect(metrics().tokensPerSecond).toBeNull();
  });

  it.each(["codex", "opencode", "pi", "omp"])("repairs a timed, tokenless %s boundary only once", engine => {
    const { send, reply, metrics } = fixture(engine);
    send("delta", "answer");
    send("usage", { usage_step_id: "response" }, 200);
    const reading = { usage_step_id: "response", ...pi };
    send("usage", reading);
    send("usage", reading);
    send("done", { usage: reading });
    expect(parseUsage(reply().usage)?.output).toBe(20);
    expect(metrics().tokensPerSecond).toBe(100);
  });

  it.each(["codex", "opencode", "pi", "dsh"])("rejects a trailing unpaired %s span", engine => {
    const { send, metrics } = fixture(engine);
    send("delta", "answer");
    send("usage", pi, 200);
    send("usage", context, 100);
    send("done", { usage: context });
    expect(metrics().tokensPerSecond).toBeNull();
  });

  it.each(["claude", "codebuddy", "omp", "qoder", "kimi", "minimax", "agy", "grok"])(
    "uses %s whole-turn output with every measured interval", engine => {
      const { send, reply, metrics } = fixture(engine);
      send("delta", "answer");
      send("usage", pi, 200);
      send("usage", context, 100);
      send("done", { usage: { ...pi, output: 40 } }, 100);
      expect(parseUsage(reply().usage)?.output).toBe(40);
      expect(metrics().tokensPerSecond).toBe(100);
    },
  );

  it.each(["omp", "kimi", "minimax"])("does not bill %s ACP occupancy without a prompt bill", engine => {
    const { send, reply, session, metrics } = fixture(engine);
    send("delta", "reply");
    send("usage", context, 200);
    send("done", { usage: context });
    expect(parseUsage(session().usage)?.input).toBe(63);
    expect(reply().usage).toBeUndefined();
    expect(metrics().tokensPerSecond).toBeNull();
  });

  it("sums Codex last responses without charging session cumulative totals or reasoning twice", () => {
    const { send, reply } = fixture("codex");
    send("delta", "reply");
    for (const total of [10000, 10120]) {
      send("usage", { info: {
        last_token_usage: { input_tokens: 100, output_tokens: 20, reasoning_output_tokens: 7 },
        total_token_usage: { input_tokens: total, output_tokens: 2000 },
      } }, 200);
    }
    send("done", {});
    expect(reply().usage).toMatchObject({ input_tokens: 200, output_tokens: 40, reasoning_tokens: 14 });
    expect(parseUsage(reply().usage)?.total).toBe(240);
  });

  it("keeps zero evidence separate from missing fields through keyed replacements", () => {
    const { send, session, reply } = fixture("opencode");
    send("delta", "reply");
    send("usage", { usage_step_id: "id", ...snake, reasoning_tokens: 7 }, 100);
    send("usage", { usage_step_id: "id", output: 0, reasoning_tokens: 0 });
    expect(hasReportedInput(session().turnUsage)).toBe(false);
    expect(hasReportedOutput(session().turnUsage)).toBe(true);
    send("done", {});
    expect(reply().usage).toEqual({ output_tokens: 0, reasoning_tokens: 0 });
  });

  it("never saves an overflowed timing sum", () => {
    const { send, reply } = fixture("pi");
    send("delta", "reply");
    send("usage", pi, Number.MAX_VALUE);
    send("usage", pi, Number.MAX_VALUE);
    send("done", {});
    expect(reply().generationMs).toBeUndefined();
  });
});
