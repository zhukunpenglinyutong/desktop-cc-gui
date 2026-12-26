import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import { applyAgentActivityBatch } from "./agent-activity";
import type { ChatEngineEvent } from "./engine-events";

const dispatch: Message = {
  role: "tool", text: "Agent", seq: 400, ts: null,
  toolCallId: "a", toolRunId: "run", toolStartSeq: 5,
};

function activity(seq: number, callId = "a", action = "Read", runId = "run"): ChatEngineEvent {
  return {
    engine: "claude", sessionId: "session", runId, seq,
    kind: "agent_activity", data: { callId, action },
  };
}

describe("applyAgentActivityBatch", () => {
  it("deduplicates engine sequences across calls and batches but counts genuine repeated reads", () => {
    const other = { ...dispatch, toolCallId: "b" };
    const anotherRun = { ...dispatch, toolRunId: "second" };
    const rows = [dispatch, other, anotherRun];
    const first = applyAgentActivityBatch(rows, [
      activity(8), activity(8), activity(6), activity(8, "a", "Edit", "second"),
    ]);
    const next = applyAgentActivityBatch(first, [activity(8, "b"), activity(7, "a", "Edit")]);
    expect(next[0].agentActions).toEqual(["Read", "Edit", "Read"]);
    expect(next[0].agentActionSeqs).toEqual([6, 7, 8]);
    expect(next[1]).toBe(other);
    expect(next[2]).toBe(first[2]);
    expect(next[2].agentActions).toEqual(["Edit"]);
    expect(first[0].agentActions).toEqual(["Read", "Read"]);
    expect(dispatch.agentActions).toBeUndefined();
    expect(applyAgentActivityBatch(next, [activity(6), activity(7), activity(8)])).toBe(next);
  });

  it("does not reuse settled or evicted sequences on another call in a later batch", () => {
    const other = { ...dispatch, toolCallId: "b" };
    const actions = Array.from({ length: 100 }, (_, i) => activity(6 + i * 2));
    const settled = { ...activity(206), data: { callId: "a", settled: true } };
    const rows = applyAgentActivityBatch([dispatch, other], [...actions, settled]);
    expect(rows[0].agentActions).toHaveLength(12);
    expect(applyAgentActivityBatch(rows, [activity(206, "b")])).toBe(rows);
    expect(applyAgentActivityBatch(rows, [activity(6, "b")])).toBe(rows);
    // A gap in one child's stream can belong to a slow sibling.
    expect(applyAgentActivityBatch(rows, [activity(7, "b")])[1].agentActionSeqs).toEqual([7]);
  });

  it("keeps the twelve newest sequences even for shuffled deliveries and old replays", () => {
    const events = Array.from({ length: 50 }, (_, i) => activity(i + 6, "a", String(i + 6)));
    const expected = events.slice(-12).map(e => e.seq);
    for (const step of [1, 7, 13, 49]) {
      const shuffled = events.map((_, i) => events[(i * step) % events.length]);
      let rows = [dispatch];
      for (let i = 0; i < shuffled.length; i += 7) {
        rows = applyAgentActivityBatch(rows, shuffled.slice(i, i + 7));
      }
      expect(rows[0].agentActionSeqs).toEqual(expected);
      expect(rows[0].agentActions).toEqual(expected.map(String));
      expect(applyAgentActivityBatch(rows, events)).toBe(rows);
    }
  });

  it("bounds replay receipts without mutating previous snapshots or accepting older duplicates", () => {
    const other = { ...dispatch, toolCallId: "b" };
    const events = Array.from({ length: 500 }, (_, i) => activity(i + 6));
    const first = applyAgentActivityBatch([dispatch, other], events.slice(0, 100));
    const previous = structuredClone(first);
    const next = applyAgentActivityBatch(first, events.slice(100));
    expect(first).toEqual(previous);
    expect(next[0].agentRetiredWords).toHaveLength(16);
    expect(applyAgentActivityBatch(next, events.map(e => activity(e.seq, "b")))).toBe(next);
    expect(applyAgentActivityBatch(next, [activity(506, "b")])[1].agentActionSeqs).toEqual([506]);
  });

  it("bounds retired words across shifts and never forgets a sibling's settlement", () => {
    const other = { ...dispatch, toolCallId: "b" };
    const slow = { ...dispatch, toolCallId: "c" };
    const denial = { ...activity(7), data: { callId: "b", settled: true } };
    const events = Array.from({ length: 10_000 }, (_, i) => activity(i + 8));
    const first = applyAgentActivityBatch([dispatch, other, slow], [denial, ...events.slice(0, 5000)]);
    const snapshot = structuredClone(first);
    const rows = applyAgentActivityBatch(first, events.slice(5000));
    expect(first).toEqual(snapshot);
    expect(rows[0].agentRetiredWords).toHaveLength(128);
    expect(applyAgentActivityBatch(rows, events)).toBe(rows);
    expect(applyAgentActivityBatch(rows, events.map(e => activity(e.seq, "c")))).toBe(rows);
    expect(applyAgentActivityBatch(rows, [{ ...denial, seq: 6, data: { callId: "c", settled: true } }])[2].agentSettled).toBe(true);
    expect(applyAgentActivityBatch(rows, [{ ...denial, data: { callId: "a", settled: true } }])).toBe(rows);
  });

  it("accepts a delayed denial even after a busy sibling has rolled its receipts over", () => {
    const other = { ...dispatch, toolCallId: "b" };
    const rows = applyAgentActivityBatch([dispatch, other], Array.from({ length: 200 }, (_, i) => activity(6 + i * 2)));
    const denial = { ...activity(7), data: { callId: "b", settled: true } };
    const next = applyAgentActivityBatch(rows, [denial]);
    expect(next[0]).toBe(rows[0]);
    expect(next[1].agentSettled).toBe(true);
    expect(applyAgentActivityBatch(next, [
      denial, { ...denial, data: { callId: "a", settled: true } }, activity(407, "b"),
    ])).toBe(next);
  });

  it("preserves gaps for a delayed sibling action after many intervening reads", () => {
    const other = { ...dispatch, toolCallId: "b" };
    const events = Array.from({ length: 500 }, (_, i) => activity(6 + i * 2));
    const rows = applyAgentActivityBatch([dispatch, other], events);
    // 6 was seen on a. 7 and 9 were never received on either call.
    const next = applyAgentActivityBatch(rows, [activity(9, "b"), activity(6, "b"), activity(7, "b")]);
    expect(next[1].agentActionSeqs).toEqual([7, 9]);
    expect(applyAgentActivityBatch(next, [activity(7, "b"), activity(8, "b")])).toBe(next);
  });

  it("rejects missing ownership, stale starts, wrong calls and malformed envelopes without copying", () => {
    const rows = [dispatch];
    expect(applyAgentActivityBatch(rows, [
      activity(4), activity(5), activity(NaN), activity(6.5), activity(7, "other"),
      activity(8, "a", "Read", "other"), activity(9, "a", " "),
      { ...activity(10), data: null },
      { ...activity(11), data: { callId: "a", settled: true, action: "Read" } },
      { ...activity(12), data: { callId: "a", settled: false, action: "Read" } },
      { ...activity(13), kind: "message" },
    ])).toBe(rows);
    for (const fields of [
      { toolRunId: undefined }, { toolStartSeq: undefined }, { role: "assistant" },
      { text: "Read" }, { result: "" }, { result: { details: { progress: [] } } },
    ]) {
      const invalid = [{ ...dispatch, ...fields }];
      expect(applyAgentActivityBatch(invalid, [activity(9)])).toBe(invalid);
    }
  });

  it("respects prompt and observed-turn boundaries even when the run ID is reused", () => {
    const observed = [{ ...dispatch, observedTurn: 1 }];
    expect(applyAgentActivityBatch(observed, [activity(7)], 2)).toBe(observed);
    expect(applyAgentActivityBatch(observed, [activity(7)])).toBe(observed);
    expect(applyAgentActivityBatch(observed, [activity(7)], 1)[0].agentActions).toEqual(["Read"]);
    const prompted = [dispatch, { role: "user", text: "next", seq: 401, ts: null }];
    expect(applyAgentActivityBatch(prompted, [activity(7)])).toBe(prompted);
  });

  it("lets Codex running progress receive activity until a terminal result or explicit settlement", () => {
    const spawn = (status: string) => ({
      ...dispatch, text: "spawn_agent", result: { details: { progress: [{ index: 0, id: "child", status }] } },
    });
    const action = { ...activity(6), engine: "codex" };
    const claude = [{ ...spawn("running"), text: "Agent" }];
    expect(applyAgentActivityBatch(claude, [activity(6)])).toBe(claude);
    for (const status of ["completed", "stopped", "errored"]) {
      const closed = [spawn(status)];
      expect(applyAgentActivityBatch(closed, [action])).toBe(closed);
    }
    const settled = { ...action, seq: 7, data: { callId: "a", settled: true } };
    const next = applyAgentActivityBatch([spawn("running")], [action, settled, { ...action, seq: 8 }]);
    expect(next[0]).toMatchObject({ agentSettled: true, agentActions: ["Read"], agentActionSeqs: [6] });
    expect(applyAgentActivityBatch(next, [settled, { ...action, seq: 9 }])).toBe(next);
  });
});
