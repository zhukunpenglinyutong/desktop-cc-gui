import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import {
  appendToolMessages, applyStreamParts, settleLiveRows, settleLiveRowsForRun, EMPTY_SESSION, type BySessionSlice,
  setSessionFlag, moveSessionFlag, bufferStreamPart, drainPendingRun,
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
  };
}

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
