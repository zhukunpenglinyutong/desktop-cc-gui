import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { claudeTaskReports } from "../components/agent-task-steps/subagent-protocol";
import {
  appendToolMessages, applyStreamParts, settleLiveRows, EMPTY_SESSION, type BySessionSlice,
  setSessionFlag, moveSessionFlag,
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
    delta: (text: string) => set((s) => ({ bySession: { k: { ...s.bySession.k, messages: applyStreamParts(s.bySession.k.messages, [{ kind: "delta", text }], null) } } })),
    messages: () => state.bySession.k.messages,
  };
}

describe("single tool events across flushes", () => {
  it("orders the first live failure after the imported transcript's larger sequence", () => {
    const h = harness();
    h.set(s => ({ bySession: { k: { ...s.bySession.k, messages: [
      { seq: 3000, receiptOrder: 3000, role: "tool", text: "Agent", ts: null, toolCallId: "launch" },
      { seq: 3001, receiptOrder: 3001, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id: "t", tool_use_id: "launch", status: "running" } } },
    ] } } }));
    appendToolMessages(h.set, "k", [
      { text: "Agent", toolCallId: "launch", patch: true, result: { isError: true } },
    ], null);
    expect(claudeTaskReports(h.messages()).byToolCall.get("launch")?.state).toBe("failed");
  });

  it("binds a split TaskStop dispatch once and stamps its late receipt after task id reuse", () => {
    const h = harness();
    const status = (call: string, state: string) => h.set(s => {
      const session = s.bySession.k;
      const message = {
        seq: session.messages.length + 1, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id: "t", event: "started", tool_use_id: call, status: state } },
      };
      return { bySession: { k: { ...session, messages: [...session.messages, message] } } };
    });
    appendToolMessages(h.set, "k", [{ text: "Agent", toolCallId: "a" }], null);
    status("a", "running");
    appendToolMessages(h.set, "k", [
      { text: "TaskStop", toolCallId: "stop" },
      { text: "TaskStop", toolCallId: "stop", patch: true, args: { task_id: "t" } },
    ], null);
    const dispatch = h.messages().at(-1)!;
    expect(dispatch.claudeStopTarget).toMatchObject({ taskId: "t", toolCallId: "a", generation: 1 });
    appendToolMessages(h.set, "k", [{ text: "Agent", toolCallId: "b" }], null);
    status("b", "running");
    appendToolMessages(h.set, "k", [
      { text: "TaskStop", toolCallId: "ambiguous", args: { task_id: "t" } },
      { text: "TaskStop", toolCallId: "stop", patch: true, result: { subtype: "success" } },
    ], null);
    const receipt = h.messages().find(m => m.toolCallId === "stop")!;
    expect(receipt.claudeStopTarget).toBe(dispatch.claudeStopTarget);
    expect(receipt.receiptOrder).toBeGreaterThan(h.messages().at(-1)!.receiptOrder!);
    expect(h.messages().at(-1)!.claudeStopTarget).toBeUndefined();
    expect(claudeTaskReports(h.messages()).byTaskId.get("t")?.map(task => task.state))
      .toEqual(["stopped", "active"]);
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

  it("does not route an unknown tool call receipt to a same-name sibling", () => {
    const h = harness();
    appendToolMessages(h.set, "k", [
      { text: "Bash", args: { command: "sleep 120" }, toolCallId: "call-a" },
      { text: "Bash", args: { command: "sleep 180" }, toolCallId: "call-b" },
    ], null);

    appendToolMessages(h.set, "k", [
      { text: "Bash", patch: true, toolCallId: "unknown-call", result: { status: "completed" } },
    ], null);

    expect(h.messages().map((message) => message.result)).toEqual([undefined, undefined]);
  });

  it("keeps Codex partial command output on its own tool call", () => {
    const h = harness();
    appendToolMessages(h.set, "k", [
      { text: "exec_command", args: { cmd: "sleep 120" }, toolCallId: "call-a" },
      { text: "exec_command", args: { cmd: "sleep 180" }, toolCallId: "call-b" },
    ], null);

    appendToolMessages(h.set, "k", [
      { text: "exec_command", patch: true, partialResult: true, toolCallId: "call-b", result: { aggregatedOutput: "B output" } },
      { text: "exec_command", patch: true, partialResult: true, toolCallId: "missing-call", result: { aggregatedOutput: "stray output" } },
    ], null);

    expect(h.messages().map((message) => message.result)).toEqual([undefined, { aggregatedOutput: "B output", partialResult: true }]);
  });

  it("settles live text only when a new call reaches its ordered position", () => {
    const h = harness();
    h.delta("live reply");
    appendToolMessages(h.set, "k", [
      { text: "prior result", patch: true, result: "done" },
      { text: "exec_command", toolCallId: "next" },
    ], null);
    expect(h.messages().find(message => message.role === "assistant")?.live).toBe(false);
    expect(h.messages().at(-1)).toMatchObject({ role: "tool", toolCallId: "next" });
  });

  it("keeps Chinese, emoji and Markdown in one live reply across command output and unknown errors", () => {
    const h = harness();
    appendToolMessages(h.set, "k", [{ text: "exec_command", toolCallId: "c" }], null);
    h.delta("**中文");
    const reply = h.messages()[1];
    appendToolMessages(h.set, "k", [
      { text: "exec_command", patch: true, partialResult: true, toolCallId: "c", result: { aggregatedOutput: "log" } },
      { text: "", patch: true, toolCallId: "missing", result: { isError: true } },
    ], null);
    expect(h.messages()[1]).toBe(reply);
    h.delta("🧪**");
    expect(h.messages().filter((m) => m.role === "assistant")).toMatchObject([{ text: "**中文🧪**", live: true }]);
    expect(h.messages()).toHaveLength(2);
  });

  it("does not overwrite a successful Read from an unknown nameless failure receipt", () => {
    const h = harness();
    appendToolMessages(h.set, "k", [{ text: "Read", toolCallId: "read", result: "original content" }], null);
    const before = h.messages();
    appendToolMessages(h.set, "k", [{ text: "", patch: true, toolCallId: "unknown", result: { isError: true, aggregatedOutput: "error" } }], null);
    expect(h.messages()).toBe(before);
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
