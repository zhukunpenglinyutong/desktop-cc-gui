import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { createStore } from "zustand/vanilla";
import { displayMessageText, memoryCitationOf } from "../codex-memory-citation";
import type { ChatStore, SessionState } from "../store";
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

function setup(engine = "codex", session: Partial<SessionState> = {}) {
  const store = createStore<ChatStore>(() => ({
    bySession: { [KEY]: { ...EMPTY_SESSION, streaming: true, messages: [], ...session } },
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

it("preserves the order of Codex reasoning separated by commentary", () => {
  const h = setup();
  h.send([
    event("run-a", "thinking", "思考一", 1),
    event("run-a", "delta", "说明", 2, { assistantItemId: "step", assistantPhase: "commentary" }),
    event("run-a", "thinking", "思考二", 3),
    event("run-a", "delta", "结论", 4, { assistantItemId: "answer", assistantPhase: "final_answer" }),
    event("run-a", "done", { usage: null }, 5),
  ]);
  expect(h.messages().map(({ role, text }) => [role, text])).toEqual([
    ["thinking", "思考一"], ["assistant", "说明"], ["thinking", "思考二"], ["assistant", "结论"],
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

const memoryCitation = {
  entries: [{ path: "MEMORY.md", lineStart: 2, lineEnd: 4, note: "来源说明" }],
  threadIds: ["4fea259a-1b05-4aea-9f78-bbf659fa6e9e"],
};
const expectedCitation = { entries: ["MEMORY.md:2-4|note=[来源说明]"], rolloutIds: memoryCitation.threadIds };

it("associates a completed item's citation with only its last fragment", () => {
  const h = setup();
  h.send([
    event("run-a", "delta", "第一段", 1, { assistantItemId: "answer" }),
    event("run-a", "delta", "交错的说明", 2, { assistantItemId: "step", assistantPhase: "commentary" }),
    event("run-a", "delta", "第二段\n", 3, { assistantItemId: "answer" }),
    event("run-a", "delta", "其他答复", 4, { assistantItemId: "other", assistantPhase: "partial_answer" }),
    event("run-a", "assistant_phase", { itemId: "answer", phase: "final_answer", memoryCitation }, 5),
  ]);
  expect(memoryCitationOf(h.messages()[2], "codex", true)).toEqual(expectedCitation);
  h.send([event("run-a", "done", { usage: null }, 6)]);

  expect(h.messages().map((m) => memoryCitationOf(m, "codex"))).toEqual([
    undefined, undefined, expectedCitation, undefined,
  ]);
  expect(h.messages().map((m) => displayMessageText(m, "codex"))).toEqual(["第一段", "交错的说明", "第二段\n", "其他答复"]);
});

it("accepts citation metadata without a phase for the matching run and item", () => {
  const h = setup();
  h.send([
    event("run-a", "delta", "上一轮", 1, { assistantItemId: "shared" }),
    event("run-b", "delta", "本轮", 1, { assistantItemId: "shared", assistantPhase: "final_answer" }),
    event("run-b", "assistant_phase", { itemId: "shared", memoryCitation }, 2),
    event("run-b", "done", { usage: null }, 3),
  ]);

  expect(h.messages().map((m) => memoryCitationOf(m, "codex"))).toEqual([undefined, expectedCitation]);
  expect(h.messages()[1]).toMatchObject({ text: "本轮", assistantPhase: "final_answer" });
});

it("preserves the citation and exact copy text on a complete assistant message", () => {
  const h = setup();
  const text = "完整 **答复** 🐎\r\n";
  h.send([event("run-a", "message", { role: "assistant", text, memoryCitation }, 1, {
    assistantItemId: "answer", assistantPhase: "final_answer",
  })]);

  expect(h.messages()).toHaveLength(1);
  const [answer] = h.messages();
  expect(answer.text).toBe(text);
  expect(displayMessageText(answer, "codex")).toBe(text);
  expect(memoryCitationOf(answer, "codex")).toEqual(expectedCitation);
});

const footer = "<oai-mem-citation><citation_entries>MEMORY.md:2-4|note=[来源说明]</citation_entries><rollout_ids></rollout_ids></oai-mem-citation>";

it("keeps streamed metadata and trailing citation usage within an observed turn without a prompt", () => {
  const previous = { seq: 1, role: "assistant", text: "前一轮", ts: null, usage: { output_tokens: 12 } };
  const session = setup("codex", { messages: [previous], observedTurn: 7 });
  session.send([
    event("observed", "delta", "当前答复", 1, { assistantItemId: "answer" }),
    event("observed", "assistant_phase", { itemId: "answer", phase: "final_answer" }, 2),
    event("observed", "assistant_phase", { itemId: "sources", memoryCitation }, 3),
    event("observed", "done", { usage: { output_tokens: 456 } }, 4),
  ]);
  const [earlier, answer, sources] = session.messages();
  expect(earlier).toEqual(previous);
  expect(answer).toMatchObject({ text: "当前答复", observedTurn: 7, assistantPhase: "final_answer", usage: { output_tokens: 456 } });
  expect(sources).toMatchObject({ text: "", observedTurn: 7, memoryCitation });
  expect(sources.usage).toBeUndefined();
});

it.each([
  ["delta", footer],
  ["message", { role: "assistant", text: "", memoryCitation: { ...memoryCitation, threadIds: [] } }],
] as const)("assigns final usage and duration to the answer before a standalone citation %s", (kind, data) => {
  const h = setup("codex", { turnStartedAt: Date.now() - 2000 });
  h.send([
    event("run-a", "delta", "最终答复", 1, { assistantItemId: "answer", assistantPhase: "final_answer" }),
    event("run-a", kind, data, 2, { assistantItemId: "footer" }),
  ]);
  vi.advanceTimersByTime(600);
  h.send([event("run-a", "done", { usage: { output_tokens: 456 } }, 3)]);

  const [answer, citation] = h.messages();
  expect(answer).toMatchObject({ text: "最终答复", usage: { output_tokens: 456 }, durationMs: 2600 });
  expect(citation.usage).toBeUndefined();
  expect(citation.durationMs).toBeUndefined();
  expect(memoryCitationOf(citation, "codex")).toEqual({ entries: expectedCitation.entries, rolloutIds: [] });
});

it("keeps a citation-only turn's statistics off the previous user's answer", () => {
  const previousAnswer = { seq: 1, role: "assistant", text: "上一轮", ts: null, usage: { output_tokens: 12 }, durationMs: 1000 };
  const h = setup("codex", {
    turnStartedAt: Date.now() - 2000,
    messages: [previousAnswer, { seq: 2, role: "user", text: "新问题", ts: null }],
  });
  h.send([
    event("run-a", "delta", footer, 1, { assistantItemId: "footer" }),
    event("run-a", "done", { usage: { output_tokens: 456 } }, 2),
  ]);

  expect(h.messages()[0]).toEqual(previousAnswer);
  expect(memoryCitationOf(h.messages()[2], "codex")).toEqual({ entries: expectedCitation.entries, rolloutIds: [] });
});
