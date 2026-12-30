import { describe, expect, it } from "vitest";
import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";
import {
  deriveAgentTaskSteps,
  deriveEditedFiles,
  deriveMainFlowSteps,
  deriveSessionRunGraph,
  groupMainPhases,
  deriveTodoList,
  agentState,
  subagentRefsFromArgs,
} from "./agent-task-steps";
import { claudeTaskReports, nativeTaskBinding } from "./agent-task-steps/subagent-protocol";

function tool(seq: number, text: string, args?: unknown, result?: unknown): Message {
  return { seq, role: "tool", text, ts: null, args, result } as Message;
}

function claudeTask(seq: number, task: Record<string, unknown>): Message {
  return { seq, role: AGENT_STATUS_ROLE, text: "", ts: new Date(seq * 1000).toISOString(), result: { claudeTask: task } };
}

describe("merged edit receipts", () => {
  it("normalizes aliases and accepts result-only edit paths", () => {
    const rows = [tool(1, "edit", undefined, { details: { perFileResults: [
      { path: "src/a.ts" }, { path: "/ws/src/a.ts", diff: "+one" },
    ] } })];
    expect(deriveEditedFiles(rows, "/ws")).toEqual(["src/a.ts"]);
  });

  it("omits rejected edits while retaining confirmed partial writes", () => {
    const rows = [
      { ...tool(1, "edit", { path: "rejected.ts" }, { isError: true }), path: "rejected.ts" },
      tool(2, "edit", undefined, { details: { rejected: "some edits rejected", perFileResults: [
        { path: "/ws/applied.ts", diff: "+one" },
        { path: "/ws/rejected.ts", rejected: true },
      ] } }),
    ];
    expect(deriveEditedFiles(rows, "/ws")).toEqual(["applied.ts"]);
  });
});

describe("native Claude task reports", () => {
  const launch = { ...tool(1, "Bash", { command: "sleep 5", run_in_background: true }), toolCallId: "launch" };
  const task = { id: "bg", tool_use_id: "launch", is_backgrounded: true };

  it.each(["paused", "failed", "stopped"])("updates logs without changing a %s task's verdict or time", (status) => {
    const native = [launch, claudeTask(2, { ...task, status })];
    const legacy = [{ ...launch, result: { task_id: task.id, status } }];
    for (const rows of [native, legacy]) {
      const before = deriveSessionRunGraph(rows, [], false, "claude").backgroundTasks[0];
      expect(before.state).toBe(status);
      for (const result of ["one log line", { status: "success", stdout: "one log line" }]) {
        const read = { ...tool(3, "TaskOutput", { task_id: task.id }, result), ts: new Date(3000).toISOString() };
        const graph = deriveSessionRunGraph([...rows, read], [], false, "claude");
        expect(graph.backgroundTasks).toMatchObject([{ state: status, output: "one log line", endedAtMs: before.endedAtMs }]);
        expect(graph.completedCount).toBe(0);
      }
    }
  });

  it.each([{ isError: true, error: "read timed out" }, { status: "timeout" }])(
    "keeps accepting progress after a TaskOutput read error %j", (result) => {
      const rows = [
        launch, claudeTask(2, { ...task, status: "running" }),
        tool(3, "TaskOutput", { task_id: task.id }, result),
      ];
      expect(deriveSessionRunGraph(rows, [], false, "claude").activeCount).toBe(1);
      const progress = claudeTask(4, { id: task.id, event: "progress", status: "running", summary: "still working" });
      expect(claudeTaskReports([...rows, progress]).byToolCall.get("launch"))
        .toMatchObject({ state: "active", summary: "still working" });
    },
  );

  it.each([
    [{ exitCode: 0 }, "complete"],
    [{ exit_code: 2 }, "failed"],
    [{ status: "success", task: { status: "failed" } }, "failed"],
    [{ status: "success", task: { exit_code: 0 } }, "complete"],
  ] as const)(
    "uses the explicit target status or exit %j on a nonblocking read", (exit, state) => {
      const rows = [
        launch, claudeTask(2, { ...task, status: "running" }),
        tool(3, "TaskOutput", { task_id: task.id, block: false }, { ...exit, stdout: "last line" }),
      ];
      const graph = deriveSessionRunGraph(rows, [], false, "claude");
      expect(graph.backgroundTasks).toMatchObject([{ state, output: "last line" }]);
      expect(graph.completedCount).toBe(state === "complete" ? 1 : 0);
    },
  );

  it("keeps an active task unconfirmed on unstructured output or an invalid exit", () => {
    const rows = [launch, claudeTask(2, { ...task, status: "running" })];
    for (const result of ["Process exited with code 2", { exit_code: "0" }, { exitCode: 1.5 }, { subtype: "success" }]) {
      const graph = deriveSessionRunGraph([...rows, tool(3, "TaskOutput", { task_id: task.id }, result)], [], false, "claude");
      expect(graph.activeCount).toBe(1);
      expect(graph.completedCount).toBe(0);
    }
  });

  it("enriches one call-only generation with a late run and keeps its details through failure", () => {
    const rows = [
      launch,
      claudeTask(2, { ...task, event: "started", status: "running", description: "original", model: "model-a" }),
      claudeTask(3, { ...task, event: "progress", run_id: "A", status: "running", last_tool_name: "Read" }),
      claudeTask(4, { id: task.id, run_id: "A", status: "failed", summary: "exit 2" }),
    ];
    const reports = claudeTaskReports(rows);
    expect(reports.byId.size).toBe(1);
    expect(reports.byTaskId.get(task.id)).toMatchObject([{
      generation: 1, runId: "A", description: "original", model: "model-a", activity: [{ label: "Read" }],
      state: "failed", summary: "exit 2",
    }]);
    expect(reports.byId.get("bg\u0000A")).toBe(reports.byToolCall.get("launch"));
    expect(deriveSessionRunGraph(rows, [], false, "claude").backgroundTasks).toMatchObject([{
      nativeTaskRunId: "A", nativeTaskRunAmbiguous: false, state: "failed",
    }]);
  });

  it("keeps a directed stop captured before the run id arrived on its original generation", () => {
    const rows = [
      launch, claudeTask(2, { ...task, event: "started", status: "running" }),
      { ...tool(3, "TaskStop", { task_id: task.id }, { subtype: "success" }), receiptOrder: 5,
        claudeStopTarget: { taskId: task.id, toolCallId: "launch", generation: 1 } },
      claudeTask(4, { ...task, event: "progress", run_id: "A", status: "running" }),
    ];
    expect(deriveSessionRunGraph(rows, [], true, "claude").backgroundTasks)
      .toMatchObject([{ state: "stopped", nativeTaskRunId: "A" }]);
  });

  it("ignores a runless old stop when the task and call ids are shared by two runs", () => {
    const rows = [
      launch,
      claudeTask(2, { ...task, run_id: "A", event: "started", status: "running" }),
      claudeTask(3, { ...task, run_id: "B", event: "started", status: "running" }),
      claudeTask(4, { ...task, event: "notification", status: "stopped" }),
      claudeTask(5, { ...task, run_id: "B", event: "progress", status: "running", summary: "new" }),
    ];
    const reports = claudeTaskReports(rows);
    expect(reports.byTaskId.get(task.id)).toMatchObject([
      { runId: "A", state: "active" }, { runId: "B", state: "active", summary: "new" },
    ]);
    expect(nativeTaskBinding(reports, "launch")).toMatchObject({ nativeTaskId: undefined, nativeTaskRunAmbiguous: true });
    const failed = { ...launch, result: { isError: true }, receiptOrder: 6 };
    expect(claudeTaskReports([failed, ...rows.slice(1)]).byTaskId.get(task.id)?.map(run => run.state))
      .toEqual(["active", "active"]);
  });

  it("does not assume a run-only report belongs to an earlier call-only generation", () => {
    const rows = [
      launch, claudeTask(2, { ...task, event: "started", status: "running" }),
      claudeTask(3, { id: task.id, run_id: "B", status: "running" }),
      claudeTask(4, { id: task.id, status: "stopped" }),
    ];
    const reports = claudeTaskReports(rows);
    expect(reports.byTaskId.get(task.id)).toMatchObject([
      { toolCallId: "launch", state: "active" }, { runId: "B", state: "active" },
    ]);
    expect(nativeTaskBinding(reports, "launch")).toMatchObject({ nativeTaskRunId: undefined, nativeTaskRunAmbiguous: true });
  });

  it("settles both reused generations on process exit for live and folded Claude rows", () => {
    const calls = [launch, { ...launch, seq: 3, toolCallId: "retry" }];
    const starts = calls.map((call, i) => claudeTask(call.seq + 1, {
      ...task, tool_use_id: call.toolCallId, run_id: String(i), event: "started", status: "running",
    }));
    const stops = calls.map((_, i) => claudeTask(5 + i, { id: task.id, run_id: String(i), status: "stopped" }));
    const live = [calls[0], starts[0], calls[1], starts[1], ...stops].map(row => ({ ...row, receiptOrder: row.seq }));
    const folded: Message[] = JSON.parse(JSON.stringify(live.slice(0, 4)));
    const graph = deriveSessionRunGraph(live, [], false, "claude");
    expect(graph.backgroundTasks).toMatchObject([
      { toolCallId: "launch", nativeTaskRunId: "0", state: "stopped" },
      { toolCallId: "retry", nativeTaskRunId: "1", state: "stopped" },
    ]);
    expect(graph.activeCount).toBe(0);
    expect(graph.completedCount).toBe(0);
    expect(deriveSessionRunGraph(live.slice(4), folded, false, "claude")).toEqual(graph);
  });

  it.each(["Agent", "Bash"])("isolates %s runless starts, including an unbound successor", (kind) => {
    const dispatch = (seq: number, toolCallId: string) => ({
      ...tool(seq, kind, { description: toolCallId, command: "sleep 5", run_in_background: true }), toolCallId,
    });
    const rows = [
      dispatch(1, "old"),
      claudeTask(2, { id: "t", event: "started", tool_use_id: "old", status: "running" }),
      claudeTask(3, { id: "t", status: "completed" }),
      dispatch(4, "new"),
      claudeTask(5, { id: "t", event: "started", status: "running" }),
    ];
    const project = (messages: Message[]) => {
      const graph = deriveSessionRunGraph(messages, [], true, "claude");
      return kind === "Agent" ? graph.subagents : graph.backgroundTasks;
    };
    const unbound = project(rows);
    expect(unbound[0]).toMatchObject({ state: "complete", toolCallId: "old" });
    expect(unbound[1].nativeTaskId).toBeUndefined();
    const bound = project([...rows.slice(0, 4),
      claudeTask(5, { id: "t", event: "started", tool_use_id: "new", status: "running" }),
      tool(6, "TaskStop", { task_id: "t" }, "stopped"),
    ]);
    expect(bound).toMatchObject([
      { state: "complete", toolCallId: "old" },
      { state: "active", toolCallId: "new", nativeTaskId: "t" },
    ]);
  });

  it.each(["Agent", "Bash"])("orders a patched %s failure after earlier running telemetry", (kind) => {
    const rows = [
      { ...tool(1, kind, { command: "sleep 10", run_in_background: true }, {
        isError: true, output: "command failed",
      }), toolCallId: "launch", receiptOrder: 3 },
      { ...claudeTask(2, { id: "t", tool_use_id: "launch", status: "running" }), receiptOrder: 2 },
    ];
    const graph = deriveSessionRunGraph(rows, [], true, "claude");
    expect(kind === "Agent" ? graph.subagents : graph.backgroundTasks).toMatchObject([
      { state: "failed", toolCallId: "launch", nativeTaskId: "t" },
    ]);
    expect(graph.activeCount).toBe(0);
  });

  it.each(["Agent", "Bash"])("keeps a delayed %s stop on the dispatch generation across reuse", (kind) => {
    const start = (seq: number, call: string) => ({
      ...tool(seq, kind, { description: call, command: "sleep 2", run_in_background: true }), toolCallId: call,
    });
    const rows = [
      start(1, "a"),
      claudeTask(2, { id: "t", event: "started", tool_use_id: "a", status: "running" }),
      { ...tool(3, "TaskStop", { task_id: "t" }, "stopped"), toolCallId: "stop-a", receiptOrder: 6 },
      start(4, "b"),
      claudeTask(5, { id: "t", event: "started", tool_use_id: "b", status: "running" }),
    ];
    const project = (messages: Message[]) => {
      const graph = deriveSessionRunGraph(messages, [], true, "claude");
      return kind === "Agent" ? graph.subagents : graph.backgroundTasks;
    };
    expect(project(rows)).toMatchObject([
      { state: "active", nativeTaskRunAmbiguous: true, toolCallId: "a" },
      { state: "active", nativeTaskRunAmbiguous: false, toolCallId: "b" },
    ]);
    const claudeStopTarget = { taskId: "t", toolCallId: "a", generation: 1 };
    expect(project(rows.map((row) => row.seq === 3 ? { ...row, claudeStopTarget } : row))
      .map(({ state }) => state)).toEqual(["stopped", "active"]);
  });

  it("applies only the captured generation's TaskOutput, in receipt order", () => {
    const rows = [
      { ...tool(1, "Bash", { command: "sleep 5", run_in_background: true }), toolCallId: "a" },
      claudeTask(2, { id: "t", run_id: "A", tool_use_id: "a", status: "completed" }),
      { ...tool(3, "Bash", { command: "sleep 6", run_in_background: true }), toolCallId: "b" },
      claudeTask(4, { id: "t", run_id: "B", tool_use_id: "b", status: "running" }),
    ];
    const receipt = tool(5, "TaskOutput", { task_id: "t" }, { status: "completed", stdout: "final line" });
    const target = { taskId: "t", runId: "B", toolCallId: "b", generation: 2 };
    const tasks = (row: Message) => deriveSessionRunGraph([...rows, row], [], true, "claude").backgroundTasks;
    for (const claudeStopTarget of [undefined, { ...target, generation: 1 }, { ...target, toolCallId: "a" }]) {
      expect(tasks({ ...receipt, claudeStopTarget }).map(({ state, output }) => [state, output]))
        .toEqual([["complete", undefined], ["active", undefined]]);
    }
    expect(tasks({ ...receipt, claudeStopTarget: target })[1]).toMatchObject({ state: "complete", output: "final line" });
    expect(tasks({ ...receipt, args: { task_id: "t", run_id: "A" }, claudeStopTarget: target })[0].output).toBe("final line");
  });

  it("uses receipt order for TaskOutput and TaskStop patches on earlier rows", () => {
    const dispatch = { ...tool(1, "Bash", { command: "sleep 2", run_in_background: true }), toolCallId: "a" };
    const running = { ...claudeTask(2, { id: "t", tool_use_id: "a", status: "running" }), receiptOrder: 2 };
    const output = { ...tool(3, "TaskOutput", { task_id: "t" }, { stdout: "final line", status: "completed" }), receiptOrder: 5 };
    const stop = { ...tool(4, "TaskStop", { task_id: "t" }, "stopped"), receiptOrder: 4 };
    const project = (messages: Message[]) => deriveSessionRunGraph(messages, [], false, "claude").backgroundTasks[0];
    expect(project([dispatch, running, output, stop])).toMatchObject({ state: "complete", output: "final line" });
    expect(project([dispatch, running, { ...output, receiptOrder: 3 }, stop])).toMatchObject({
      state: "stopped", output: "final line",
    });
  });

  it("never authorizes native control using another task id found in command output", () => {
    const rows = [
      { ...tool(1, "Bash", { command: "pnpm test", run_in_background: true }, "id: bgB"), toolCallId: "callA" },
      { ...tool(2, "Bash", { command: "pnpm build", run_in_background: true }), toolCallId: "callB" },
      claudeTask(3, { id: "bgA", tool_use_id: "callA", status: "running" }),
      claudeTask(4, { id: "bgB", tool_use_id: "callB", status: "running" }),
    ];
    expect(deriveSessionRunGraph(rows, [], false, "claude").backgroundTasks.map((t) => t.nativeTaskId)).toEqual(["bgA", "bgB"]);
    expect(deriveSessionRunGraph([rows[0], rows[1], rows[3]], [], false, "claude").backgroundTasks[0].nativeTaskId).toBeUndefined();
  });

  it("isolates reused Claude task IDs by run ID without inheriting tool bindings", () => {
    const rows = [
      { ...tool(1, "Bash", { command: "first", run_in_background: true }), toolCallId: "callA" },
      claudeTask(2, { id: "task1", run_id: "runA", tool_use_id: "callA", status: "running" }),
      { ...tool(3, "Bash", { command: "second", run_in_background: true }), toolCallId: "callB" },
      claudeTask(4, { id: "task1", run_id: "runB", status: "running" }),
      claudeTask(5, { id: "task1", run_id: "runA", status: "failed", summary: "old failure" }),
    ];
    const graph = deriveSessionRunGraph(rows, [], false, "claude");
    expect(graph.backgroundTasks[0]).toMatchObject({ nativeTaskId: "task1", nativeTaskRunId: "runA", state: "failed" });
    expect(graph.backgroundTasks[1]).toMatchObject({ nativeTaskId: undefined, nativeTaskRunId: undefined, state: "pending" });
  });

  it("does not let stale task_progress from a failed run flip a reused task id active", () => {
    const rows = [
      { ...tool(1, "Bash", { command: "first", run_in_background: true }), toolCallId: "call-a" },
      claudeTask(2, { id: "task1", run_id: "runA", tool_use_id: "call-a", status: "running", is_backgrounded: true }),
      claudeTask(3, { id: "task1", run_id: "runA", status: "failed", summary: "old failure" }),
      { ...tool(4, "Bash", { command: "second", run_in_background: true }), toolCallId: "call-b" },
      claudeTask(5, { id: "task1", run_id: "runB", tool_use_id: "call-b", status: "running", is_backgrounded: true }),
      claudeTask(6, { id: "task1", run_id: "runA", status: "running", event: "progress", last_tool_name: "Bash" }),
    ];
    const graph = deriveSessionRunGraph(rows, [], true, "claude");
    const operable = (task: (typeof graph.backgroundTasks)[number]) =>
      task.state === "active" && !!task.nativeTaskId && !task.nativeTaskRunAmbiguous;
    expect(graph.backgroundTasks[0]).toMatchObject({
      nativeTaskId: "task1", nativeTaskRunId: "runA", state: "failed", nativeTaskRunAmbiguous: false,
    });
    expect(graph.backgroundTasks[1]).toMatchObject({
      nativeTaskId: "task1", nativeTaskRunId: "runB", state: "active", nativeTaskRunAmbiguous: false,
    });
    expect(operable(graph.backgroundTasks[0])).toBe(false);
    expect(operable(graph.backgroundTasks[1])).toBe(true);
    expect(graph.activeCount).toBe(1);
  });

  it("leaves a reused task id active when a run-id-less TaskStop is ambiguous", () => {
    const rows = [
      { ...tool(1, "Bash", { command: "first", run_in_background: true }), toolCallId: "call-a" },
      claudeTask(2, { id: "task1", run_id: "runA", tool_use_id: "call-a", status: "running", is_backgrounded: true }),
      claudeTask(3, { id: "task1", run_id: "runA", status: "failed", summary: "old failure" }),
      { ...tool(4, "Bash", { command: "second", run_in_background: true }), toolCallId: "call-b" },
      claudeTask(5, { id: "task1", run_id: "runB", tool_use_id: "call-b", status: "running", is_backgrounded: true }),
      tool(6, "TaskStop", { task_id: "task1" }, "stopped"),
    ];
    expect(deriveSessionRunGraph(rows, [], true, "claude").backgroundTasks).toMatchObject([
      { nativeTaskId: "task1", nativeTaskRunId: "runA", state: "failed" },
      { nativeTaskId: "task1", nativeTaskRunId: "runB", state: "active" },
    ]);
    const targeted = [...rows.slice(0, 5), tool(6, "TaskStop", { task_id: "task1", run_id: "runB" }, "stopped")];
    expect(deriveSessionRunGraph(targeted, [], true, "claude").backgroundTasks).toMatchObject([
      { nativeTaskId: "task1", nativeTaskRunId: "runA", state: "failed" },
      { nativeTaskId: "task1", nativeTaskRunId: "runB", state: "stopped" },
    ]);
  });

  it("replays serialized Claude history with stable failure and background completion", () => {
    const rows: Message[] = JSON.parse(JSON.stringify([
      { ...tool(1, "Bash", { command: "exit 2" }, { isError: true, aggregatedOutput: "Exit code 2" }), toolCallId: "failed-call" },
      { ...tool(2, "Bash", { command: "sleep 120", run_in_background: true }, "Command running in background with ID: bg"), toolCallId: "bg-call" },
      claudeTask(3, { id: "bg", tool_use_id: "bg-call", status: "running", is_backgrounded: true }),
      claudeTask(4, { id: "bg", status: "completed" }),
    ]));
    const graph = deriveSessionRunGraph(rows, [], false, "claude");
    expect(graph.mainSteps[0].state).toBe("failed");
    expect(graph.backgroundTasks[0]).toMatchObject({ state: "complete", nativeTaskId: "bg" });
    expect(graph.completedCount).toBe(1);
    const uncertain = deriveSessionRunGraph(rows.slice(0, 2), [], false, "claude");
    expect(uncertain.backgroundTasks[0]).toMatchObject({ state: "pending", nativeTaskId: undefined });
    expect(uncertain.activeCount).toBe(0);
    expect(uncertain.completedCount).toBe(0);
  });

  it("merges TaskStop, TaskOutput and native reports in event order", () => {
    const start = { ...tool(1, "Bash", { command: "sleep 120", run_in_background: true }), toolCallId: "call" };
    const running = claudeTask(2, { id: "bg", tool_use_id: "call", status: "running" });
    const stop = tool(3, "TaskStop", { task_id: "bg" }, "stopped");
    const output = tool(4, "TaskOutput", { task_id: "bg" }, { status: "failed", exitCode: 2 });
    const graph = deriveSessionRunGraph([start, running, stop], [], false, "claude");
    expect(graph.backgroundTasks[0].state).toBe("stopped");
    expect(graph.completedCount).toBe(0);
    expect(deriveSessionRunGraph([start, running, stop, output], [], false, "claude").backgroundTasks[0].state).toBe("failed");
    expect(deriveSessionRunGraph([start, running, stop, claudeTask(4, { id: "bg", status: "failed" })], [], false, "claude").backgroundTasks[0].state).toBe("failed");
  });

  it.each([false, true])("keeps TaskOutput on its native task when the text hint comes first: %s", (hintFirst) => {
    const taskC = { ...tool(1, "Bash", { command: "sleep 120", run_in_background: true }), toolCallId: "call-c" };
    const nativeC = claudeTask(2, { id: "task1", tool_use_id: "call-c", status: "running" });
    const taskD = tool(3, "Bash", { command: "sleep 180", run_in_background: true }, "started; id: task1");
    const output = tool(4, "TaskOutput", { task_id: "task1" }, { stdout: "C-stdout", exitCode: 2 });

    const starts = hintFirst ? [taskD, taskC, nativeC] : [taskC, nativeC, taskD];
    const tasks = deriveSessionRunGraph([...starts, output], [], true, "claude").backgroundTasks;
    expect(tasks.find((task) => task.toolCallId === "call-c")).toMatchObject({
      nativeTaskId: "task1", state: "failed", output: "C-stdout",
    });
    expect(tasks.find((task) => task.seq === taskD.seq)).toMatchObject({
      nativeTaskId: undefined, state: "complete", output: "started; id: task1",
    });
  });

  it("keeps TaskStop on its native task despite a later conflicting text hint", () => {
    const rows = [
      { ...tool(1, "Bash", { command: "sleep 120", run_in_background: true }), toolCallId: "call-c" },
      claudeTask(2, { id: "task1", tool_use_id: "call-c", status: "running" }),
      tool(3, "Bash", { command: "sleep 180", run_in_background: true }, "Command running in background; id: task1"),
      tool(4, "TaskStop", { task_id: "task1" }, "stopped"),
    ];
    expect(deriveSessionRunGraph(rows, [], true, "claude").backgroundTasks).toMatchObject([
      { nativeTaskId: "task1", state: "stopped" },
      { nativeTaskId: undefined, state: "active" },
    ]);
  });

  it("still routes TaskOutput by a legacy text id when no native binding exists", () => {
    const rows = [
      tool(1, "Bash", { command: "sleep 120", run_in_background: true }, "Command running in background; id: legacy"),
      tool(2, "TaskOutput", { task_id: "legacy" }, { stdout: "legacy-stdout", exitCode: 2 }),
    ];
    expect(deriveSessionRunGraph(rows, [], true, "claude").backgroundTasks).toMatchObject([
      { taskId: "legacy", nativeTaskId: undefined, state: "failed", output: "legacy-stdout" },
    ]);
  });

  it("keeps paused and stopped tasks out of successful completion counts", () => {
    const messages = [
      { ...tool(1, "Bash", { command: "sleep 120", run_in_background: true }), toolCallId: "call-paused" },
      { ...tool(2, "Bash", { command: "sleep 180", run_in_background: true }), toolCallId: "call-stopped" },
      { ...tool(3, "Bash", { command: "exit 2", run_in_background: true }), toolCallId: "call-failed" },
      claudeTask(4, { id: "paused", tool_use_id: "call-paused", status: "paused" }),
      claudeTask(5, { id: "stopped", tool_use_id: "call-stopped", status: "stopped" }),
      claudeTask(6, { id: "failed", tool_use_id: "call-failed", status: "failed" }),
    ];
    const graph = deriveSessionRunGraph(messages, [], false, "claude");
    expect(graph.backgroundTasks.map(({ state }) => state)).toEqual(["paused", "stopped", "failed"]);
    expect(graph.completedCount).toBe(0);
    expect(graph.activeCount).toBe(0);
  });

  it("keeps a failed foreground command failed after a successful assistant reply", () => {
    const failed = { isError: true, aggregatedOutput: "Exit code 2\\ncommand failed" };
    const messages = [
      { ...tool(1, "Bash", { command: "npm test" }, failed), toolCallId: "call-failed-command" },
      { seq: 2, role: "assistant", text: "The command failed, but I completed the response.", ts: null },
    ];
    const graph = deriveSessionRunGraph(messages, [], false, "claude");
    expect(graph.mainSteps).toMatchObject([{ state: "failed", result: failed.aggregatedOutput }]);
    expect(graph.completedCount).toBe(0);
  });

  it("keeps background commands live between turns and settles only the task reported stopped", () => {
    const messages = [
      { ...tool(1, "Bash", { command: "sleep 120", run_in_background: true }), toolCallId: "call-first" },
      { ...tool(2, "Bash", { command: "sleep 180", run_in_background: true }), toolCallId: "call-second" },
      claudeTask(3, { id: "first", tool_use_id: "call-first", status: "running" }),
      claudeTask(4, { id: "second", tool_use_id: "call-second", status: "running" }),
    ];
    expect(deriveSessionRunGraph(messages, [], false, "claude").activeCount).toBe(2);
    const graph = deriveSessionRunGraph([...messages, claudeTask(5, { id: "first", status: "stopped" })], [], false, "claude");
    expect(graph.backgroundTasks).toMatchObject([
      { nativeTaskId: "first", state: "stopped", endedAtMs: 5000 },
      { nativeTaskId: "second", state: "active", endedAtMs: undefined },
    ]);
    expect(graph.activeCount).toBe(1);
  });

  it("only marks a TaskStop target stopped when its result confirms success", () => {
    const started = { ...tool(1, "Bash", { command: "sleep 120", run_in_background: true }), toolCallId: "call-a" };
    const running = claudeTask(2, { id: "task-a", tool_use_id: "call-a", status: "running" });
    const startedB = { ...tool(2, "Bash", { command: "sleep 180", run_in_background: true }), toolCallId: "call-b" };
    const runningB = claudeTask(3, { id: "task-b", tool_use_id: "call-b", status: "running" });
    const stop = (result: unknown) => tool(4, "TaskStop", { task_id: "task-a" }, result);

    const succeeded = deriveSessionRunGraph([started, running, startedB, runningB, stop({ subtype: "success" })], [], false, "claude");
    expect(succeeded.backgroundTasks.map(({ nativeTaskId, state }) => [nativeTaskId, state])).toEqual([
      ["task-a", "stopped"], ["task-b", "active"],
    ]);
    expect(succeeded.completedCount).toBe(0);

    for (const failedResult of [
      { isError: true, error: "task not found" },
      { subtype: "error", error: "permission denied" },
    ]) {
      const graph = deriveSessionRunGraph([started, running, startedB, runningB, stop(failedResult)], [], false, "claude");
      expect(graph.backgroundTasks.map(({ state }) => state)).toEqual(["active", "active"]);
      expect(graph.completedCount).toBe(0);
    }
  });

  it("treats a successful TaskStop as stopped, keeps its sibling active, and ignores a failed stop", () => {
    const messages = [
      { ...tool(1, "Bash", { command: "sleep 120", run_in_background: true }), toolCallId: "call-a" },
      { ...tool(2, "Bash", { command: "sleep 180", run_in_background: true }), toolCallId: "call-b" },
      claudeTask(3, { id: "task-a", tool_use_id: "call-a", status: "running" }),
      claudeTask(4, { id: "task-b", tool_use_id: "call-b", status: "running" }),
      { ...tool(5, "TaskStop", { task_id: "task-a" }, { subtype: "success" }), toolCallId: "stop-a" },
    ];
    expect(deriveSessionRunGraph(messages, [], false, "claude").backgroundTasks.map(({ state }) => state))
      .toEqual(["stopped", "active"]);

    const failedStop = [...messages.slice(0, 4),
      { ...tool(5, "TaskStop", { task_id: "task-a" }, { isError: true, error: "task could not be stopped" }), toolCallId: "stop-a" },
    ];
    expect(deriveSessionRunGraph(failedStop, [], false, "claude").backgroundTasks.map(({ state }) => state))
      .toEqual(["active", "active"]);
  });

  it("moves a command to the background lane when its own call is reported backgrounded", () => {
    const calls = [
      { ...tool(1, "Bash", { command: "sleep 120" }), toolCallId: "call-promoted" },
      { ...tool(2, "Bash", { command: "sleep 5" }), toolCallId: "call-foreground" },
    ];
    const foreground = claudeTask(3, { id: "foreground", tool_use_id: "call-foreground", status: "running", is_backgrounded: false });
    const messages = [...calls, foreground];
    expect(deriveSessionRunGraph(messages, [], true, "claude").backgroundTasks).toEqual([]);
    const background = claudeTask(4, { id: "native-bg", tool_use_id: "call-promoted", status: "running", is_backgrounded: true });
    const graph = deriveSessionRunGraph([...messages, background], [], false, "claude");
    expect(graph.backgroundTasks).toMatchObject([
      { nativeTaskId: "native-bg", toolCallId: "call-promoted", state: "active", command: "sleep 120" },
    ]);
    expect(graph.mainSteps.map((step) => step.seq)).toEqual([2]);
  });

  it("keeps failed subagents out of the completed count and retains their failure report", () => {
    const graph = deriveSessionRunGraph([
      { ...tool(1, "Agent", { description: "Audit", prompt: "Check the change" }, "Agent launched"), toolCallId: "call-audit" },
      { ...tool(2, "Agent", { description: "Review", prompt: "Review the patch" }), toolCallId: "call-review" },
      claudeTask(3, { id: "audit", tool_use_id: "call-audit", status: "failed", summary: "Audit failed" }),
      claudeTask(4, { id: "review", tool_use_id: "call-review", status: "completed" }),
    ], [], false, "claude");
    expect(graph.subagents).toMatchObject([
      { label: "Audit", state: "failed", result: "Audit failed", endedAtMs: 3000 },
      { label: "Review", state: "complete" },
    ]);
    expect(graph.completedCount).toBe(1);
    expect(graph.activeCount).toBe(0);
  });
});

/** The shapes omp actually writes into the session transcript. */
const DISPATCH = tool(2, "task · Dispatching parallel agents", {
  context: "# Goal ...",
  tasks: [
    { agent: "task", name: "CoreInvokeFilterParse", task: "# Target\n只改一个文件…" },
    { agent: "task", name: "IdolLiveDemosaic", task: "# Target\nIdolLive 复验…" },
    { agent: "task", name: "IdolLiveTranslate", task: "# Target\n翻译复验…" },
  ],
});
const WAIT = tool(3, "hub · Waiting for the four concurrent subagents", { i: "…", op: "wait", timeoutMs: 600000 });
const WAIT_BY_ID = tool(4, "hub · Waiting for CoreInvokeFilterParse", { i: "…", ids: ["CoreInvokeFilterParse"], op: "wait" });
/** A wait that also covers a background job id the dispatch did not name. */
const WAIT_EXTRA = tool(5, "hub · Waiting on the queue", { i: "…", ids: ["bg_4"], op: "wait" });

describe("engine status words", () => {
  /** `jobs[].status` comes verbatim from the engine. A terminal word this
   *  table misses leaves the strip running until the retry budget expires,
   *  which is the bug the hidden-delivery fold exists to fix. */
  it("settles every terminal word an engine reports", () => {
    const successful = ["completed", "complete", "succeeded", "success", "done", "finished", "idle", "parked"];
    const failed = ["failed", "error", "errored", "timed_out", "timeout"];
    const stopped = ["aborted", "cancelled", "canceled", "killed", "stopped"];
    for (const word of successful) expect(agentState(word)).toBe("complete");
    for (const word of failed) expect(agentState(word)).toBe("failed");
    for (const word of stopped) expect(agentState(word)).toBe("stopped");
    expect(agentState("paused")).toBe("paused");
  });

  it("treats only progress words as running and leaves the rest unknown", () => {
    for (const word of ["running", "pending", "queued", "active", "in_progress", " RUNNING "]) {
      expect(agentState(word)).toBe("active");
    }
    // Unknown words must stay unsettled instead of guessing a terminal state.
    expect(agentState("mystery")).toBeUndefined();
    expect(agentState(undefined)).toBeUndefined();
  });
});

describe("subagent models", () => {
  it("reads named models from Agent and Task args, nested payloads and Codex rows", () => {
    const calls = [
      tool(1, "Agent", { description: "Review", subagent_type: "reviewer", model: "  sonnet " }),
      tool(2, "Task", { subagent: { model: "gpt-6.2-sol", prompt: "Read the patch" } }),
      tool(3, "Agent", { subagent_type: "reviewer", model: "  " }, { subagent: { model: "opus" } }),
      tool(4, "Task", { subagent_type: "explorer" }),
    ];
    expect(deriveAgentTaskSteps(calls, false, "claude").map((step) => step.model)).toEqual([
      "sonnet", "gpt-6.2-sol", "opus", undefined,
    ]);

    const codex = tool(1, "spawn_agent", { tasks: [{ id: "thread-1", agent: "gpt-6.2-sol" }] });
    expect(deriveAgentTaskSteps([codex], true, "codex")[0].model).toBe("gpt-6.2-sol");
  });

  it("keeps model IDs scoped to their individual dispatch and status reports", () => {
    const dispatch = tool(1, "task", { tasks: [
      { id: "a", agent: "reviewer", model: "model-a" },
      { id: "b", agent: "explorer", subagent: { model: "model-b" } },
      { id: "c", agent: "tester" },
    ] });
    const poll = tool(2, "hub", { op: "jobs" }, {
      details: { jobs: [{ id: "c", status: "running", model: "model-c" }] },
    });
    expect(deriveAgentTaskSteps([dispatch, poll], true, "omp").map((step) => step.model)).toEqual([
      "model-a", "model-b", "model-c",
    ]);
  });
});

describe("subagent counting", () => {
  it.each([true, false])("keeps OMP instructions and results per dispatch after a top-level error (call ids: %s)", (ids) => {
    const dispatch = (seq: number, task: string, result: unknown) => ({
      ...tool(seq, "task", { tasks: [{ name: "Worker", task }] }, result),
      toolCallId: ids ? "call-" + seq : undefined,
    });
    const first = dispatch(1, "inspect files", { isError: true, output: "dispatch rejected" });
    const retry = dispatch(3, "run checks", {
      details: { progress: [{ index: 0, id: "Worker", status: "completed", result: "checks passed" }] },
    });
    const graph = deriveSessionRunGraph([first, { seq: 2, role: "user", text: "retry", ts: null }, retry], [], false, "omp");
    expect(graph.subagents).toMatchObject([
      { key: "1:dispatch:0", detail: "inspect files", state: "failed", result: "dispatch rejected" },
      { key: "3:dispatch:0", detail: "run checks", state: "complete", result: "checks passed" },
    ]);
    expect(graph.completedCount).toBe(1);
    expect(deriveAgentTaskSteps([first], true, "omp")[0].state).toBe("failed");
  });

  it("does not share a later worker's progress with an earlier dispatch lacking a receipt", () => {
    const first = { ...tool(1, "task", { tasks: [{ name: "Worker", task: "first" }] }), toolCallId: "first" };
    const next = tool(2, "task", { tasks: [{ name: "Worker", task: "second" }] }, {
      details: { progress: [{ id: "Worker", status: "completed", result: "second result" }] },
    });
    const steps = deriveAgentTaskSteps([first, next], true, "omp");
    expect(steps.map(s => [s.detail, s.state, s.result])).toEqual([
      ["first", "active", undefined], ["second", "complete", "second result"],
    ]);
    const failure = {
      ...first, seq: 3, role: AGENT_STATUS_ROLE, text: "", result: { isError: true, output: "launch failed" },
    };
    expect(deriveAgentTaskSteps([first, next, failure], true, "omp").map(s => [s.detail, s.state, s.result]))
      .toEqual([["first", "failed", "launch failed"], ["second", "complete", "second result"]]);
  });

  it("preserves explicit Codex failures and stops through done, next turn and history reload", () => {
    const rows = [tool(1, "spawn_agent", { tasks: [{ id: "a" }] }, { details: { progress: [{ id: "a", index: 0, status: "errored" }] } }),
      tool(2, "spawn_agent", { tasks: [{ id: "b" }] }, { details: { progress: [{ id: "b", index: 0, status: "stopped" }] } })];
    for (const [messages, streaming] of [[rows, true], [rows, false], [[...rows, { seq: 3, role: "user", text: "next", ts: null }], true]] as const) {
      const graph = deriveSessionRunGraph([...messages], [], streaming, "codex");
      expect(graph.subagents.map((s) => s.state)).toEqual(["failed", "stopped"]);
      expect(graph.completedCount).toBe(0);
    }
    expect(deriveAgentTaskSteps(JSON.parse(JSON.stringify(rows)), false, "codex").map((s) => s.state)).toEqual(["failed", "stopped"]);
  });

  it("does not count a Claude Agent launch error as successful work", () => {
    const graph = deriveSessionRunGraph([tool(1, "Agent", { prompt: "review" }, { isError: true, output: "launch failed" }),
      { seq: 2, role: "assistant", text: "Could not launch", ts: null }], [], false, "claude");
    expect(graph.subagents).toMatchObject([{ state: "failed", result: "launch failed" }]);
    expect(graph.completedCount).toBe(0);
  });

  it.each(["failed", "stopped", "completed"])("keeps repeated OMP dispatches separate after %s, including late old receipts", (status) => {
    const dispatch = (seq: number, call: string, result?: unknown): Message => ({ ...tool(seq, "task", { tasks: [{ name: "Worker", task: call }] }, result), toolCallId: call });
    const receipt = (seq: number, status: string, ts: string): Message => ({
      seq, role: AGENT_STATUS_ROLE, text: "", ts,
      result: { details: { jobs: [{ id: "Worker", status, result: status + " report" }] } },
    });
    const rows: Message[] = [dispatch(1, "first"), receipt(2, status, "2026-12-13T00:00:01.000Z"),
      { seq: 3, role: "user", text: "retry", ts: null }, dispatch(4, "second"), receipt(5, status, "2026-12-13T00:00:09.000Z")];
    const expected = status === "failed" ? "failed" : status === "stopped" ? "stopped" : "complete";
    expect(deriveAgentTaskSteps(rows, true, "omp").map((s) => [s.state, s.result])).toEqual([[expected, status + " report"], ["active", undefined]]);
    const currentResult = { details: { progress: [{ index: 0, id: "Worker", status: "running", result: "new progress" }] } };
    expect(deriveAgentTaskSteps([...rows.slice(0, 3), dispatch(4, "second", currentResult), rows[4]], true, "omp")
      .map((s) => [s.state, s.result])).toEqual([[expected, status + " report"], ["active", "new progress"]]);
    const newFailure = { details: { progress: [{ index: 0, id: "Worker", status: "failed", result: "new failure" }] } };
    expect(deriveAgentTaskSteps([...rows.slice(0, 3), dispatch(4, "second", newFailure), rows[4]], true, "omp")
      .map((s) => [s.state, s.result])).toEqual([[expected, status + " report"], ["failed", "new failure"]]);
    const currentState = tool(6, "hub", { op: "wait", ids: ["Worker"] }, { details: { jobs: [{ id: "Worker", status: "failed" }] } });
    const three = [...rows, currentState, dispatch(7, "third"), receipt(8, "completed", "2026-12-13T00:00:12.000Z")];
    expect(deriveAgentTaskSteps(three, true, "omp").map((s) => s.state)).toEqual([expected, "failed", "active"]);
    const reloaded = [dispatch(1, "first", { details: { progress: [{ index: 0, id: "Worker", status }] } }),
      dispatch(4, "second", { details: { progress: [{ index: 0, id: "Worker", status: "running" }] } })];
    expect(deriveAgentTaskSteps(reloaded, false, "omp").map((s) => s.state)).toEqual([expected, "active"]);
  });

  it("matches unbound OMP receipts to a same-name retry by transcript dispatch order", () => {
    const dispatch = (seq: number, task: string, ts: string): Message => ({
      ...tool(seq, "task", { tasks: [{ name: "Worker", task }] }), ts,
    });
    const receipt = (seq: number, state: string, ts: string): Message => ({
      seq, role: AGENT_STATUS_ROLE, text: "", ts,
      result: { details: { jobs: [{ id: "Worker", status: state }] } },
    });
    const first = dispatch(1, "first attempt", "2026-12-16T00:00:00Z");
    const failed = receipt(2, "failed", "2026-12-16T00:09:00Z");
    const retry = dispatch(4, "retry", "2026-12-16T00:10:00Z");
    const completed = receipt(5, "completed", "2026-12-16T00:10:30Z");
    const steps = (rows: Message[]) => deriveAgentTaskSteps(rows, false, "omp").map(({ state }) => state);

    expect(steps([first, failed, retry, completed])).toEqual(["failed", "complete"]);
    // Even if a delayed, unowned receipt is serialized between the prior
    // failure and retry dispatch, it cannot overwrite the retry's state.
    expect(steps([first, failed, receipt(3, "completed", "2026-12-16T00:09:30Z"), retry]))
      .toEqual(["complete", "active"]);
  });

  it("keeps fresh hidden OMP status visible for a retry with a distinct runtime id", () => {
    const first = tool(1, "task", { tasks: [{ name: "Worker" }] }, {
      details: { progress: [{ index: 0, id: "Worker", status: "failed" }] },
    });
    const retry = tool(2, "task", { tasks: [{ name: "Worker" }] }, {
      details: { progress: [{ index: 0, id: "Worker-2", status: "running" }] },
    });
    const status: Message = {
      seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: "2026-12-13T00:00:10.000Z",
      result: { details: { jobs: [{ id: "Worker-2", status: "completed", result: "new result" }] } },
    };
    expect(deriveAgentTaskSteps([first, retry, status], true, "omp").map((s) => [s.state, s.result]))
      .toEqual([["failed", undefined], ["complete", "new result"]]);
  });

  it("counts the agents a call names, not the call", () => {
    const steps = deriveAgentTaskSteps([DISPATCH], true, "omp");
    expect(steps.map((s) => s.label)).toEqual([
      "CoreInvokeFilterParse",
      "IdolLiveDemosaic",
      "IdolLiveTranslate",
    ]);
    expect(steps.every((s) => s.state === "active")).toBe(true);
  });

  it("does not promote background jobs to subagents", () => {
    const steps = deriveAgentTaskSteps([DISPATCH, WAIT_EXTRA], true, "omp");
    expect(steps.map((s) => s.label)).toEqual([
      "CoreInvokeFilterParse",
      "IdolLiveDemosaic",
      "IdolLiveTranslate",
    ]);
  });

  it("does not double count a wait on ids a dispatch already named", () => {
    const steps = deriveAgentTaskSteps([DISPATCH, WAIT_BY_ID], true, "omp");
    expect(steps).toHaveLength(3);

    // 父 assistant 暂停流式（streaming=false）不该把刚派出去的 subagent
    // 标 complete；只有显式 hub roster / jobs snapshot 才会推动状态。
    const settled = deriveAgentTaskSteps([DISPATCH, WAIT_BY_ID], false, "omp");
    expect(settled.every((s) => s.state === "active")).toBe(true);
  });

  it("ignores a call that names no subagent", () => {
    // Roster checks (`hub jobs`) and prose-only waits must not inflate the
    // count — they say nothing about how many agents are out there.
    expect(deriveAgentTaskSteps([WAIT], true, "omp")).toHaveLength(0);
    expect(deriveAgentTaskSteps([tool(2, "hub · Checking background job roster", { op: "jobs" })], true, "omp")).toHaveLength(0);
  });

  it("keeps agents named by a running hub snapshot active even when the host is not streaming", () => {
    const snapshot = tool(6, "hub · Waiting for workers", { op: "wait" }, {
      details: {
        op: "wait",
        jobs: [
          { id: "CoreInvokeFilterParse", type: "task", status: "running" },
          { id: "IdolLiveTranslate", type: "task", status: "running" },
        ],
      },
    });
    const steps = deriveAgentTaskSteps([DISPATCH, snapshot], false, "omp");
    expect(steps.map(({ label, state }) => ({ label, state }))).toEqual([
      { label: "CoreInvokeFilterParse", state: "active" },
      // IdolLiveDemosaic was dispatched but not mentioned in the running hub
      // snapshot. Settling the parent turn must NOT force it to "complete" —
      // the agent is still in flight and only an explicit hub status (or a
      // complete jobs roster) should settle it.
      { label: "IdolLiveDemosaic", state: "active" },
      { label: "IdolLiveTranslate", state: "active" },
    ]);
  });

  it.each(["jobs", "peers", "progress"])("applies hidden %s deliveries using jobId without creating agent steps", (bucket) => {
    const delivery: Message = {
      seq: 6,
      role: AGENT_STATUS_ROLE,
      text: "task · Worker completed",
      ts: null,
      args: { tasks: [{ name: "NotDispatched" }], ids: ["NotWaited"] },
      result: {
        details: { [bucket]: [{ jobId: " CoreInvokeFilterParse ", status: "completed" }] },
      },
    };

    expect(deriveAgentTaskSteps([DISPATCH, delivery], false, "omp").map(({ label, state }) => ({ label, state }))).toEqual([
      { label: "CoreInvokeFilterParse", state: "complete" },
      { label: "IdolLiveDemosaic", state: "active" },
      { label: "IdolLiveTranslate", state: "active" },
    ]);
    expect(deriveAgentTaskSteps([delivery], false, "omp")).toEqual([]);
  });

  it("resolves a suffixed job handle through the explicit agent identity", () => {
    const delivery: Message = {
      seq: 6,
      role: AGENT_STATUS_ROLE,
      text: "",
      ts: null,
      result: {
        details: {
          jobs: [
            // omp may suffix the background handle on collision; `agentId` is
            // the name the dispatch used.
            { jobId: "CoreInvokeFilterParse-2", agentId: "CoreInvokeFilterParse", status: "completed" },
          ],
        },
      },
    };

    expect(deriveAgentTaskSteps([DISPATCH, delivery], true, "omp").map((step) => step.state)).toEqual([
      "complete",
      "active",
      "active",
    ]);
  });

  it("prefers an explicit snapshot id and falls back to jobId for a blank id", () => {
    const delivery: Message = {
      seq: 6,
      role: AGENT_STATUS_ROLE,
      text: "",
      ts: null,
      result: {
        details: {
          jobs: [
            { id: " ", jobId: "CoreInvokeFilterParse", status: "completed" },
            { id: "IdolLiveDemosaic", jobId: "IdolLiveTranslate", status: "completed" },
          ],
        },
      },
    };

    expect(deriveAgentTaskSteps([DISPATCH, delivery], true, "omp").map((step) => step.state)).toEqual([
      "complete",
      "complete",
      "active",
    ]);
  });

  it("does not treat hidden jobs deliveries as complete rosters", () => {
    const delivery: Message = {
      seq: 6,
      role: AGENT_STATUS_ROLE,
      text: "",
      ts: null,
      result: { details: { op: "jobs", jobs: [] } },
    };

    expect(deriveAgentTaskSteps([DISPATCH, delivery], false, "omp").map((step) => step.state)).toEqual([
      "active",
      "active",
      "active",
    ]);
  });

  it("applies tool and hidden status snapshots in transcript order", () => {
    const completed = tool(6, "hub", { op: "wait" }, {
      details: { jobs: [{ id: "CoreInvokeFilterParse", status: "completed" }] },
    });
    const running: Message = {
      seq: 7,
      role: AGENT_STATUS_ROLE,
      text: "",
      ts: null,
      result: { details: { progress: [{ jobId: "CoreInvokeFilterParse", status: "running" }] } },
    };

    expect(deriveAgentTaskSteps([DISPATCH, completed, running], false, "omp")[0].state).toBe("active");
    expect(deriveAgentTaskSteps([DISPATCH, running, completed], false, "omp")[0].state).toBe("complete");
  });

  it("accepts jobId entries in a real complete jobs roster", () => {
    const roster = tool(6, "hub", { op: "jobs" }, {
      details: { op: "jobs", jobs: [{ jobId: "CoreInvokeFilterParse", status: "running" }] },
    });

    expect(deriveAgentTaskSteps([DISPATCH, roster], false, "omp").map((step) => step.state)).toEqual([
      "active",
      "complete",
      "complete",
    ]);
  });

  it("retains the complete delegated task as its clickable detail", () => {
    const dispatch = tool(2, "task · Dispatching worker", {
      tasks: [{
        agent: "task",
        name: "Worker",
        task: "# Target\nOwn relay.rs only.\n# Acceptance\nOutages recover without toggling.",
      }],
    });
    expect(deriveAgentTaskSteps([dispatch], true, "omp")[0].detail).toBe(
      "# Target\nOwn relay.rs only.\n# Acceptance\nOutages recover without toggling.",
    );
  });

  it("tags every row: the agent kind when the harness names one, else the tool", () => {
    // The harness writes `agent` only for some dispatches (scout batches carry
    // it, task batches do not); a row without a tag loses the only hint of
    // where it came from.
    const kindless = tool(2, "task · Dispatching workers", {
      tasks: [{ name: "RelayWorker", task: "# Target\nOwn relay.rs." }],
    });
    const kinded = tool(3, "task · Dispatching scouts", {
      tasks: [{ agent: "scout", name: "RepoMap", task: "# Target\nMap the repo." }],
    });
    expect(deriveAgentTaskSteps([kindless, kinded], true, "omp").map((s) => s.subagentType)).toEqual([
      "task",
      "scout",
    ]);
  });

  it("normalizes stringified task arrays before later hub references", () => {
    const encodedDispatch = tool(2, "task · Marking dual-arch regression done", {
      tasks: JSON.stringify([
        { name: "IdolLiveBackstage", task: "# Target\nVerify IdolLive." },
        { name: "AfterstoryCgScene", task: "# Target\nVerify Afterstory." },
      ]),
    });
    const wait = tool(3, "hub · Waiting for live demosaic subagents", {
      ids: ["IdolLiveBackstage", "AfterstoryCgScene"],
      op: "wait",
    });

    expect(
      deriveAgentTaskSteps([encodedDispatch, wait], true, "omp").map(
        ({ label, subagentType }) => ({ label, subagentType }),
      ),
    ).toEqual([
      { label: "IdolLiveBackstage", subagentType: "task" },
      { label: "AfterstoryCgScene", subagentType: "task" },
    ]);
  });

  it("ignores malformed task arrays instead of rendering the dispatch as an agent", () => {
    const malformed = tool(2, "task · Dispatching demosaic evidence tasks", {
      tasks: '[{"name":"IdolLiveSceneDemosaic","task":"unterminated}]',
    });
    const retry = tool(3, "task · Dispatching demosaic evidence tasks", {
      tasks: [
        { name: "IdolLiveSceneDemosaic", task: "# Target\nVerify IdolLive." },
        { name: "AfterstoryMosaicScene", task: "# Target\nVerify Afterstory." },
      ],
    });

    expect(
      deriveAgentTaskSteps([malformed, retry], true, "omp").map(
        ({ label, subagentType }) => ({ label, subagentType }),
      ),
    ).toEqual([
      { label: "IdolLiveSceneDemosaic", subagentType: "task" },
      { label: "AfterstoryMosaicScene", subagentType: "task" },
    ]);
  });

  it("keeps pending and queued dispatch progress active", () => {
    const dispatch = tool(2, "task · Dispatching workers", {
      tasks: [
        { name: "PendingWorker", task: "# Target\nWait for a worker slot." },
        { name: "QueuedWorker", task: "# Target\nWait behind PendingWorker." },
      ],
    }, {
      details: {
        progress: [
          { id: "PendingWorker", status: "pending" },
          { id: "QueuedWorker", status: "queued" },
        ],
      },
    });

    expect(deriveAgentTaskSteps([dispatch], false, "omp").map((step) => step.state)).toEqual([
      "active",
      "active",
    ]);
  });

  it.each(["completed", "failed", "cancelled", "aborted"])(
    "settles a renamed dispatch from a hidden %s delivery without a hub wait",
    (status) => {
      const expectedState = status === "failed" ? "failed" : status === "completed" ? "complete" : "stopped";
      const dispatch = tool(2, "task · Dispatching worker", {
        tasks: [{
          name: "Worker",
          description: "Review the relay",
          agent: "reviewer",
          task: "# Target\nReview relay.rs.",
        }],
      }, {
        details: { progress: [{ id: "Worker-2", index: 0, status: "running" }] },
      });
      const delivery: Message = {
        seq: 3,
        role: AGENT_STATUS_ROLE,
        text: "",
        ts: null,
        result: { details: { jobs: [{ id: "Worker-2", status }] } },
      };

      expect(deriveAgentTaskSteps([dispatch], false, "omp")).toEqual([{
        key: "2:dispatch:0",
        label: "Review the relay",
        sourceSeq: 2,
        state: "active",
        subagentType: "reviewer",
        detail: "# Target\nReview relay.rs.",
      }]);
      expect(deriveAgentTaskSteps([dispatch, delivery], false, "omp")).toEqual([{
        key: "2:dispatch:0",
        label: "Review the relay",
        sourceSeq: 2,
        state: expectedState,
        subagentType: "reviewer",
        detail: "# Target\nReview relay.rs.",
      }]);
    },
  );

  it("accepts an unindexed singleton dispatch progress id", () => {
    const dispatch = tool(2, "task", { tasks: [{ name: "Worker" }] }, {
      details: { progress: [{ id: "Worker-2", status: "running" }] },
    });
    const delivery: Message = {
      seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { details: { jobs: [{ id: "Worker-2", status: "completed" }] } },
    };

    expect(deriveAgentTaskSteps([dispatch, delivery], false, "omp").map(({ label, state }) => ({ label, state }))).toEqual([
      { label: "Worker-2", state: "complete" },
    ]);
  });

  it("keeps the original and renamed agent distinct across dispatches and turns", () => {
    const original = tool(2, "task", {
      tasks: [{ name: "Worker", agent: "scout", task: "Map the repository." }],
    }, { details: { progress: [{ id: "Worker", index: 0, status: "running" }] } });
    const nextTurn: Message = { seq: 3, role: "user", text: "Review it too.", ts: null };
    const renamed = tool(4, "task", {
      tasks: [{ name: "Worker", agent: "reviewer", task: "Review the relay." }],
    }, { details: { progress: [{ id: "Worker-2", index: 0, status: "running" }] } });
    const delivery: Message = {
      seq: 5, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { details: { jobs: [{ id: "Worker-2", status: "completed" }] } },
    };

    expect(deriveAgentTaskSteps([original, nextTurn, renamed], false, "omp").map(({ label, state }) => ({ label, state }))).toEqual([
      { label: "Worker", state: "active" },
      { label: "Worker-2", state: "active" },
    ]);
    expect(deriveAgentTaskSteps([original, nextTurn, renamed, delivery], false, "omp").map(
      ({ label, state, subagentType, detail }) => ({ label, state, subagentType, detail }),
    )).toEqual([
      { label: "Worker", state: "active", subagentType: "scout", detail: "Map the repository." },
      { label: "Worker-2", state: "complete", subagentType: "reviewer", detail: "Review the relay." },
    ]);
  });

  it("maps reordered progress by task index without mixing duplicate or hierarchical names", () => {
    const dispatch = tool(2, "task", {
      tasks: JSON.stringify([
        { name: "Root.Worker", agent: "scout", task: "Map sources." },
        { name: "Root.Worker", agent: "reviewer", task: "Review sources." },
        { name: "Root.Worker-2", agent: "task", task: "Fix sources." },
      ]),
    }, {
      details: { progress: [
        { id: "Root.Worker-2-2", index: 2, status: "running" },
        { id: "Root.Worker-2", index: 1, status: "running" },
        { id: "Root.Worker", index: 0, status: "running" },
      ] },
    });
    const delivery: Message = {
      seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { details: { jobs: [
        { id: "Root.Worker-2", status: "failed" },
        { id: "Root.Worker-2-2", status: "cancelled" },
      ] } },
    };

    expect(deriveAgentTaskSteps([dispatch, delivery], false, "omp").map(
      ({ label, state, subagentType, detail }) => ({ label, state, subagentType, detail }),
    )).toEqual([
      { label: "Root.Worker", state: "active", subagentType: "scout", detail: "Map sources." },
      { label: "Root.Worker-2", state: "failed", subagentType: "reviewer", detail: "Review sources." },
      { label: "Root.Worker-2-2", state: "stopped", subagentType: "task", detail: "Fix sources." },
    ]);
  });

  it("preserves original task indexes in a partial progress snapshot", () => {
    const dispatch = tool(2, "task", { tasks: [
      { name: "First", agent: "scout", task: "Map sources." },
      null,
      { name: "Second", agent: "reviewer", task: "Review sources." },
    ] }, {
      details: { progress: [{ id: "Second-2", index: 2, status: "running" }] },
    });
    const delivery: Message = {
      seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { details: { jobs: [{ id: "Second-2", status: "completed" }] } },
    };

    expect(deriveAgentTaskSteps([dispatch, delivery], false, "omp").map(
      ({ label, state, subagentType, detail }) => ({ label, state, subagentType, detail }),
    )).toEqual([
      { label: "First", state: "active", subagentType: "scout", detail: "Map sources." },
      { label: "Second-2", state: "complete", subagentType: "reviewer", detail: "Review sources." },
    ]);
  });

  it.each([
    [{ id: "First-2", status: "running" }, { id: "Second-2", status: "running" }],
    [{ id: "First-2", index: 0, status: "running" }, { id: "Second-2", index: 0, status: "running" }],
    [{ id: "Shared", index: 0, status: "running" }, { id: "Shared", index: 1, status: "running" }],
    [{ id: "First-2", index: -1, status: "running" }, { id: "Second-2", index: 2, status: "running" }],
    [{ jobId: "First-2", index: 0, status: "running" }, { jobId: "Second-2", index: 1, status: "running" }],
  ])("does not guess a dispatch identity from ambiguous progress %#", (...progress) => {
    const dispatch = tool(2, "task", { tasks: [{ name: "First" }, { name: "Second" }] }, { details: { progress } });
    const delivery: Message = {
      seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { details: { jobs: [
        { id: "First-2", status: "completed" },
        { id: "Second-2", status: "completed" },
        { id: "Shared", status: "completed" },
      ] } },
    };

    expect(deriveAgentTaskSteps([dispatch, delivery], false, "omp").map(({ label, state }) => ({ label, state }))).toEqual([
      { label: "First", state: "active" },
      { label: "Second", state: "active" },
    ]);
  });

  it("hydrates a cached dispatch identity from a hidden result with the same toolCallId", () => {
    const dispatch: Message = {
      ...tool(2, "task", { tasks: [{ name: "Worker", agent: "reviewer", task: "Review relay.rs." }] }),
      toolCallId: "spawn-worker",
    };
    const progress: Message = {
      ...dispatch, seq: 20, role: AGENT_STATUS_ROLE, text: "",
      result: { details: { progress: [{ id: "Worker-2", index: 0, status: "running" }] } },
    };
    const delivery: Message = {
      seq: 21, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { details: { jobs: [{ id: "Worker-2", status: "completed" }] } },
    };

    expect(deriveAgentTaskSteps([dispatch, progress], false, "omp").map(({ label, state }) => ({ label, state }))).toEqual([
      { label: "Worker-2", state: "active" },
    ]);
    expect(deriveAgentTaskSteps([dispatch, progress, delivery], false, "omp")).toEqual([{
      key: "2:dispatch:0",
      label: "Worker-2",
      sourceSeq: 2,
      state: "complete",
      subagentType: "reviewer",
      detail: "Review relay.rs.",
    }]);
  });

  it.each([undefined, "other-spawn"])(
    "does not map an unrelated hidden dispatch by matching task names (%s)",
    (toolCallId) => {
      const dispatch: Message = {
        ...tool(2, "task", { tasks: [{ name: "Worker" }] }),
        toolCallId: "spawn-worker",
      };
      const delivery: Message = {
        ...dispatch, seq: 20, role: AGENT_STATUS_ROLE, text: "", toolCallId,
        result: { details: { progress: [{ id: "Worker-2", index: 0, status: "completed" }] } },
      };

      expect(deriveAgentTaskSteps([dispatch, delivery], false, "omp").map(({ label, state }) => ({ label, state }))).toEqual([
        { label: "Worker", state: "active" },
      ]);
      expect(deriveAgentTaskSteps([delivery], false, "omp")).toEqual([]);
    },
  );

  it("binds a hidden dispatch result to its own call when another dispatch requested the same name", () => {
    const original: Message = {
      ...tool(2, "task", { tasks: [{ name: "Worker", agent: "scout", task: "Map sources." }] }),
      toolCallId: "map-worker",
    };
    const renamed: Message = {
      ...tool(3, "task", { tasks: [{ name: "Worker", agent: "reviewer", task: "Review sources." }] }),
      toolCallId: "review-worker",
    };
    const delivery: Message = {
      ...renamed, seq: 20, role: AGENT_STATUS_ROLE, text: "",
      result: { details: { progress: [{ id: "Worker-2", index: 0, status: "completed" }] } },
    };

    expect(deriveAgentTaskSteps([original, renamed, delivery], false, "omp").map(
      ({ label, state, subagentType, detail }) => ({ label, state, subagentType, detail }),
    )).toEqual([
      { label: "Worker", state: "active", subagentType: "scout", detail: "Map sources." },
      { label: "Worker-2", state: "complete", subagentType: "reviewer", detail: "Review sources." },
    ]);
  });

  it("does not merge separately waited ids after a dispatch confirms its allocated name", () => {
    const dispatch = tool(2, "task", { tasks: [{ name: "Worker", agent: "reviewer", task: "Review sources." }] }, {
      details: { progress: [{ id: "Worker-2", index: 0, status: "running" }] },
    });
    const wait = tool(3, "hub", { ids: JSON.stringify(["Worker", "Worker-2"]), op: "wait" });
    const delivery: Message = {
      seq: 4, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { details: { jobs: [{ id: "Worker-2", status: "completed" }] } },
    };

    expect(deriveAgentTaskSteps([dispatch, wait, delivery], false, "omp").map(({ label, state }) => ({ label, state }))).toEqual([
      { label: "Worker-2", state: "complete" },
      { label: "Worker", state: "active" },
    ]);
  });

  it("settles running agents omitted by a later complete jobs roster", () => {
    const running = tool(3, "hub · Waiting for workers", { op: "wait" }, {
      details: {
        op: "wait",
        jobs: [{ id: "CoreInvokeFilterParse", status: "running" }],
      },
    });
    const emptyRoster = tool(4, "hub · Checking background jobs", { op: "jobs" }, {
      details: { op: "jobs", jobs: [] },
    });

    const steps = deriveAgentTaskSteps([DISPATCH, running, emptyRoster], false, "omp");
    expect(steps.every((step) => step.state === "complete")).toBe(true);
  });

  it("does not settle agents from malformed or unknown roster entries", () => {
    const running = tool(3, "hub", { op: "wait" }, {
      details: { jobs: [{ id: "CoreInvokeFilterParse", status: "running" }] },
    });
    const malformed = tool(4, "hub", { op: "jobs" }, {
      details: { op: "jobs", jobs: null },
    });
    const unknown = tool(5, "hub", { op: "jobs" }, {
      details: { op: "jobs", jobs: [{ id: "CoreInvokeFilterParse", status: "unknown" }] },
    });
    expect(deriveAgentTaskSteps([DISPATCH, running, malformed], false, "omp")[0].state).toBe("active");
    expect(deriveAgentTaskSteps([DISPATCH, running, unknown], false, "omp")[0].state).toBe("active");
  });

  it("does not settle agents from a filtered (partial) jobs roster", () => {
    const running = tool(3, "hub", { op: "wait" }, {
      details: { jobs: [{ id: "CoreInvokeFilterParse", status: "running" }] },
    });
    const filtered = tool(4, "hub", { op: "jobs", status: "running" }, {
      details: { op: "jobs", jobs: [] },
    });
    expect(deriveAgentTaskSteps([DISPATCH, running, filtered], false, "omp")[0].state).toBe("active");
  });

  it("does not mark dispatched subagents complete just because the parent stops streaming", () => {
    // 回归用例：父 assistant 派完 subagent 后停一拍等工具结果（streaming
    // 变 false），不该让刚派出去的 agent 瞬间变 complete。RunStatusStrip
    // 之前会因此把所有子代理渲染成"已完成"，但 hub roster 此时还没回来。
    const dispatch = tool(2, "task · Dispatching workers", {
      tasks: [
        { agent: "task", name: "WorkerA", task: "# Target\nOwn relay.rs." },
        { agent: "task", name: "WorkerB", task: "# Target\nOwn web relay." },
      ],
    });
    const stoppedStreaming = deriveAgentTaskSteps([dispatch], false, "omp");
    expect(stoppedStreaming.every((s) => s.state === "active")).toBe(true);

    // 后续 hub jobs snapshot 显式推进到 running → 仍 active
    const runningSnapshot = tool(3, "hub · Waiting for workers", { op: "wait" }, {
      details: {
        op: "wait",
        jobs: [
          { id: "WorkerA", type: "task", status: "running" },
          { id: "WorkerB", type: "task", status: "running" },
        ],
      },
    });
    const withSnapshot = deriveAgentTaskSteps([dispatch, runningSnapshot], false, "omp");
    expect(withSnapshot.every((s) => s.state === "active")).toBe(true);

    // hub jobs snapshot 显式报 complete → 才标 complete
    const doneSnapshot = tool(3, "hub · Waiting for workers", { op: "wait" }, {
      details: {
        op: "wait",
        jobs: [
          { id: "WorkerA", type: "task", status: "complete" },
          { id: "WorkerB", type: "task", status: "complete" },
        ],
      },
    });
    const allDone = deriveAgentTaskSteps([dispatch, doneSnapshot], false, "omp");
    expect(allDone.every((s) => s.state === "complete")).toBe(true);
  });

  it("reads Codex sub-agent rows live and settles them when the turn ends", () => {
    // codex_app opens one spawn_agent row per agent and re-patches its state.
    const agent = (seq: number, id: string, name: string, status: string): Message => ({
      ...tool(seq, "spawn_agent", { tasks: [{ id, description: name, agent: "gpt-6-luna" }] }, {
        details: { progress: [{ index: 0, id, status }] },
      }),
      toolCallId: `subagent-${id}`,
    });
    const user = (seq: number) => ({ seq, role: "user", text: "go", ts: null }) as Message;
    const rows = [user(1), agent(2, "t-1", "alpha", "completed"), agent(3, "t-2", "beta", "running")];

    expect(deriveAgentTaskSteps(rows, true, "codex").map((s) => [s.label, s.subagentType, s.state])).toEqual([
      ["alpha", "gpt-6-luna", "complete"],
      ["beta", "gpt-6-luna", "active"],
    ]);
    // The host tears the app-server down with the turn, sub-agents included.
    expect(deriveAgentTaskSteps(rows, false, "codex").map((s) => s.state)).toEqual(["complete", "complete"]);
    expect(deriveAgentTaskSteps([...rows, user(4)], true, "codex").map((s) => s.state)).toEqual([
      "complete",
      "complete",
    ]);
    // An engine whose agents outlive the turn keeps the reported state.
    expect(deriveAgentTaskSteps(rows, false, "omp").map((s) => s.state)).toEqual(["complete", "active"]);
  });

  it("reads named agents but ignores background-job ids", () => {
    expect(subagentRefsFromArgs({ ids: ["bg_1", "bg_2"] })).toEqual([]);
    expect(subagentRefsFromArgs({ ids: ["CoreInvokeFilterParse"] })).toEqual([
      { id: "CoreInvokeFilterParse" },
    ]);
    expect(subagentRefsFromArgs({ tasks: [{ id: "alpha" }] })[0]).toMatchObject({ id: "alpha", label: "alpha" });
    expect(subagentRefsFromArgs({ op: "jobs" })).toEqual([]);
  });

  it("resolves a re-spawn's suffixed id back to the dispatch that named it", () => {
    // The reported bug: two review agents, one shown as `reviewer` with its
    // assignment and the other as a bare `hub` with no detail, because the
    // runtime reported it back under a disambiguated id the dispatch's
    // `tasks[]` never spelled out.
    const dispatch = tool(2, "task · Dispatching reviewers", {
      tasks: [
        { agent: "reviewer", name: "HostLifecycleReview", task: "# Target\nReview host lifecycle." },
        { agent: "reviewer", name: "PluginReview", task: "# Target\nReview the plugin surface." },
      ],
    });
    const wait = tool(3, "hub · Waiting for the reviewers", {
      ids: ["HostLifecycleReview", "PluginReview-2"],
      op: "wait",
    });

    expect(
      deriveAgentTaskSteps([dispatch, wait], true, "omp").map(
        ({ label, subagentType, detail }) => ({ label, subagentType, detail }),
      ),
    ).toEqual([
      {
        label: "HostLifecycleReview",
        subagentType: "reviewer",
        detail: "# Target\nReview host lifecycle.",
      },
      // The row keeps the id the runtime reported, and inherits nothing but
      // the kind and the assignment.
      {
        label: "PluginReview-2",
        subagentType: "reviewer",
        detail: "# Target\nReview the plugin surface.",
      },
    ]);
  });

  it("keeps a base name and its suffixed sibling apart when both are live", () => {
    // A suffix only means "same agent, re-spawned" when the base name is gone.
    // Here the wait names both, so two agents really are out there: they stay
    // two rows, and the re-spawn still inherits the kind and assignment of the
    // dispatch its name derives from.
    const dispatch = tool(2, "task · Dispatching a reviewer", {
      tasks: [{ agent: "reviewer", name: "PluginReview", task: "# Target\nReview the plugin surface." }],
    });
    const wait = tool(3, "hub · Waiting for the reviewers", {
      ids: ["PluginReview", "PluginReview-2"],
      op: "wait",
    });

    expect(
      deriveAgentTaskSteps([dispatch, wait], true, "omp").map(
        ({ label, subagentType, detail }) => ({ label, subagentType, detail }),
      ),
    ).toEqual([
      {
        label: "PluginReview",
        subagentType: "reviewer",
        detail: "# Target\nReview the plugin surface.",
      },
      {
        label: "PluginReview-2",
        subagentType: "reviewer",
        detail: "# Target\nReview the plugin surface.",
      },
    ]);
  });

  it("does not let unrelated names inherit each other's assignment", () => {
    // Only a trailing `-<digits>` is a disambiguation suffix. Anything looser
    // would hand one agent's kind and task text to a different agent.
    const dispatch = tool(2, "task · Dispatching a reviewer", {
      tasks: [{ agent: "reviewer", name: "PluginReview", task: "# Target\nReview the plugin surface." }],
    });
    const wait = tool(3, "hub · Waiting for the worker", { ids: ["PluginReviewWorker"], op: "wait" });

    const steps = deriveAgentTaskSteps([dispatch, wait], true, "omp");
    expect(steps.map((s) => s.label)).toEqual(["PluginReview", "PluginReviewWorker"]);
    expect(steps[1].subagentType).toBeUndefined();
    expect(steps[1].detail).toBeUndefined();
  });

  it("leaves a row untagged rather than tagging it with the coordination tool", () => {
    // `hub` is how the host waits on agents, never a kind of agent, so an id
    // no dispatch ever named gets no tag at all.
    const wait = tool(2, "hub · Waiting for a stray worker", { ids: ["StrayWorker"], op: "wait" });
    const steps = deriveAgentTaskSteps([wait], true, "omp");
    expect(steps.map(({ label, subagentType }) => ({ label, subagentType }))).toEqual([
      { label: "StrayWorker", subagentType: undefined },
    ]);
  });

  it("folds authoritative todo snapshot from message.result details.phases", () => {
    const messages: Message[] = [
      tool(1, "todo", { op: "init" }, undefined),
      tool(2, "todo", { op: "done", phase: "verify" }, {
        details: {
          phases: [
            {
              name: "impl",
              tasks: [
                { content: "实现功能", status: "completed" },
              ],
            },
          ],
        },
      }),
    ];
    const items = deriveTodoList(messages);
    expect(items).toEqual([{ content: "实现功能", status: "complete", phase: "impl", reason: undefined, detail: undefined }]);
  });
});


describe("subagent final report", () => {
  it("独立一次工具调用（无 refs）用自己的 result 作为最终汇报", () => {
    const solo = tool(2, "task · One-off review", undefined, "Reviewed relay.rs, no issues found.");
    const steps = deriveAgentTaskSteps([solo], false, "omp");
    expect(steps[0].result).toBe("Reviewed relay.rs, no issues found.");
  });

  it("独立调用的 result 是对象时，从常见字段名里取可读文本", () => {
    const solo = tool(2, "task · One-off review", undefined, { output: "All good." });
    expect(deriveAgentTaskSteps([solo], false, "omp")[0].result).toBe("All good.");
  });

  it("只派了一个 agent 的批次，没有按 job 拆分的结果时，退回用派发工具自己的 result", () => {
    const dispatch = tool(2, "task", { tasks: [{ name: "Worker" }] }, "Worker finished: relay.rs is clean.");
    const steps = deriveAgentTaskSteps([dispatch], false, "omp");
    expect(steps[0].result).toBe("Worker finished: relay.rs is clean.");
  });

  it("按 job id 拆分出来的结果精确对应到各自的 agent（不是整批共享）", () => {
    const dispatch = tool(2, "task", {
      tasks: [{ name: "WorkerA" }, { name: "WorkerB" }],
    });
    const delivery: Message = {
      seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: {
        details: {
          jobs: [
            { id: "WorkerA", status: "completed", result: "A 的结论：没问题" },
            { id: "WorkerB", status: "completed", result: "B 的结论：有一处要改" },
          ],
        },
      },
    };
    const steps = deriveAgentTaskSteps([dispatch, delivery], false, "omp");
    expect(steps.map((s) => ({ label: s.label, result: s.result }))).toEqual([
      { label: "WorkerA", result: "A 的结论：没问题" },
      { label: "WorkerB", result: "B 的结论：有一处要改" },
    ]);
  });

  it("多个 agent 共享同一条批次结果时，不把它错挂到某一个 agent 名下", () => {
    // 批量派发且没有 per-job 结果拆分（例如整批只返回了一条汇总文本）时，
    // 不能把这条共享结果当成是某一个 agent 自己的汇报——拆不开就不挂。
    const dispatch = tool(
      2,
      "task",
      { tasks: [{ name: "WorkerA" }, { name: "WorkerB" }] },
      "Both workers done.",
    );
    const steps = deriveAgentTaskSteps([dispatch], false, "omp");
    expect(steps.map((s) => s.result)).toEqual([undefined, undefined]);
  });
});

describe("main-conversation task types", () => {
  const powershell = String.raw`"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -Command "rg -n subagents src"`;

  it.each([
    [powershell.slice(0, 80), powershell, "searchCode"],
    ["shell_command", { command: 'pwsh -Command "Get-Content src/main.ts"' }, "readFiles"],
    ["exec_command", { cmd: ["cmd.exe", "/d", "/c", "pnpm run build"] }, "buildCheck"],
    ["Bash", { command: "/bin/bash -lc 'cargo test --lib'" }, "runTests"],
    ["sh", { command: "sh -c 'sed -i s/a/b/ file.ts'" }, "editCode"],
    ["run_shell_command", { command: "pwsh -EncodedCommand ABC123" }, "runCommand"],
    ["mcp__minecraft__minecraft_status", { server: "minecraft", arguments: { world: "creative" } }, "queryStatus"],
    ["mcp__filesystem__read_file", { path: "C:/project/config.json" }, "readFiles"],
    ["browser/screenshot", { description: "raw code should stay in the inspector" }, "callTool"],
  ])("classifies %s", (name, args, label) => {
    const [step] = deriveMainFlowSteps([tool(2, name, args, "output")], false);
    expect(step).toMatchObject({ label, result: "output" });
    expect(step.detail).toContain(name);
    if (typeof args === "string") expect(step.detail).toContain(args);
  });

  it.each([
    ["rg -n subagents src", { exitCode: 1, status: "failed" }, "complete"],
    ["ripgrep pattern .", { exit_code: 1 }, "complete"],
    [powershell, { exitCode: 1, status: "failed" }, "complete"],
    ['bash -lc "rg \'foo|bar\' src"', { exitCode: 1 }, "complete"],
    ["rg -n missing src", { exitCode: 2, status: "failed" }, "failed"],
    [powershell, { exitCode: 1, aggregatedOutput: "The term 'rg' is not recognized as the name of a cmdlet" }, "failed"],
    ["rg pattern src", { exitCode: 1, signal: "SIGTERM" }, "failed"],
    ["rg pattern src", { exitCode: 1, error: { code: "ENOENT" } }, "failed"],
    ["rg pattern src", { exitCode: 127 }, "failed"],
    ["bash -lc 'rg pattern src; false'", { exitCode: 1 }, "failed"],
    ["pnpm test", { exitCode: 1, status: "failed" }, "failed"],
  ])("classifies the result of %s as expected", (command, result, state) => {
    const [step] = deriveMainFlowSteps([tool(2, "shell", { command }, result)], false);
    expect(step.state).toBe(state);
  });

  it("recognizes a direct search on legacy rows without command args", () => {
    const [step] = deriveMainFlowSteps([tool(2, "rg -n subagents src", undefined, { exitCode: 1 })], false);
    expect(step).toMatchObject({ kind: "read", label: "searchCode", state: "complete" });
  });

  it("keeps both details and outputs when adjacent reads share a node", () => {
    const [phase] = groupMainPhases(deriveMainFlowSteps([
      tool(1, "read_file", { path: "a.ts" }, "contents of a"),
      tool(2, "Grep", { pattern: "query" }, "contents of b"),
    ], false));
    expect(phase.label).toBe("researchCode");
    expect(phase.steps.map(({ tool, target, result }) => ({ tool, target, result }))).toEqual([
      { tool: "read_file", target: "a.ts", result: "contents of a" },
      { tool: "Grep", target: "query", result: "contents of b" },
    ]);
  });
});

describe("Codex interrupted command receipts", () => {
  it("settles partial foreground command output as stopped while retaining output", () => {
    const rows = [tool(1, "exec_command", { command: "pnpm test" }, {
      aggregatedOutput: "Tests were running", status: "running", partialResult: true,
    })];
    const graph = deriveSessionRunGraph(rows, [], false, "codex");
    expect(graph.mainSteps[0]).toMatchObject({ state: "stopped", result: "Tests were running", stdout: "Tests were running" });
    expect(graph.activeCount).toBe(0);
    const exited = deriveSessionRunGraph([tool(1, "exec_command", { command: "pnpm test" }, {
      aggregatedOutput: "all passed", exitCode: 0, partialResult: true,
    })], [], false, "codex");
    expect(exited.mainSteps[0]).toMatchObject({ state: "complete", result: "all passed" });
  });

  it("settles a partial persistent command as stopped and preserves Claude resident reports", () => {
    const rows = [tool(1, "exec_command", { command: "pnpm dev" }, {
      aggregatedOutput: "ready", status: "running", partialResult: true,
    })];
    const codex = deriveSessionRunGraph(rows, [], false, "codex");
    expect(codex.backgroundTasks[0]).toMatchObject({ state: "stopped", output: "ready", isPersistent: true });
    expect(codex.persistentTasks).toEqual([]);

    const claudeRows = [
      { ...tool(1, "Bash", { command: "pnpm dev", run_in_background: true }, {
        aggregatedOutput: "ready", status: "running", partialResult: true,
      }), toolCallId: "call-1" },
      claudeTask(2, { id: "task-1", tool_use_id: "call-1", task_type: "Bash", is_backgrounded: true, status: "running" }),
    ];
    const claude = deriveSessionRunGraph(claudeRows, [], false, "claude");
    expect(claude.backgroundTasks[0].state).toBe("active");
    expect(claude.persistentTasks).toHaveLength(1);
  });
});

it("preserves every operation in six stars and keeps an in-flight group active", () => {
  const stamp = (seq: number, row: Message) => ({ ...row, ts: new Date(seq * 1000).toISOString() });
  const rows = [
    stamp(1, tool(1, "Read", { path: "a.ts" }, "ok")),
    stamp(2, tool(2, "Search", { query: "handle" }, "found")),
    ...Array.from({ length: 7 }, (_, i) => stamp(i + 3, tool(i + 3, "Bash", { command: "cargo test" }, "ok"))),
    stamp(10, tool(10, "Edit", { path: "a.ts" }, { isError: true })),
    stamp(11, tool(11, "ApplyPatch", { path: "b.ts" })),
  ];
  const phases = groupMainPhases(deriveMainFlowSteps(rows, true));
  expect(phases).toHaveLength(6);
  expect(phases.flatMap((phase) => phase.steps.map((step) => step.seq))).toEqual(rows.map((row) => row.seq));
  expect(phases[0].steps.slice(0, 2).map((step) => step.kind)).toEqual(["read", "read"]);
  expect(phases.at(-1)).toMatchObject({ kind: "edit", state: "active", startedAtMs: 10_000 });
  expect(phases.at(-1)?.steps.map((step) => step.state)).toEqual(["failed", "active"]);
});

it("keeps a failed read in the aggregate after the next search finds no matches", () => {
  const [phase] = groupMainPhases(deriveMainFlowSteps([
    tool(1, "shell", { command: "rg broken src" }, { exitCode: 2 }),
    tool(2, "shell", { command: "rg missing src" }, { exitCode: 1, status: "failed" }),
  ], false));
  expect(phase).toMatchObject({ label: "researchCode", state: "failed" });
  expect(phase.steps.map((step) => step.state)).toEqual(["failed", "complete"]);
});

it.each(["paused", "stopped"] as const)("does not show a %s phase as successful completion", (status) => {
  const [phase] = groupMainPhases(deriveMainFlowSteps([
    tool(1, "Bash", { command: "long-running command" }, { status }),
  ], false));
  expect(phase.state).toBe(status);
});

it.each([
  ["failed", { exitCode: 2 }, false],
  ["active", { status: "running" }, true],
  ["complete", { exitCode: 0 }, false],
] as const)("aggregates collapsed earlier phases as %s", (state, initialResult, streaming) => {
  const rows = [
    tool(1, "Bash", { command: "pnpm test" }, initialResult),
    ...Array.from({ length: 6 }, (_, i) => tool(i + 2, "Bash", { command: "cargo check" }, { exitCode: 0 })),
  ];
  const [earlier, ...later] = groupMainPhases(deriveMainFlowSteps(rows, streaming));
  expect(later).toHaveLength(5);
  expect(earlier).toMatchObject({ label: "moreActions", state });
  expect(earlier.steps.map((step) => step.seq)).toEqual([1, 2]);
});

it("does not replay a previous tool turn after consecutive new user messages", () => {
  const messages: Message[] = [
    { seq: 1, role: "user", text: "inspect", ts: null },
    tool(2, "Read", { path: "/repo/a.ts" }, "done"),
    { seq: 3, role: "user", text: "first follow-up", ts: null },
    { seq: 4, role: "user", text: "second follow-up", ts: null },
  ];
  expect(deriveMainFlowSteps(messages, true)).toEqual([]);
});
