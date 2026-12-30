import type { Message } from "@/lib/ipc";
import { isBackgroundCommandTool } from "./background-tasks";
import { argText, factsOf, isEditToolLabel, parseTimestampMs, runRowsOf } from "./history";
import { agentState, claudeTaskReports, dispatchRefsByIndex, isSubagentToolLabel } from "./subagent-protocol";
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
  taskToolName,
  COMMAND_TOOLS,
  RIPGREP,
  SHELLS,
} from "./shell-commands";
import { todoPayloadOf } from "./todos";
import type { AgentTaskStepState, MainFlowStep, MainFlowStepState } from "./types";

type MainTool = Pick<MainFlowStep, "kind" | "label" | "detail" | "title" | "command">;

function classifyCommand(command: string, detail?: string): MainTool {
  const label = commandTaskLabel(command);
  return {
    kind: label === "readFiles" || label === "searchCode" ? "read" : label === "editCode" ? "edit" : "exec",
    label, detail, command, title: commandTitle(command),
  };
}

function classifyMainTool(message: Message): MainTool {
  const args = message.args && typeof message.args === "object" ? message.args as Record<string, unknown> : {};
  const title = message.text.split("·")[0].trim();
  const executable = commandHead(title).name;
  const shell = SHELLS.test(executable) || COMMAND_TOOLS.test(executable.replace(/-/g, "_"));
  const input = args.command ?? args.cmd ?? args.script;
  const command = commandArgument(message.args);
  const detail = [...new Set([
    message.text,
    message.path,
    typeof input === "string" ? input : undefined,
    typeof message.args === "string" ? message.args : JSON.stringify(message.args, null, 2),
  ].filter(Boolean))].join("\n");

  if (shell || RIPGREP.test(executable)) return classifyCommand(command ?? title, detail);

  // Codex app-server supplies args.tool. Older transcripts and other engines
  // put the MCP namespace directly in the tool label.
  const name = (argText(args.tool) ?? title).split(/__|[/:]/).at(-1)!.toLowerCase().replace(/-/g, "_");
  if (isEditToolLabel(name)) return { kind: "edit", label: "editCode", detail };
  if (/^(?:read|view|ls|read_file|read_text_file|read_multiple_files|view_file|list_dir|list_directory)$/.test(name)) {
    return { kind: "read", label: "readFiles", detail };
  }
  if (/(?:^|_)(?:grep|search|glob|find_by_name)(?:$|_)/.test(name)) {
    return { kind: "read", label: "searchCode", detail };
  }
  if (/(?:^|_)(?:status|health|ping)(?:$|_)/.test(name)) {
    return { kind: "tool", label: "queryStatus", detail };
  }
  // codex exec puts the full command in the tool payload, without a tool name.
  if (command && (input !== undefined || command.startsWith(title))) {
    return classifyCommand(command, detail);
  }
  return { kind: "tool", label: "callTool", detail };
}

function isTodoOrControlTool(message: Message): boolean {
  if (todoPayloadOf(message) !== null) return true;
  const head = message.text.split("·")[0].trim().toLowerCase().split(/[\s/\\]+/)[0].replace(/-/g, "_");
  return [
    "todo",
    "todowrite",
    "todo_write",
    "taskcreate",
    "task_create",
    "taskupdate",
    "task_update",
    "tasklist",
    "task_list",
    "taskget",
    "task_get",
    "taskstop",
    "task_stop",
    "taskoutput",
    "task_output",
    "bash_output",
    "kill_shell",
    "stop_background",
  ].includes(head);
}

function defaultStepState(
  row: Message, command: string | undefined, streaming: boolean, followed: boolean, dispatch: boolean,
  nativeState?: AgentTaskStepState,
): MainFlowStepState {
  const result = row.result && typeof row.result === "object" ? row.result as Record<string, unknown> : undefined;
  const reported = agentState(result?.status);
  if (resultIndicatesFailure(row.result, command)) return "failed";
  if (reported === "paused" || reported === "stopped") return reported;
  if (nativeState && nativeState !== "active") return nativeState;
  if (typeof result?.exitCode === "number" || typeof result?.exit_code === "number") return "complete";
  if (result?.partialResult === true && (reported === undefined || reported === "active")) {
    return streaming ? "active" : "stopped";
  }
  const complete = !streaming || dispatch ||
    (reported !== "active" && (row.result != null || (!row.toolCallId && followed)));
  return complete ? "complete" : "active";
}

/** Keep individual operations for the inspector. The canvas groups them into phases. */
export function deriveMainFlowSteps(
  messages: Message[], streaming: boolean, backgroundSeqs?: ReadonlySet<number>, engine?: string,
): MainFlowStep[] {
  const { turnStart, tools } = runRowsOf(messages);
  const reports = !engine || engine === "claude" ? claudeTaskReports(messages) : undefined;
  const steps: MainFlowStep[] = [];
  for (const { row, index } of tools) {
    if (index < turnStart) continue;
    const facts = factsOf(row);
    if (backgroundSeqs?.has(row.seq) || (facts.backgroundCommand ??= isBackgroundCommandTool(row)) ||
        (facts.controlTool ??= isTodoOrControlTool(row))) continue;

    const dispatch = isSubagentToolLabel(row.text) ||
      (facts.refs ??= dispatchRefsByIndex(row.args)).some((ref) => ref !== undefined);
    const codex = !dispatch && engine === "codex" ? codexCommand(row) : undefined;
    if (codex && persistentCommand(codex)) continue;
    // Only cache engine-independent facts. A raw legacy title needs a
    // command classification even when the row has no arguments.
    const base: MainTool = dispatch
      ? { kind: "dispatch", label: "dispatchAgents" }
      : (facts.mainTool ??= classifyMainTool(row));
    const classification = codex && codex !== base.command ? classifyCommand(codex, base.detail) : base;
    const args = row.args && typeof row.args === "object" ? row.args as Record<string, unknown> : {};
    const nested = args.arguments && typeof args.arguments === "object" ? args.arguments as Record<string, unknown> : args;
    const path = row.path ?? argText(nested.file_path) ?? argText(nested.filePath) ?? argText(nested.path);
    const target = path ?? argText(nested.pattern) ?? argText(nested.query);
    const editPath = classification.kind === "edit" && path && !/^[a-z][a-z0-9+.-]*:\/\//i.test(path) ? path : undefined;
    const startedAtMs = parseTimestampMs(row.ts);
    const next = messages[index + 1];
    const nextTime = next ? parseTimestampMs(next.ts) : undefined;
    const command = classification.kind === "dispatch"
      ? undefined
      : classification.command ?? commandArgument(row.args) ?? row.text.split("·")[0].trim();
    const native = classification.command && row.toolCallId ? reports?.byToolCall.get(row.toolCallId) : undefined;
    const state = (codex ? codexCommandState(row, index >= turnStart, streaming) : undefined)
      ?? defaultStepState(row, command, streaming, index < messages.length - 1, dispatch, native?.state);
    const { output, stderr } = dispatch ? {} : commandOutput(row.result);
    const result = output ?? (!dispatch && row.result != null && typeof row.result === "object"
      ? JSON.stringify(row.result, null, 2) : undefined);
    steps.push({
      ...classification,
      key: `main:${row.seq}`, seq: row.seq, tool: taskToolName(row.text),
      target, editPath, args: row.args,
      command: classification.command,
      result, stdout: classification.command ? output : undefined, stderr, state, startedAtMs,
      endedAtMs: state === "active" ? undefined : nextTime ?? startedAtMs,
    });
  }
  return steps;
}
