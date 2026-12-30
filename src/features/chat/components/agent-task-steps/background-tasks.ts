import type { Message } from "@/lib/ipc";
import { argText, factsOf, parseTimestampMs, runRowsOf } from "./history";
import {
  agentState, applyTaskReceipt, claudeTaskReports, isSubagentToolLabel, nativeTaskBinding,
  resultIndicatesBackgroundRunning, taskControl, taskReceipt, toolHead,
} from "./subagent-protocol";
import {
  codexCommand,
  codexCommandState,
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
  if (isSubagentToolLabel(message.text)) return false;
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

/** Native lifecycle and control receipts have already been folded by
 * claudeTaskReports. Only legacy history can use a text hint for display. */
export function deriveBackgroundTasks(messages: Message[], streaming: boolean, engine?: string): BackgroundTaskItem[] {
  const tasks: BackgroundTaskItem[] = [];
  const legacyByTaskId = new Map<string, BackgroundTaskItem | null>();
  const { turnStart, tools } = runRowsOf(messages);
  const reports = !engine || engine === "claude" ? claudeTaskReports(messages) : undefined;

  for (const { row: message, index: i } of tools) {
    const args = message.args && typeof message.args === "object" ? message.args as Record<string, unknown> : {};
    const control = taskControl(message);
    if (control) {
      const { id, runId, stop } = control;
      if (!reports || !id || runId || message.claudeStopTarget || reports.byTaskId.has(id)) continue;
      const legacy = legacyByTaskId.get(id);
      if (legacy) applyTaskReceipt(legacy, taskReceipt(message, stop, legacy.command));
      continue;
    }

    const head = message.text.split("·")[0].trim().toLowerCase().replace(/-/g, "_");
    const report = message.toolCallId ? reports?.byToolCall.get(message.toolCallId) : undefined;
    const reportedBackground = report && report.backgrounded !== false && (SHELLS.test(head) || COMMAND_TOOLS.test(head));
    const codex = engine === "codex" ? codexCommand(message) : undefined;
    if (!(factsOf(message).backgroundCommand ??= isBackgroundCommandTool(message)) &&
        !reportedBackground && !(codex && persistentCommand(codex))) continue;

    const command = codex ?? commandArgument(message.args)
      ?? (SHELLS.test(commandHead(message.text).name) ? message.text : undefined);
    const description = argText(args.description) ?? argText(args.title) ?? argText(args.toolSummary);
    const title = command && commandTitle(command);
    const label = title || (!command && description && shortTaskTitle(description));
    const operation = command ? commandTaskLabel(command) : "runCommand";
    const taskType = argText(args.task_type) ?? toolHead(message.text) ?? "background";
    const isPersistent = Boolean(args.isDaemon === true || args.persistent === true || (command && persistentCommand(command)));
    const taskId = report?.id ?? backgroundTaskIdFromMessage(message);
    const startedAtMs = parseTimestampMs(message.ts);
    const { output, stderr } = commandOutput(message.result);
    const isCurrentTurn = i >= turnStart;
    const result = message.result && typeof message.result === "object"
      ? message.result as Record<string, unknown> : undefined;
    const reported = agentState(result?.status);
    const codexState = codex ? codexCommandState(message, isCurrentTurn, streaming) : undefined;
    let state: BackgroundTaskState;
    if (report) {
      state = report.state;
    } else if (codexState) {
      state = codexState;
    } else if (resultIndicatesFailure(message.result, command)) {
      state = "failed";
    } else if (reported === "paused" || reported === "stopped") {
      state = reported;
    } else if (typeof result?.exitCode === "number" || typeof result?.exit_code === "number") {
      state = "complete";
    } else if (engine === "codex" && result?.partialResult === true && (!reported || reported === "active")) {
      state = isCurrentTurn && streaming ? "active" : "stopped";
    } else if (message.result !== undefined) {
      state = reported ?? (resultIndicatesBackgroundRunning(message.result) ? isCurrentTurn && streaming ? "active" : "pending" : "complete");
    } else if (message.toolInterrupted) {
      state = "stopped";
    } else {
      state = isCurrentTurn && streaming ? "active" : "pending";
    }

    const item: BackgroundTaskItem = {
      key: `bg:${message.seq}`,
      taskId,
      ...(reports ? nativeTaskBinding(reports, message.toolCallId) : { toolCallId: message.toolCallId }),
      label: label || undefined,
      operation,
      ...(command ? { command } : {}),
      taskType,
      args: message.args,
      state,
      isPersistent,
      output: report?.output ?? output,
      stderr: report?.stderr ?? stderr,
      ...(report?.outputSource
        ? { outputTruncated: true, outputSource: report.outputSource }
        : result?.outputTruncated === true && report?.output === undefined && { outputTruncated: true }),
      startedAtMs,
      endedAtMs: state === "active" ? undefined : report ? report.endedAtMs
        : reported ? startedAtMs : parseTimestampMs(messages[i + 1]?.ts) ?? startedAtMs,
      seq: message.seq,
    };
    tasks.push(item);
    if (!report && taskId) legacyByTaskId.set(taskId, legacyByTaskId.has(taskId) ? null : item);
  }
  return tasks;
}
