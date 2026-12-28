// CPU time in the engine-event router and store. No IPC, React or frame pacing.
import { performance } from "node:perf_hooks";
import { afterEach, expect, test, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import type { EngineEventPayload } from "@/lib/events";
import type { Message } from "@/lib/ipc";
import type { ChatStore } from "../store";
import { handleEngineEvents, type EngineEventDeps } from "./engine-events";
import { EMPTY_SESSION, flushPendingStreams, runRouting } from "./stream";

vi.mock("@/lib/ipc", () => ({ ipc: {} }));

const sessions = Array.from({ length: 10 }, (_, n) => String(n));
const historySize = 100_000;
const toolRounds = 30;

function measure(samples: number[], run: () => void) {
  const start = performance.now();
  run();
  samples.push(performance.now() - start);
}

function stats(samples: number[]) {
  const sorted = samples.slice(Math.floor(samples.length / 5)).sort((a, b) => a - b);
  const percentile = (p: number) => sorted[Math.ceil(sorted.length * p) - 1].toFixed(3);
  return { samples: sorted.length, p50_ms: percentile(0.5), p95_ms: percentile(0.95) };
}

function event(sessionId: string, kind: EngineEventPayload["kind"], data: unknown): EngineEventPayload {
  return { kind, data, engine: "codex", sessionId, runId: `run-${sessionId}`, seq: 1 };
}

afterEach(() => {
  vi.runAllTimers();
  vi.useRealTimers();
  runRouting.clear();
});

test("replay interleaved deltas and tool calls against large session histories", () => {
  vi.useFakeTimers();
  // Separate arrays share the same settled row objects. Every twentieth row is a tool.
  const history = Array.from({ length: historySize }, (_, i): Message => i % 20 === 0
    ? { seq: i + 1, role: "tool", text: "Read", toolCallId: String(i), args: {}, result: "ok", ts: null }
    : { seq: i + 1, role: i % 2 ? "user" : "assistant", text: "history", ts: null });
  const bySession = Object.fromEntries(sessions.map(id => [
    `codex/${id}`, { ...EMPTY_SESSION, streaming: true, activeModel: "m", messages: history.slice() },
  ]));
  const store = createStore<ChatStore>(() => ({
    bySession,
    streamingByKey: Object.fromEntries(sessions.map(id => [`codex/${id}`, true])),
    pendingPlanReviewsByKey: {}, retryingByKey: {}, models: {}, efforts: {}, openTabs: [],
    active: null, drafts: {}, archivedSessionKeys: {}, createdSessionKeys: {}, sessionContributions: {},
  }) as unknown as ChatStore);
  const deps: EngineEventDeps = {
    set: store.setState, get: store.getState, drainQueue: vi.fn(),
    markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
  };
  for (const id of sessions) runRouting.set(`run-${id}`, `codex/${id}`);

  const buffer: number[] = [], flush: number[] = [], start: number[] = [], result: number[] = [];
  // 9 + 8 + 8 chunks every three simulated frames, 500 per session in total.
  for (let frame = 0; frame < 60; frame++) {
    const events = Array.from({ length: frame % 3 === 0 ? 9 : 8 },
      () => sessions.map(id => event(id, "delta", "字🙂"))).flat();
    measure(buffer, () => handleEngineEvents(events, deps));
    measure(flush, () => flushPendingStreams(deps.set));
  }
  const beforeTools = store.getState().bySession;
  for (let i = 0; i < toolRounds; i++) {
    const call = { role: "tool", text: "Read", toolCallId: `call-${i}` };
    const starts = sessions.map(id => event(id, "message", call));
    const results = sessions.map(id => event(id, "message", {
      ...call, patch: true, result: `${id}-${i}`,
    }));
    handleEngineEvents(sessions.map(id => event(id, "delta", `/${id}-${i}`)), deps);
    measure(start, () => handleEngineEvents(starts, deps));
    measure(result, () => handleEngineEvents(results, deps));
  }

  // Check the old snapshot and every structural boundary outside the timed sections.
  const text = "字🙂".repeat(500);
  for (const id of sessions) {
    const key = `codex/${id}`;
    const messages = store.getState().bySession[key].messages;
    expect(beforeTools[key].messages.at(-1)).toMatchObject({ role: "assistant", text, live: true });
    expect(messages[historySize - 1]).toBe(history[historySize - 1]);
    expect(messages).toHaveLength(historySize + toolRounds * 2);
    for (let i = 0; i < toolRounds; i++) {
      const index = historySize + 2 * i;
      expect(messages[index]).toMatchObject({
        role: "assistant", text: `${i ? "" : text}/${id}-${i}`, live: false,
      });
      expect(messages[index + 1]).toMatchObject({
        role: "tool", toolCallId: `call-${i}`, result: `${id}-${i}`,
      });
    }
  }
  // Replayed receipts should neither rescan the transcript nor publish a new snapshot.
  const published = store.getState();
  const replay: number[] = [];
  for (let i = 0; i < toolRounds; i++) {
    const duplicates = sessions.map(id => event(id, "message", {
      role: "tool", text: "Read", toolCallId: `call-${toolRounds - 1}`,
      patch: true, result: `${id}-${toolRounds - 1}`,
    }));
    measure(replay, () => handleEngineEvents(duplicates, deps));
  }
  expect(store.getState()).toBe(published);
  console.log(`Node ${process.version} / ${process.platform}-${process.arch}, ${sessions.length} sessions × ${historySize} rows, 20% warm-up`);
  console.table({ buffer: stats(buffer), flush: stats(flush), start: stats(start), result: stats(result), replay: stats(replay) });
}, 60_000);
