import type { Message } from "@/lib/ipc";
import { argText, factsOf, parseTimestampMs, runRowsOf, topLevelResultText } from "./history";
import { agentState, claudeTaskReports, dispatchRefsFromArgs, isSubagentToolLabel, toolHead } from "./subagent-protocol";
import {
  commandArgument,
  commandHead,
  commandOutput,
  commandTaskLabel,
  commandTitle,
  persistentCommand,
  resultIndicatesFailure,
  shortTaskTitle,
  COMMAND_TOOLS,
  SHELLS,
} from "./shell-commands";
import type { BackgroundTaskItem, BackgroundTaskState } from "./types";

export function isBackgroundCommandTool(message: Message): boolean {
  if (message.role !== "tool") return false;
  if (isSubagentToolLabel(message.text) || dispatchRefsFromArgs(message.args).length > 0) return false;
  const args = message.args && typeof message.args === "object" ? (message.args as Record<string, unknown>) : null;
  if (args && (args.run_in_background === true || args.background === true || args.is_background === true || args.isDaemon === true || args.persistent === true)) {
    return true;
  }
  const title = message.text.split("·")[0].trim();
  const head = title.toLowerCase().replace(/-/g, "_");
  const command = commandArgument(message.args) ?? (SHELLS.test(commandHead(title).name) ? title : undefined);
  const executable = commandHead(title).name;
  if (command && (SHELLS.test(executable) || COMMAND_TOOLS.test(head)) && persistentCommand(command)) return true;
  return head === "background_task" || head === "bg_task" || head === "bash_background" || head === "start_background";
}

function backgroundTaskIdFromMessage(message: Message): string | undefined {
  const args = message.args && typeof message.args === "object" ? (message.args as Record<string, unknown>) : null;
  const fromArgs = args ? (argText(args.task_id) ?? argText(args.taskId) ?? argText(args.background_task_id)) : undefined;
  if (fromArgs) return fromArgs;
  if (message.result && typeof message.result === "object") {
    const res = message.result as Record<string, unknown>;
    const fromRes = argText(res.task_id) ?? argText(res.taskId) ?? argText(res.backgroundTaskId);
    if (fromRes) return fromRes;
    const details = res.details && typeof res.details === "object" ? (res.details as Record<string, unknown>) : null;
    if (details) return argText(details.task_id) ?? argText(details.taskId) ?? argText(details.id);
  }
  if (typeof message.result === "string") {
    const match = message.result.match(/(?:task[_\s-]?id|background[_\s-]?id|\bid)[:\s]+([a-z0-9_-]+)/i);
    if (match?.[1]) return match[1];
  }
  return undefined;
}

function resultIndicatesBackgroundRunning(result: unknown): boolean {
  const text = topLevelResultText(result)?.toLowerCase() ?? "";
  if (!text) return false;
  return (
    text.includes("running in background") ||
    text.includes("started in background") ||
    text.includes("background task") ||
    text.includes("command running")
  );
}

/**
 * Derive background tasks (e.g. `run_in_background` shell commands, daemons)
 * across the loaded session, tracking lifecycle updates from TaskOutput / TaskStop.
 */
export function deriveBackgroundTasks(messages: Message[], streaming: boolean, engine?: string): BackgroundTaskItem[] {
  const tasks: BackgroundTaskItem[] = [];
  const nativeByTaskId = new Map<string, BackgroundTaskItem[]>();
  const legacyByTaskId = new Map<string, BackgroundTaskItem>();
  const { turnStart, tools } = runRowsOf(messages);
  const reports = claudeTaskReports(messages);
  const stateAt = new Map<BackgroundTaskItem, number>();

  for (const { row: message, index: i } of tools) {
    const args = message.args && typeof message.args === "object" ? (message.args as Record<string, unknown>) : {};
    const head = message.text.split("·")[0].trim().toLowerCase().replace(/-/g, "_");

    // TaskStop / kill_shell settles a tracked background task.
    if (head === "taskstop" || head === "task_stop" || head === "kill_shell" || head === "stop_background") {
      const targetId = argText(args.task_id) ?? argText(args.taskId) ?? argText(args.shell_id) ?? argText(args.id);
      const targetRunId = argText(args.run_id) ?? argText(args.runId);
      const nativeMatches = targetId ? nativeByTaskId.get(targetId) : undefined;
      const target = !targetId
        ? undefined
        : targetRunId
          ? nativeMatches?.find((item) => item.nativeTaskRunId === targetRunId)
          : nativeMatches
            ? (nativeMatches.length === 1 ? nativeMatches[0] : undefined)
            : legacyByTaskId.get(targetId);
      if (target && message.result != null && !resultIndicatesFailure(message.result)) {
        // TaskStop confirms the stop request, not successful completion of
        // the work. Keep the task out of the success count.
        target.state = "stopped";
        stateAt.set(target, i);
        target.endedAtMs = parseTimestampMs(message.ts) ?? target.endedAtMs;
      }
      continue;
    }

    // TaskOutput can update state/output of a tracked background task.
    if (head === "taskoutput" || head === "task_output" || head === "bash_output") {
      const targetId = argText(args.task_id) ?? argText(args.taskId) ?? argText(args.bash_id) ?? argText(args.id);
      const targetRunId = argText(args.run_id) ?? argText(args.runId);
      const nativeMatches = targetId ? nativeByTaskId.get(targetId) : undefined;
      const target = !targetId
        ? undefined
        : targetRunId
          ? nativeMatches?.find((item) => item.nativeTaskRunId === targetRunId)
          : nativeMatches
            ? (nativeMatches.length === 1 ? nativeMatches[0] : undefined)
            : legacyByTaskId.get(targetId);
      if (target) {
        const { output, stderr } = commandOutput(message.result);
        if (output !== undefined) target.output = output;
        if (stderr !== undefined) target.stderr = stderr;
        const resObj = message.result && typeof message.result === "object" ? (message.result as Record<string, unknown>) : null;
        const explicitState = resObj ? agentState(resObj.status) : undefined;
        if (resultIndicatesFailure(message.result, target.command)) {
          target.state = "failed";
          stateAt.set(target, i);
          target.endedAtMs = parseTimestampMs(message.ts) ?? target.endedAtMs;
        } else if (explicitState || (message.result != null && !resultIndicatesBackgroundRunning(message.result) && args.block !== false)) {
          target.state = explicitState ?? "complete";
          stateAt.set(target, i);
          target.endedAtMs = explicitState === "active" ? undefined : parseTimestampMs(message.ts) ?? target.endedAtMs;
        }
      }
      continue;
    }

    const reportByCall = message.toolCallId ? reports.byToolCall.get(message.toolCallId) : undefined;
    const reportedBackground = reportByCall && reportByCall.backgrounded !== false &&
      (SHELLS.test(head) || COMMAND_TOOLS.test(head));
    if (!(factsOf(message).backgroundCommand ??= isBackgroundCommandTool(message)) && !reportedBackground) continue;

    const command = commandArgument(message.args)
      ?? (SHELLS.test(commandHead(message.text).name) ? message.text : undefined);
    const description = argText(args.description) ?? argText(args.title) ?? argText(args.toolSummary);
    const title = command && commandTitle(command);
    const label = title || (!command && description && shortTaskTitle(description));
    const operation = command ? commandTaskLabel(command) : "runCommand";
    const taskType = argText(args.task_type) ?? toolHead(message.text) ?? "background";
    const isPersistent = Boolean(
      args.isDaemon === true ||
      args.persistent === true ||
      (command && persistentCommand(command)),
    );
    const textTaskId = backgroundTaskIdFromMessage(message);
    // The engine's tool_use_id binding is authoritative. Result text is
    // command output and may contain an unrelated `id: ...` string.
    const taskId = reportByCall?.id ?? textTaskId;
    // Output text may name another live task. It can label a legacy result,
    // but cannot authorize native control or supply another call's state.
    const report = reportByCall;
    const startedAtMs = parseTimestampMs(message.ts);
    const { output, stderr } = commandOutput(message.result);
    const isCurrentTurn = i >= turnStart;

    let state: BackgroundTaskState = "active";
    const resultRecord = message.result != null && typeof message.result === "object"
      ? message.result as Record<string, unknown> : undefined;
    const partialResult = resultRecord?.partialResult === true;
    const reported = resultRecord ? agentState(resultRecord.status) : undefined;
    const hasExitCode = !!resultRecord &&
      ["exitCode", "exit_code"].some((key) => typeof resultRecord[key] === "number");
    if (resultIndicatesFailure(message.result, command)) {
      state = "failed";
    } else if (reported === "paused" || reported === "stopped") {
      state = reported;
    } else if (hasExitCode) {
      state = "complete";
    } else if (engine === "codex" && partialResult &&
      (reported === undefined || reported === "active")) {
      state = streaming ? "active" : "stopped";
    } else if (message.result != null) {
      state = reported ?? (resultIndicatesBackgroundRunning(message.result) ? streaming ? "active" : "pending" : "complete");
    } else if (!isCurrentTurn || !streaming) {
      state = "pending";
    }
    const endedAtMs = state === "active" ? undefined : parseTimestampMs(messages[i + 1]?.ts) ?? startedAtMs;

    const item: BackgroundTaskItem = {
      key: `bg:${message.seq}`,
      taskId: taskId ?? report?.id,
      nativeTaskId: report?.id,
      nativeTaskRunId: report?.runId,
      toolCallId: message.toolCallId ?? undefined,
      label: label || undefined,
      operation,
      ...(command ? { command } : {}),
      taskType,
      args: message.args,
      state,
      isPersistent,
      ...(output ? { output } : {}),
      ...(stderr ? { stderr } : {}),
      startedAtMs,
      endedAtMs,
      seq: message.seq,
    };
    tasks.push(item);
    stateAt.set(item, i);
    if (report) {
      const bucket = nativeByTaskId.get(report.id) ?? [];
      const existingIdx = report.runId
        ? bucket.findIndex((entry) => entry.nativeTaskRunId === report.runId)
        : bucket.findIndex((entry) => entry.nativeTaskRunId === undefined);
      if (existingIdx >= 0) bucket[existingIdx] = item;
      else bucket.push(item);
      nativeByTaskId.set(report.id, bucket);
    } else if (textTaskId) legacyByTaskId.set(textTaskId, item);
  }

  for (const task of tasks) {
    const candidates = task.nativeTaskId ? reports.byTaskId.get(task.nativeTaskId) : undefined;
    const report = candidates?.length === 1 && task.nativeTaskRunId === undefined ? candidates[0] : candidates?.find((candidate) =>
      candidate.runId === task.nativeTaskRunId && task.nativeTaskRunId !== undefined);
    task.nativeTaskRunAmbiguous = Boolean(task.nativeTaskRunId && !report) ||
      Boolean((candidates?.length ?? 0) > 1 && !report);
    if (!report) continue;
    // Merge native reports and tool receipts by their transcript positions.
    if (report.index >= (stateAt.get(task) ?? -1)) {
      task.state = report.state;
      task.endedAtMs = report.endedAtMs;
    }
  }
  return tasks;
}
