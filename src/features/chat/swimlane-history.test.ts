// @vitest-environment jsdom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type Message, type SessionMeta, type SessionPage } from "@/lib/ipc";
import { useTaskHistoryOutput } from "@/features/subagents/components/use-task-history-output";
import { deriveMainFlowSteps, deriveSessionRunGraph, type BackgroundTaskItem } from "./components/agent-task-steps";
import { useChatStore, type ActiveSession } from "./store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function call(seq: number, toolCallId: string, output: string): Message {
  return {
    seq, role: "tool", text: "Bash", ts: null, toolCallId,
    args: { command: "sleep 2", run_in_background: true },
    result: { aggregatedOutput: output }, receiptOrder: seq,
  };
}

function status(seq: number, task: Record<string, unknown>): Message {
  return {
    seq, role: "__agent_status__", text: "", ts: null,
    result: { claudeTask: { id: "reused", ...task } }, receiptOrder: seq,
  };
}

function page(...messages: Message[]): SessionPage {
  return { messages, nextBefore: null, subagentHistory: [] };
}

describe("serialized task history", () => {
  it("counts zero successes for a foreground Bash failure without a tool_result", () => {
    const messages: Message[] = [
      { seq: 1, role: "tool", text: "Bash", ts: null, toolCallId: "foreground", args: { command: "exit 2" } },
      status(2, { event: "started", tool_use_id: "foreground", status: "running", is_backgrounded: false }),
      status(3, { event: "notification", status: "failed", summary: "exit 2" }),
      { seq: 4, role: "assistant", text: "The command failed.", ts: null },
    ];
    const graph = deriveSessionRunGraph(messages, [], false, "claude");
    expect(graph.backgroundTasks).toEqual([]);
    expect(deriveMainFlowSteps(messages, false)).toMatchObject([{ seq: 1, state: "failed" }]);
    expect(graph.mainSteps).toMatchObject([{ seq: 1, state: "failed" }]);
    expect(graph.phases).toMatchObject([{ state: "failed" }]);
    expect(graph.completedCount).toBe(0);
    expect(graph.activeCount).toBe(0);
  });

  it.each([["completed", "complete"], ["failed", "failed"], ["stopped", "stopped"]])(
    "restores the native %s outcome from a folded Claude notification", (outcome, state) => {
      const launch = call(1, "shell", "Command running in background with ID: reused");
      const identity = { tool_use_id: "shell", is_backgrounded: true };
      const start = status(2, { ...identity, event: "started", status: "running", run_id: "run" });
      const end = status(3, { ...identity, event: "notification", status: outcome });
      const live = deriveSessionRunGraph([launch, start, end], [], false, "claude");
      // The serialized history may have the call and terminal envelope only.
      const folded: SessionPage = JSON.parse(JSON.stringify(page(launch, end)));
      const history = deriveSessionRunGraph(folded.messages, folded.subagentHistory, false, "claude");
      for (const graph of [live, history]) {
        expect(graph.backgroundTasks).toMatchObject([{ toolCallId: "shell", nativeTaskId: "reused", state }]);
        expect(graph.completedCount).toBe(state === "complete" ? 1 : 0);
        expect(graph.activeCount).toBe(0);
      }
    },
  );

  it("keeps the same owners and states across the 100/500 cut, including a backfilled failure", () => {
    const output = "中".repeat(400);
    const first = { ...call(1, "a", output), receiptOrder: 3, result: { isError: true, aggregatedOutput: output } };
    const reports = [
      status(2, { event: "started", tool_use_id: "a", run_id: "A", status: "running" }),
      call(3, "b", "started"),
      status(4, { event: "started", tool_use_id: "b", run_id: "B", status: "running" }),
      call(5, "c", "started"),
    ];
    const tail: Message[] = [
      ...Array.from({ length: 100 }, (_, i) => ({ seq: i + 6, role: "assistant", text: "next", ts: null } as Message)),
      status(106, { run_id: "B", status: "completed" }),
      status(107, { event: "started", tool_use_id: "c", run_id: "C", status: "running" }),
      status(108, { status: "failed" }),
    ];
    const tasks = (payload: SessionPage) => {
      const wire: SessionPage = JSON.parse(JSON.stringify(payload));
      return deriveSessionRunGraph(wire.messages, wire.subagentHistory, false, "claude").backgroundTasks;
    };
    const small = tasks({
      messages: tail, nextBefore: 6,
      subagentHistory: [
        { ...first, result: { ...first.result, aggregatedOutput: "中".repeat(341), outputTruncated: true } },
        ...reports,
      ],
    });
    const full = tasks(page(first, ...reports, ...tail));
    const project = (items: BackgroundTaskItem[]) => items.map((item) =>
      [item.seq, item.toolCallId, item.nativeTaskId, item.nativeTaskRunId, item.state]);
    expect(project(small)).toEqual(project(full));
    expect(project(full)).toEqual([
      [1, "a", "reused", "A", "failed"],
      [3, "b", "reused", "B", "complete"],
      [5, "c", "reused", "C", "active"],
    ]);
    expect(small[0]).toMatchObject({ outputTruncated: true, output: "中".repeat(341) });
    expect(full[0].output).toBe(output);
  });
});

describe("task history drawer", () => {
  const target: ActiveSession = { engine: "claude", sessionId: "s", workspacePath: "/work" };
  const task: BackgroundTaskItem = {
    seq: 7, key: "bg:7", toolCallId: "call", taskType: "Bash", operation: "runCommand",
    state: "complete", isPersistent: false, output: "preview", outputTruncated: true,
  };
  let root: Root;
  let value: ReturnType<typeof useTaskHistoryOutput>;
  const sessions = useChatStore.getState().sessions;

  function Drawer({ session, item }: { session: ActiveSession; item?: BackgroundTaskItem }) {
    value = useTaskHistoryOutput(session, item);
    return null;
  }

  async function show(item?: BackgroundTaskItem, session = target) {
    await act(async () => root.render(createElement(Drawer, { item, session })));
  }

  beforeEach(() => {
    root = createRoot(document.createElement("div"));
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    useChatStore.setState({ sessions });
    vi.restoreAllMocks();
  });

  it("loads only truncated rows by exclusive cursor and ignores hidden neighbors", async () => {
    const load = vi.spyOn(ipc, "loadSessionPage").mockResolvedValue(page(status(6, {}), call(7, "call", "complete")));
    await show({ ...task, outputTruncated: false });
    expect(value.output).toBe("preview");
    await show(task, { ...target, sessionId: null });
    await show({ ...task, toolCallId: undefined });
    expect(load).not.toHaveBeenCalled();
    await show(task);
    expect(load).toHaveBeenCalledExactlyOnceWith("claude", "s", 1, 8);
    expect(value).toEqual({ output: "complete" });
  });

  it("loads a separate final TaskOutput by the receipt's sequence and call", async () => {
    const receipt = {
      ...call(9, "read-log", ""), text: "TaskOutput", args: { task_id: "reused" },
      result: { aggregatedOutput: "preview", status: "completed", outputTruncated: true },
    };
    const rows = [call(1, "start", "starting"), status(2, { tool_use_id: "start", status: "running" }), receipt];
    const item = deriveSessionRunGraph([], rows, false, "claude").backgroundTasks[0];
    expect(item).toMatchObject({ seq: 1, toolCallId: "start", output: "preview", outputTruncated: true });
    const load = vi.spyOn(ipc, "loadSessionPage").mockResolvedValue(page({
      ...receipt, result: { aggregatedOutput: "preview\ncomplete", stderr: "diagnostic" },
    }));
    await show(item);
    expect(load).toHaveBeenCalledExactlyOnceWith("claude", "s", 1, 10);
    expect(value).toEqual({ output: "preview\ncomplete", stderr: "diagnostic" });
  });

  it("uses the catalog's remote path and surfaces a failed read without dropping the preview", async () => {
    useChatStore.setState({ sessions: [{ ...target, remote: true, remotePath: "/remote/log" } as SessionMeta] });
    const remote = vi.spyOn(ipc, "loadRemoteSessionPage").mockRejectedValue(new Error("offline"));
    await show(task);
    expect(remote).toHaveBeenCalledExactlyOnceWith("/work", "claude", "s", "/remote/log", 1, 8);
    expect(value.output).toBe("preview");
    expect(value.error).toContain("offline");
  });

  it.each([call(7, "another", "wrong"), call(6, "call", "wrong"), { ...call(7, "call", "wrong"), role: "assistant" } as Message])(
    "rejects an unverified row %#", async (row) => {
      vi.spyOn(ipc, "loadSessionPage").mockResolvedValue(page(row));
      await show(task);
      expect(value.output).toBe("preview");
      expect(value.error).toBeTruthy();
    },
  );

  it("discards late successes and errors after switching sessions or closing", async () => {
    let finish!: (result: SessionPage) => void;
    let fail!: (error: Error) => void;
    vi.spyOn(ipc, "loadSessionPage")
      .mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }))
      .mockResolvedValueOnce(page(call(7, "call", "current")))
      .mockImplementationOnce(() => new Promise((_, reject) => { fail = reject; }));
    await show(task);
    await show(task, { ...target, sessionId: "other" });
    expect(value.output).toBe("current");
    await act(async () => finish(page(call(7, "call", "old"))));
    expect(value.output).toBe("current");
    await show(task);
    expect(value.output).toBe("preview");
    await show();
    await act(async () => fail(new Error("late")));
    expect(value.output).toBeUndefined();
    expect(value.error).toBeUndefined();
  });
});
