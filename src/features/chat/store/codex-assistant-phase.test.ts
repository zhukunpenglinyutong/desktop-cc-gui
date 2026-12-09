import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import type { ChatStore } from "../store";
import {
  handleEngineEvents,
  settledRuns,
  unregisterRunLifecycle,
  type ChatEngineEvent,
  type EngineEventDeps,
} from "./engine-events";
import { drainPending, EMPTY_SESSION, flushPendingStreams, runRouting, untrackRun } from "./stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    rescanSessions: vi.fn(async () => {}),
    liveRuns: vi.fn(async () => []),
  },
}));

type AssistantPhase = "commentary" | "partial_answer" | "final_answer";
type AssistantFields = { assistantItemId?: string; assistantPhase?: AssistantPhase };
const KEY = "codex/phase-session";

function setup(engine = "codex") {
  const store = createStore<ChatStore>(() => ({
    bySession: { [KEY]: { ...EMPTY_SESSION, streaming: true, messages: [] } },
    streamingByKey: { [KEY]: true },
    retryingByKey: {},
    models: {},
    efforts: {},
    openTabs: [{ engine, sessionId: "phase-session", workspacePath: "/tmp/ws" }],
    active: null,
    drafts: {},
    archivedSessionKeys: {},
    createdSessionKeys: {},
    sessionContributions: {},
  }) as unknown as ChatStore);
  const set: EngineEventDeps["set"] = (update) => store.setState(update);
  const deps: EngineEventDeps = {
    set,
    get: store.getState,
    drainQueue: vi.fn(),
    markUnseenIfBackground: vi.fn(),
    upsertSessionMeta: vi.fn(),
  };
  const send = (events: ChatEngineEvent[]) => handleEngineEvents(events, deps);
  const flush = () => flushPendingStreams(set);
  const messages = () => store.getState().bySession[KEY].messages;
  return { send, flush, messages };
}

function event(
  runId: string,
  kind: ChatEngineEvent["kind"] | "assistant_phase",
  data: unknown,
  seq: number,
  fields: AssistantFields = {},
  engine = "codex",
): ChatEngineEvent {
  runRouting.set(runId, KEY);
  return { runId, engine, sessionId: "phase-session", kind, data, seq, ...fields } as ChatEngineEvent;
}

beforeEach(() => {
  vi.useFakeTimers();
  runRouting.clear();
  settledRuns.clear();
  drainPending(KEY);
});

afterEach(() => {
  drainPending(KEY);
  for (const runId of runRouting.keys()) {
    unregisterRunLifecycle(runId);
    untrackRun(runId);
  }
  runRouting.clear();
  vi.runOnlyPendingTimers();
  vi.useRealTimers();
});

it("keeps adjacent deltas from different assistant items separate in one batch", () => {
  const h = setup();
  h.send([
    event("run-a", "delta", "先", 1, { assistantItemId: "item-1", assistantPhase: "commentary" }),
    event("run-a", "delta", "检查", 2, { assistantItemId: "item-1", assistantPhase: "commentary" }),
    event("run-a", "delta", "答", 3, { assistantItemId: "item-2", assistantPhase: "final_answer" }),
    event("run-a", "delta", "复", 4, { assistantItemId: "item-2", assistantPhase: "final_answer" }),
  ]);
  h.flush();

  expect(h.messages()).toMatchObject([
    { role: "assistant", text: "先检查", assistantItemKey: JSON.stringify(["run-a", "item-1"]), assistantPhase: "commentary" },
    { role: "assistant", text: "答复", assistantItemKey: JSON.stringify(["run-a", "item-2"]), assistantPhase: "final_answer" },
  ]);
});

it("flushes buffered text before applying a late phase to its assistant item", () => {
  const h = setup();
  h.send([event("run-a", "delta", "阶段性答复", 1, { assistantItemId: "item-1" })]);
  expect(h.messages()).toHaveLength(0);
  h.send([event("run-a", "assistant_phase", { itemId: "item-1", phase: "partial_answer" }, 2)]);

  expect(h.messages()).toMatchObject([
    { role: "assistant", text: "阶段性答复", assistantItemKey: JSON.stringify(["run-a", "item-1"]), assistantPhase: "partial_answer" },
  ]);
});

it("does not apply one run's phase to another run with the same assistant item ID", () => {
  const h = setup();
  h.send([event("run-a", "delta", "第一轮", 1, { assistantItemId: "shared" })]);
  h.flush();
  h.send([event("run-b", "delta", "第二轮", 1, { assistantItemId: "shared", assistantPhase: "final_answer" })]);
  h.flush();
  h.send([event("run-a", "assistant_phase", { itemId: "shared", phase: "commentary" }, 2)]);

  expect(h.messages()).toMatchObject([
    { role: "assistant", text: "第一轮", assistantItemKey: JSON.stringify(["run-a", "shared"]), assistantPhase: "commentary" },
    { role: "assistant", text: "第二轮", assistantItemKey: JSON.stringify(["run-b", "shared"]), assistantPhase: "final_answer" },
  ]);
});

it("preserves existing delta concatenation for another engine without item IDs", () => {
  const h = setup("claude");
  h.send([
    event("run-claude", "delta", "连续", 1, {}, "claude"),
    event("run-claude", "delta", "文字", 2, {}, "claude"),
  ]);
  h.flush();

  expect(h.messages()).toMatchObject([{ role: "assistant", text: "连续文字" }]);
});

it("retains the phase on a complete assistant message event", () => {
  const h = setup();
  h.send([event(
    "run-a", "message", { role: "assistant", text: "完整答复" }, 1,
    { assistantItemId: "item-final", assistantPhase: "final_answer" },
  )]);

  expect(h.messages()).toMatchObject([
    { role: "assistant", text: "完整答复", assistantItemKey: JSON.stringify(["run-a", "item-final"]), assistantPhase: "final_answer" },
  ]);
});

it("applies a late phase to every fragment of an interleaved assistant item", () => {
  const h = setup();
  h.send([
    event("run-a", "delta", "甲一", 1, { assistantItemId: "item-a" }),
    event("run-a", "delta", "乙", 2, { assistantItemId: "item-b", assistantPhase: "final_answer" }),
    event("run-a", "delta", "甲二", 3, { assistantItemId: "item-a" }),
    event("run-a", "assistant_phase", { itemId: "item-a", phase: "commentary" }, 4),
  ]);

  const fragments = h.messages().filter((message) => message.assistantItemKey === JSON.stringify(["run-a", "item-a"]));
  expect(fragments.map((message) => message.text).join("")).toBe("甲一甲二");
  expect(fragments.every((message) => message.assistantPhase === "commentary")).toBe(true);
});
