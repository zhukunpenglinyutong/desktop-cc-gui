import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import { buildRows } from "../components/timeline-rows";
import {
  appendToolMessages, applyStreamParts, settleLiveRows, settleLiveRowsForRun, EMPTY_SESSION, type BySessionSlice,
  setSessionFlag, moveSessionFlag, bufferStreamPart, drainPendingRun, flushPendingStreams, migratePendingStream,
  applyHistoryReceipts,
} from "./stream";

describe("session flags", () => {
  it("preserves references on no-ops and leaves old snapshots untouched", () => {
    const flags = Object.freeze({ pending: true, other: true } as const);
    expect(setSessionFlag(flags, "pending", true)).toBe(flags);
    expect(setSessionFlag(flags, "missing", false)).toBe(flags);
    expect(moveSessionFlag(flags, "missing", "native")).toBe(flags);
    expect(moveSessionFlag(flags, "pending", "pending")).toBe(flags);
    expect(moveSessionFlag(flags, "pending", "other")).toEqual({ other: true });
    expect(moveSessionFlag(flags, "pending", "native")).toEqual({ native: true, other: true });
    expect(setSessionFlag(setSessionFlag(flags, "pending", false), "native", true)).toEqual({ native: true, other: true });
  });
});

function harness() {
  let state: BySessionSlice = { bySession: { k: { ...EMPTY_SESSION, messages: [] } } };
  const set = (fn: (s: BySessionSlice) => Partial<BySessionSlice>) => {
    state = { ...state, ...fn(state) };
  };
  return {
    set,
    messages: () => state.bySession.k.messages,
    receipts: () => state.bySession.k.historyReceipts,
  };
}

describe("interleaved owners", () => {
  it.each([true, false])("keeps one Markdown reply per run (separate flushes: %s)", separate => {
    const h = harness();
    bufferStreamPart("k", "delta", "**你好", "model A", "low", "A");
    if (separate) flushPendingStreams(h.set);
    bufferStreamPart("k", "delta", "answer B", "model B", "high", "B");
    if (separate) flushPendingStreams(h.set);
    const before = h.messages();
    bufferStreamPart("k", "delta", "🙂**", "model A", "low", "A");
    flushPendingStreams(h.set);
    expect(h.messages()).toMatchObject([
      { seq: 1, text: "**你好🙂**", model: "model A", effort: "low", runId: "A" },
      { seq: 2, text: "answer B", model: "model B", effort: "high", runId: "B" },
    ]);
    expect(buildRows(h.messages())).toMatchObject([
      { kind: "msg", turnFinal: true }, { kind: "msg", turnFinal: true },
    ]);
    if (separate) {
      expect(before[0].text).toBe("**你好");
      expect(h.messages()[1]).toBe(before[1]);
    }
  });

  it("crosses a sibling's tool and a late receipt, but splits at an owned tool start", () => {
    const h = harness();
    bufferStreamPart("k", "delta", "one", null, null, "A");
    appendToolMessages(h.set, "k", [{ text: "Read" }], "B", "B");
    bufferStreamPart("k", "delta", " two", null, null, "A");
    appendToolMessages(h.set, "k", [{ text: "Read", toolCallId: "a" }], null, "A");
    bufferStreamPart("k", "delta", "three", null, null, "A");
    appendToolMessages(h.set, "k", [{ text: "Read", toolCallId: "a", patch: true, result: "ok" }], null, "A");
    bufferStreamPart("k", "delta", " four", null, null, "A");
    flushPendingStreams(h.set);
    expect(h.messages()).toMatchObject([
      { seq: 1, text: "one two", live: false }, { seq: 2, runId: "B" },
      { seq: 3, runId: "A", result: "ok" }, { seq: 4, text: "three four", live: true },
    ]);
    expect(h.messages()[0].model).toBeUndefined();
  });

  it("retains phase and selection across coalescing, key adoption, draining and settlement", () => {
    bufferStreamPart("k", "delta", "old", "first", "low", "A");
    bufferStreamPart("draft", "delta", "new", "second", "high", "A", 1);
    bufferStreamPart("draft", "delta", "!", "second", "high", "A", 1);
    migratePendingStream("draft", "k");
    const old = drainPendingRun(EMPTY_SESSION, "k", "A", 0);
    const both = drainPendingRun({ ...EMPTY_SESSION, messages: old }, "k", "A", 1);
    expect(old).toHaveLength(1);
    const settled = settleLiveRowsForRun(both, "A", 1);
    expect(settled[0]).toBe(old[0]);
    expect(settled).toMatchObject([
      { text: "old", live: true, model: "first", effort: "low" },
      { text: "new!", live: false, model: "second", effort: "high", runPhase: 1 },
    ]);
  });

  it("matches repeated tool ids and names only in the reporting phase, including history receipts", () => {
    const h = harness();
    const tool = { text: "Read", toolCallId: "same" };
    appendToolMessages(h.set, "k", [tool], null, "A");
    const first = h.messages()[0];
    appendToolMessages(h.set, "k", [{ ...tool, patch: true, result: "late" }], null, "A", 1);
    appendToolMessages(h.set, "k", [tool], null, "A", 1);
    appendToolMessages(h.set, "k", [{ text: "Read", patch: true, args: { n: 1 } }], null, "A", 1);
    appendToolMessages(h.set, "k", [{ ...tool, patch: true, result: "second" }], null, "A", 1);
    expect(h.messages()[0]).toBe(first);
    expect(h.messages()[1]).toMatchObject({ runPhase: 1, args: { n: 1 }, result: "second" });
    const receipt = { ...tool, runId: "A", runPhase: 1, result: "replayed" };
    const rows = applyHistoryReceipts(h.messages(), new Map([["same", receipt]]));
    expect(rows[0]).toBe(first);
    expect(rows[1].result).toBe("replayed");
  });

  it("does not join a resumed per-file receipt to the prior phase's Codex patch", () => {
    const h = harness();
    const parent = { text: "apply_patch", toolCallId: "change" };
    const child = { ...parent, toolCallId: "codex:file:change:0" };
    appendToolMessages(h.set, "k", [parent], null, "A");
    const previous = h.messages()[0];
    appendToolMessages(h.set, "k", [child], null, "A", 1);
    const result = { status: "completed", details: { path: "resumed.md" } };
    appendToolMessages(h.set, "k", [{ ...child, patch: true, result }], null, "A", 1);
    expect(h.messages()[0]).toBe(previous);
    expect(h.messages()[1]).toMatchObject({ runId: "A", runPhase: 1, result });
  });

  it("keeps receipts for reused ids while a history page is in flight", () => {
    const h = harness();
    h.set(() => ({ bySession: { k: { ...EMPTY_SESSION, loading: true, historyReadId: 1 } } }));
    for (const [runId, phase] of [["A", 0], ["B", 0], ["A", 1]] as const) {
      appendToolMessages(h.set, "k", [{
        text: "Read", toolCallId: "call", patch: true, result: `${runId}-${phase}`,
      }], null, runId, phase);
    }
    const row = { role: "tool", text: "Read", toolCallId: "call", ts: null };
    const history = applyHistoryReceipts([
      { ...row, seq: 1, runId: "A" }, { ...row, seq: 2, runId: "B" },
      { ...row, seq: 3, runId: "A", runPhase: 1 }, { ...row, seq: 4 },
    ], h.receipts());
    expect(history.map(r => r.result)).toEqual(["A-0", "B-0", "A-1", undefined]);
  });

  it("respects an owned role change and a new user request even with stale live flags", () => {
    const chunk = { kind: "delta" as const, runId: "A", text: "next" };
    const first = applyStreamParts([], [chunk], null)[0];
    for (const boundary of [{ role: "user" }, { role: "question", runId: "A" }]) {
      const middle = { ...boundary, seq: 2, text: "question", ts: null, live: true };
      const result = applyStreamParts([first, middle], [chunk], null);
      expect(result[0]).toBe(first);
      expect(result[2]).toMatchObject({ seq: 3, text: "next", runId: "A" });
    }
  });
});

describe("single tool events across flushes", () => {
  it("flushes and settles only a stopped run while another run remains buffered", () => {
    const session = { ...EMPTY_SESSION, messages: [] };
    bufferStreamPart("k", "delta", "A text", null, null, "A");
    bufferStreamPart("k", "delta", "B text", null, null, "B");

    const afterStop = settleLiveRowsForRun(drainPendingRun(session, "k", "A"), "A");
    expect(afterStop).toHaveLength(1);
    expect(afterStop[0]).toMatchObject({ text: "A text", runId: "A", live: false });

    const afterB = applyStreamParts(afterStop, [{ kind: "delta", text: "B text", runId: "B" }], null);
    expect(afterB).toHaveLength(2);
    expect(afterB[1]).toMatchObject({ text: "B text", runId: "B", live: true });
    expect(settleLiveRowsForRun(afterB, "B").every((message) => !message.live)).toBe(true);
    expect(afterB.map((message) => message.text).join("")).toContain("A textB text");
    drainPendingRun({ ...session, messages: afterB }, "k", "B");
  });

  it("settles only the tool's run while preserving concurrent and history rows", () => {
    const history: Message = Object.freeze({ seq: 1, role: "assistant", text: "history", live: true, ts: null });
    const other: Message = Object.freeze({ seq: 2, role: "assistant", text: "other", runId: "other", live: true, ts: null });
    const current: Message = Object.freeze({ seq: 3, role: "assistant", text: "current", runId: "current", live: true, ts: null });
    const original = [history, other, current];
    Object.freeze(original);
    const h = harness();
    h.set(() => ({ bySession: { k: { ...EMPTY_SESSION, messages: original } } }));

    appendToolMessages(h.set, "k", [{ text: "Read" }], null, "current");

    expect(h.messages()[0]).toBe(history);
    expect(h.messages()[1]).toBe(other);
    expect(h.messages()[2]).toMatchObject({ text: "current", runId: "current", live: false });
    expect(h.messages()[3]).toMatchObject({ role: "tool", text: "Read", runId: "current", seq: 4 });
    expect(current.live).toBe(true);
  });

  it("scopes same-name and same-id receipts to their concurrent run", () => {
    const h = harness();
    for (const id of ["a", "b"]) {
      appendToolMessages(h.set, "k", [{ text: "Read", toolCallId: "call" }], null, id);
    }
    appendToolMessages(h.set, "k", [{ text: "Read", patch: true, result: "first" }], null, "a");
    expect(h.messages()[0].result).toBe("first");
    expect(h.messages()[1].result).toBeUndefined();
    appendToolMessages(h.set, "k", [{ text: "Read", toolCallId: "call", patch: true, result: "updated" }], null, "a");
    expect(h.messages()[0].result).toBe("updated");
    expect(h.messages()[1].result).toBeUndefined();
  });

  it("never folds per-file receipts onto another run's Codex patch", () => {
    const h = harness();
    const parent = { text: "apply_patch", toolCallId: "call" };
    const child = { ...parent, toolCallId: "codex:file:call:0" };
    appendToolMessages(h.set, "k", [parent], null, "a");
    appendToolMessages(h.set, "k", [child], null, "b");
    const result = { status: "completed", details: { path: "b.md" } };
    appendToolMessages(h.set, "k", [{ ...child, patch: true, result }], null, "b");
    expect(h.messages()[0].result).toBeUndefined();
    expect(h.messages()[1]).toMatchObject({ runId: "b", result });
  });

  it("stores args on a new tool row", () => {
    const h = harness();
    appendToolMessages(h.set, "k", [{ text: "Read", path: "src/a.ts", args: { file_path: "src/a.ts" } }], null);
    expect(h.messages()).toHaveLength(1);
    expect(h.messages()[0]).toMatchObject({
      role: "tool",
      text: "Read",
      path: "src/a.ts",
      args: { file_path: "src/a.ts" },
    });
  });

  it("patches the oldest args-less tool row of the same name", () => {
    const h = harness();
    appendToolMessages(h.set, "k", [{ text: "Read" }], null);
    appendToolMessages(h.set, "k", [{ text: "Read" }], null);
    appendToolMessages(h.set, "k", [{ text: "Read", path: "src/a.ts", args: { file_path: "src/a.ts" }, patch: true }], null);
    expect(h.messages()).toHaveLength(2);
    expect(h.messages()[0].args).toEqual({ file_path: "src/a.ts" });
    expect(h.messages()[0].path).toBe("src/a.ts");
    expect(h.messages()[1].args).toBeUndefined();
  });

  it("drops a patch when no matching args-less row exists", () => {
    const h = harness();
    appendToolMessages(h.set, "k", [{ text: "Read", path: "src/a.ts", args: { file_path: "src/a.ts" } }], null);
    appendToolMessages(h.set, "k", [{ text: "Read", path: "src/b.ts", args: { file_path: "src/b.ts" }, patch: true }], null);
    expect(h.messages()).toHaveLength(1);
    expect(h.messages()[0].path).toBe("src/a.ts");
  });

  it("settles parallel same-name calls on their own ids, not the first row", () => {
    // Four TaskCreate in one batch share a name, so a name-keyed result patch
    // can only ever land on one of them; every later id then goes missing and
    // the task list keeps reading "pending".
    const h = harness();
    const created = (id: string, subject: string) => ({
      text: "TaskCreate",
      args: { subject },
      todos: { replace: false, items: [{ content: subject, status: "pending" as const }] },
      toolCallId: id,
    });
    appendToolMessages(
      h.set,
      "k",
      [created("c1", "A"), created("c2", "B"), created("c3", "C"), created("c4", "D")],
      null,
    );
    appendToolMessages(
      h.set,
      "k",
      [
        { text: "TaskCreate", patch: true, toolCallId: "c1", result: "Task #1 created successfully: A" },
        { text: "TaskCreate", patch: true, toolCallId: "c2", result: "Task #2 created successfully: B" },
        { text: "TaskCreate", patch: true, toolCallId: "c3", result: "Task #3 created successfully: C" },
        { text: "TaskCreate", patch: true, toolCallId: "c4", result: "Task #4 created successfully: D" },
      ],
      null,
    );
    expect(h.messages().map((m) => m.result)).toEqual([
      "Task #1 created successfully: A",
      "Task #2 created successfully: B",
      "Task #3 created successfully: C",
      "Task #4 created successfully: D",
    ]);
  });

  it("stamps model and effort on assistant stream messages", () => {
    const out = applyStreamParts([], [{ kind: "delta", text: "hello" }], "gemini-3.8-flash", "high");
    expect(out).toHaveLength(1);
    expect(out[0]).toMatchObject({
      role: "assistant",
      text: "hello",
      model: "gemini-3.8-flash",
      effort: "high",
    });
  });
});

describe("applyStreamParts / settleLiveRows contract", () => {
  it("never merges or settles live history and another run into the current reply", () => {
    const history: Message = { seq: 1, role: "assistant", text: "history", live: true, ts: null };
    const other: Message = { seq: 2, role: "assistant", text: "other", live: true, ts: null, runId: "other" };
    const messages = [history, other];
    const streamed = applyStreamParts(messages, [
      { kind: "delta", text: "new", runId: "current" },
      { kind: "thinking", text: "思考 🙂", runId: "current" },
      { kind: "delta", text: " reply", runId: "current" },
    ], null);
    expect(streamed[0]).toBe(history);
    expect(streamed[1]).toBe(other);
    expect(streamed[2]).toMatchObject({ role: "assistant", text: "new reply", runId: "current" });
    const settled = settleLiveRowsForRun(streamed, "current");
    expect(settled[0]).toBe(history);
    expect(settled[1]).toBe(other);
    expect(settled.slice(2).every(m => m.live === false)).toBe(true);
    expect(settleLiveRowsForRun(settled, "current")).toBe(settled);
  });
  it("preserves immutable history, sequence and mixed-role order", () => {
    const original: Message[] = [
      Object.freeze({ seq: 1, role: "user", text: "question", ts: null }),
      Object.freeze({ seq: 2, role: "assistant", text: "start", live: true, ts: null }),
    ];
    Object.freeze(original);
    const result = applyStreamParts(original, [
      { kind: "delta", text: " one" },
      { kind: "thinking", text: "reason" },
      { kind: "thinking", text: " more" },
      { kind: "delta", text: "answer" },
    ], "model");
    // omp interleaves the channels within ONE assistant message, so the
    // trailing delta folds back into the earlier live assistant row,
    // skipping the live thinking row — text stays one continuous document.
    expect(result.map((m) => [m.seq, m.role, m.text])).toEqual([
      [1, "user", "question"],
      [2, "assistant", "start oneanswer"],
      [3, "thinking", "reason more"],
    ]);
    expect(original[1].text).toBe("start");
    expect(result[0]).toBe(original[0]);
  });

  it("returns the original array for empty or textless parts", () => {
    const original: Message[] = [Object.freeze({ seq: 1, role: "user", text: "question", ts: null })];
    expect(applyStreamParts(original, [], null)).toBe(original);
    expect(applyStreamParts(original, [{ kind: "delta", text: "" }], null)).toBe(original);
  });

  it("settleLiveRows clears every live flag", () => {
    const result = applyStreamParts([], [{ kind: "delta", text: "hello" }], null);
    expect(settleLiveRows(result).every((m) => !m.live)).toBe(true);
  });
});
