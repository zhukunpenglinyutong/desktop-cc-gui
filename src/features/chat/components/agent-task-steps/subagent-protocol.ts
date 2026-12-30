import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { type Message } from "@/lib/ipc";
import { argText, parseTimestampMs, resultTextFromRow, runRowsOf, topLevelResultText } from "./history";
import { commandArgument, commandHead, commandOutput, COMMAND_TOOLS, resultIndicatesFailure, RIPGREP, SHELLS } from "./shell-commands";
import type { AgentTaskStep, AgentTaskStepState, BackgroundTaskItem, SubagentRef } from "./types";

/**
 * Live subagent/task detection from the message stream.
 *
 * Engine events carry tool calls as `role: "tool"` rows whose text is the
 * tool label (engine-dependent: Claude "Task" / "Agent" / "Workflow",
 * pi-family "task · intent", Codex/Grok spawn_* names, Kimi agent swarm).
 */
export function isSubagentToolLabel(text: string): boolean {
  if (!text) return false;
  // pi-family labels are "name · intent" — match on the tool name head.
  const head = text.split("·")[0].trim().toLowerCase();
  const executable = commandHead(head).name;
  if (SHELLS.test(executable) || RIPGREP.test(executable) || COMMAND_TOOLS.test(executable.replace(/-/g, "_"))) return false;
  const first = head.split(/[\s/\\]+/)[0].replace(/-/g, "_");
  if (first === "task" || first === "agent" || first === "subagent") return true;
  if (first === "spawn" || first === "spawn_agent" || first === "spawn_subagent" || first === "spawnagent") return true;
  if (first === "workflow" || first === "run_workflow" || first === "runworkflow" || first === "pipeline") return true;
  if (first === "dispatch" || first === "dispatch_agent" || first === "delegate") return true;
  if (/^subagent\s*\d+/.test(head)) return true;
  // Match the tool name, never a filename or search term in its title.
  return /^(?:agent_?swarm|(?:run|spawn|dispatch|delegate)_?subagent)$/.test(first);
}

function recordOf(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" ? value as Record<string, unknown> : {};
}

export function reportedModel(value: unknown): string | undefined {
  const row = recordOf(value);
  return argText(row.model) ?? argText(recordOf(row.subagent).model);
}

/** Extract descriptive label, role, model and prompt from a tool call. */
export function extractSubagentTaskInfo(message: Message): {
  label: string;
  subagentType?: string;
  model?: string;
  detail?: string;
} {
  const args = recordOf(message.args);
  const subagent = recordOf(args.subagent);
  const prompt = argText(args.prompt) ?? argText(subagent.prompt) ?? argText(args.task) ?? argText(subagent.task);

  const subagentType =
    typeof args.subagent_type === "string" && args.subagent_type.trim()
      ? args.subagent_type.trim()
      : typeof args.type === "string" && args.type.trim()
        ? args.type.trim()
        : argText(subagent.type);

  const descCandidates = [
    args.description,
    args.subject,
    args.activeForm,
    args.title,
    subagent.description,
    prompt,
  ];
  let description: string | undefined;
  for (const c of descCandidates) {
    if (typeof c === "string" && c.trim()) {
      description = c.trim();
      break;
    }
  }

  const name = typeof args.name === "string" && args.name.trim() ? args.name.trim() : undefined;

  let label = message.text;
  if (message.text.includes("·")) {
    label = message.text;
  } else if (description) {
    if (subagentType) {
      label = `[${subagentType}] ${description}`;
    } else if (name) {
      label = `[${name}] ${description}`;
    } else {
      label = description;
    }
  } else if (subagentType) {
    label = name ? `[${subagentType}] ${name}` : `[${subagentType}] ${message.text}`;
  } else if (name) {
    label = `[${name}] ${message.text}`;
  }

  return {
    label, subagentType,
    model: reportedModel(message.result) ?? reportedModel(args),
    detail: prompt,
  };
}

/** The harness may send an array directly or encode it as JSON text. */
const argArray = (value: unknown): unknown[] => {
  if (Array.isArray(value)) return value;
  if (typeof value !== "string") return [];
  try {
    const parsed: unknown = JSON.parse(value);
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
};

/** The agents a `tasks[]` dispatch spells out. This is the only call shape
 *  that states an agent's kind and assignment, so it is also the source every
 *  later id-only reference inherits from. */
export function dispatchRefsByIndex(args: unknown): (SubagentRef | undefined)[] {
  if (!args || typeof args !== "object") return [];
  return argArray((args as Record<string, unknown>).tasks).map((entry) => {
    if (!entry || typeof entry !== "object") return undefined;
    const row = entry as Record<string, unknown>;
    const id = argText(row.name) ?? argText(row.id) ?? argText(row.label);
    if (!id) return undefined;
    return {
      id,
      label: argText(row.description) ?? id,
      agent: argText(row.agent) ?? argText(row.subagent_type),
      model: reportedModel(row),
      // The assignment is what the panel shows on click, so it stays whole.
      detail: argText(row.task) ?? argText(row.prompt),
    };
  });
}

export function dispatchRefsFromArgs(args: unknown): SubagentRef[] {
  return dispatchRefsByIndex(args).filter((ref): ref is SubagentRef => ref !== undefined);
}

/** OMP progress indexes are zero-based positions in the original tasks array,
 *  including partial/out-of-order snapshots. `id` is the allocated agent id,
 *  not the async job handle. Only a singleton is unambiguous without index. */
export function dispatchIdsFromProgress(
  refs: (SubagentRef | undefined)[],
  result: unknown,
): Map<SubagentRef, string> {
  const ids = new Map<SubagentRef, string>();
  if (!result || typeof result !== "object") return ids;
  const details = (result as Record<string, unknown>).details;
  if (!details || typeof details !== "object") return ids;
  const progress = (details as Record<string, unknown>).progress;
  if (!Array.isArray(progress)) return ids;
  const byIndex = new Map<number, string>();
  const byId = new Map<string, number>();
  const ambiguous = new Set<number>();
  for (const entry of progress) {
    if (!entry || typeof entry !== "object") continue;
    const row = entry as Record<string, unknown>;
    const id = argText(row.id);
    const index = row.index === undefined && refs.length === 1 && progress.length === 1
      ? 0
      : row.index;
    if (!id || typeof index !== "number" || !Number.isSafeInteger(index) || !refs[index]) continue;
    if (byIndex.has(index)) ambiguous.add(index);
    const previous = byId.get(id);
    if (previous !== undefined && previous !== index) {
      ambiguous.add(previous);
      ambiguous.add(index);
    }
    byIndex.set(index, id);
    byId.set(id, index);
  }
  for (const [index, id] of byIndex) {
    const ref = refs[index];
    if (ref && !ambiguous.has(index)) ids.set(ref, id);
  }
  return ids;
}

/** The ids a coordination (`hub`) call names on its own — a wait, a cancel,
 *  a targeted roster check. These say who is out there, never what kind of
 *  agent it is or what it was told to do. */
export function waitIdsFromArgs(args: unknown): string[] {
  if (!args || typeof args !== "object") return [];
  const ids: string[] = [];
  for (const entry of argArray((args as Record<string, unknown>).ids)) {
    const id = argText(entry);
    // hub background job handles are processes/waits, not delegated agents.
    if (id && !/^bg_/i.test(id)) ids.push(id);
  }
  return ids;
}

/** The subagents one delegation call names, in call order. A `task` call
 *  spells out the agents it spawns under `tasks[]`; a `hub` wait names the
 *  ids it is waiting on. A call that names none (a roster check, a bare
 *  delegation) is left to the caller as a single step of its own. */
export function subagentRefsFromArgs(args: unknown): SubagentRef[] {
  const refs = dispatchRefsFromArgs(args);
  for (const id of waitIdsFromArgs(args)) refs.push({ id });
  return refs;
}

/** The dispatch behind an id a `hub` call named on its own. The id the run
 *  reports back is not always the name the dispatch asked for: a re-spawn is
 *  disambiguated with a numeric suffix, so "PluginReview-2" is the runtime id
 *  of the agent dispatched as "PluginReview". Only a trailing `-<digits>`
 *  counts — looser prefix matching would let unrelated agents inherit each
 *  other's kind and assignment. */
export function resolveDispatch(
  id: string,
  dispatched: Map<string, SubagentRef>,
): SubagentRef | undefined {
  const exact = dispatched.get(id);
  if (exact) return exact;
  const base = id.replace(/-\d+$/, "");
  return base === id ? undefined : dispatched.get(base);
}

/** Engine status word → panel state. One table for both the panel and the
 *  hidden-delivery filter: a word this returns `undefined` for is never

 *  treated as settled by either side. */
export function agentState(status: unknown): AgentTaskStepState | undefined {
  if (typeof status !== "string") return undefined;
  switch (status.trim().toLowerCase()) {
    case "active":
    case "in_progress":
    case "pending":
    case "queued":
    case "running":
      return "active";
    case "paused":
      return "paused";
    case "aborted":
    case "canceled":
    case "cancelled":
    case "interrupted":
    case "killed":
    case "stopped":
      return "stopped";
    case "complete":
    case "completed":
    case "done":
      return "complete";
    case "error":
    case "errored":
    case "failed":
    case "timed_out":
    case "timeout":
      return "failed";
    case "finished":
    case "idle":
    case "parked":
    case "succeeded":
    case "success":
      return "complete";
    default:
      return undefined;
  }
}

/** Shared empty result: most rows carry no tool result, and the fold runs on
 *  every stream flush, so allocating a Map per row is pure churn. Callers only
 *  read it. */
const NO_JOB_STATES: ReadonlyMap<string, AgentTaskStepState> = new Map();

/** Job states from tool results and hidden status deliveries: `details.jobs`
 *  on a wait, `details.peers` on a roster, `details.progress` on a dispatch.
 *  Unknown states are ignored instead of being guessed terminal. */
export function jobStatesFromResult(result: unknown): ReadonlyMap<string, AgentTaskStepState> {
  if (!result || typeof result !== "object") return NO_JOB_STATES;
  const states = new Map<string, AgentTaskStepState>();
  const details = (result as Record<string, unknown>).details;
  if (!details || typeof details !== "object") return NO_JOB_STATES;
  const buckets = ["jobs", "peers", "progress"].map((key) =>
    (details as Record<string, unknown>)[key],
  );
  for (const bucket of buckets) {
    if (!Array.isArray(bucket)) continue;
    for (const entry of bucket) {
      if (!entry || typeof entry !== "object") continue;
      const row = entry as Record<string, unknown>;
      const id = argText(row.id) ?? argText(row.agentId) ?? argText(row.jobId);
      const state = agentState(row.status);
      if (id && state) states.set(id, state);
    }
  }
  return states;
}

const reportedActivities = new WeakMap<object, NonNullable<AgentTaskStep["activity"]>>();

export function reportedActivity(value: unknown): AgentTaskStep["activity"] {
  if (!value || typeof value !== "object") return undefined;
  const cached = reportedActivities.get(value);
  if (cached) return cached.length ? cached : undefined;
  const source = recordOf(value);
  const steps = source.steps ?? recordOf(source.details).steps;
  if (!Array.isArray(steps)) return undefined;

  const activity = steps.flatMap<NonNullable<AgentTaskStep["activity"]>[number]>((entry) => {
    if (typeof entry === "string" && entry.trim()) return [{ label: entry.trim() }];
    const step = recordOf(entry);
    const args = step.args ?? step.arguments ?? step.input;
    const command = commandArgument(step) ?? (typeof args === "object" ? commandArgument(args) : undefined);
    const kind = step.type ?? step.kind ?? step.role;
    const label = argText(step.title) ?? argText(step.label) ?? argText(step.text) ?? argText(step.name);
    const tool = argText(step.tool) ?? argText(step.toolName) ?? argText(step.tool_name)
      ?? (command || kind === "tool" || kind === "tool_call" || kind === "command_execution" ? argText(step.name) ?? label ?? command : undefined);
    const status = argText(step.status);
    if (!tool) return label ? [{ label, status }] : [];

    const result = step.result ?? step.output;
    // Some engines put status on the step and the exit code in its result.
    // Classify the envelope together so an rg no-match stays a normal result.
    const report = { ...step, ...recordOf(result) };
    const { output, stderr } = commandOutput(report);
    const stdout = output ?? (command ? argText(result) : undefined);
    const failed = resultIndicatesFailure(report, command);
    const reportedState = agentState(report.status);
    const ripgrepNoMatch = !failed && reportedState === "failed" && command !== undefined &&
      RIPGREP.test(commandHead(command).name) &&
      (report.exitCode === 1 || report.exit_code === 1);
    const state = failed ? "failed"
      : ripgrepNoMatch ? "complete"
        : reportedState ?? (result != null || stdout || stderr ? "complete" : undefined);
    return [{
      label: label ?? tool, status, tool, command, args, stdout, stderr, state,
      result: stdout || stderr ? undefined : result,
    }];
  });
  reportedActivities.set(value, activity);
  return activity.length ? activity : undefined;
}

/** Per-job final reports from `details.jobs` / `details.peers` /
 *  `details.progress` — the same buckets `jobStatesFromResult` reads
 *  states from, kept as a separate map so this purely-additive read never
 *  changes the existing state fold's behavior or its cache. */
export function jobResultsFromResult(result: unknown): ReadonlyMap<string, string> {
  const texts = new Map<string, string>();
  if (!result || typeof result !== "object") return texts;
  const details = (result as Record<string, unknown>).details;
  if (!details || typeof details !== "object") return texts;
  const buckets = ["jobs", "peers", "progress"].map((key) => (details as Record<string, unknown>)[key]);
  for (const bucket of buckets) {
    if (!Array.isArray(bucket)) continue;
    for (const entry of bucket) {
      if (!entry || typeof entry !== "object") continue;
      const row = entry as Record<string, unknown>;
      const id = argText(row.id) ?? argText(row.agentId) ?? argText(row.jobId);
      const text = resultTextFromRow(row);
      if (id && text) texts.set(id, text);
    }
  }
  return texts;
}

/** An unfiltered `hub jobs` result is the complete process-local roster. A
 *  refresh re-reads such a result as a hidden status row: it keeps its `op`
 *  and arguments, so absence still means "ended" there. */
export function isCompleteJobsRoster(message: Message): boolean {
  if (message.role !== "tool" && message.role !== AGENT_STATUS_ROLE) return false;
  if (!message.result || typeof message.result !== "object") return false;
  const details = (message.result as Record<string, unknown>).details;
  if (!details || typeof details !== "object") return false;
  const args = message.args && typeof message.args === "object"
    ? message.args as Record<string, unknown>
    : {};
  const roster = details as Record<string, unknown>;
  return args.op === "jobs" &&
    roster.op === "jobs" &&
    // Any filter arg (`ids`, a future `status`, …) means a partial roster,
    // not the complete one — only a bare `op`-only call qualifies.
    Object.keys(args).every((key) => key === "op") &&
    Array.isArray(roster.jobs) &&
    roster.jobs.every((entry) => {
      if (!entry || typeof entry !== "object") return false;
      const row = entry as Record<string, unknown>;
      return !!(argText(row.id) ?? argText(row.agentId) ?? argText(row.jobId)) && agentState(row.status) !== undefined;
    });
}

/** Tool name head of a tool row's label ("task · Dispatching…" → "task").
 *  The tag a row falls back to when the harness names no agent kind: the
 *  `task` tool writes `agent` on some dispatches (scout batches) and omits it
 *  on others (task batches), and a row with no tag at all says nothing about
 *  where it came from.
 *
 *  `hub` is excluded: it is the coordination tool, not an agent kind, so a
 *  wait-named agent whose dispatch cannot be resolved must render untagged
 *  rather than claim a kind it never had.
 */
export function toolHead(text: string): string | undefined {
  const head = text.split("·")[0].trim().split(/[\s/\\]+/)[0];
  if (!head || head.length > 24) return undefined;
  return head.toLowerCase() === "hub" ? undefined : head;
}

type ClaudeTaskReport = {
  id: string;
  index: number;
  generation: number;
  state: AgentTaskStepState;
  toolCallId?: string;
  runId?: string;
  type?: string;
  backgrounded?: boolean;
  model?: string;
  description?: string;
  summary?: string;
  activity?: NonNullable<AgentTaskStep["activity"]>;
  endedAtMs?: number;
  output?: string;
  outputSource?: BackgroundTaskItem["outputSource"];
  stderr?: string;
};

export function resultIndicatesBackgroundRunning(result: unknown): boolean {
  const text = topLevelResultText(result)?.toLowerCase() ?? "";
  return text.includes("running in background") || text.includes("started in background") ||
    text.includes("background task") || text.includes("command running");
}

export function taskControl(row: Message) {
  const head = row.text.split("·")[0].trim().toLowerCase().replace(/-/g, "_");
  const stop = /^(?:taskstop|task_stop|kill_shell|stop_background)$/.test(head);
  if (!stop && !/^(?:taskoutput|task_output|bash_output)$/.test(head)) return;
  const args = recordOf(row.args);
  const id = argText(args.task_id) ?? argText(args.taskId) ??
    argText(stop ? args.shell_id : args.bash_id) ?? argText(args.id);
  return { id, runId: argText(args.run_id) ?? argText(args.runId), stop };
}

// TaskOutput can finish or time out while the target keeps running. Only a
// structured target status or numeric exit says anything about the task.
function outputTaskState(
  target: Record<string, unknown>, nested: boolean, command?: string,
): AgentTaskStepState | undefined {
  const status = argText(target.status)?.toLowerCase();
  // A nested task has its own status. In flat receipts, ignore the read
  // operation's success/error fields and retain explicit lifecycle words.
  if (!nested && (target.isError === true || target.is_error === true || target.subtype === "error" ||
      target.success === false || target.error || /^(?:error|errored|timeout|timed_out)$/.test(status ?? ""))) return;
  if (status === "stopped" || status === "paused") return status;
  if (Number.isSafeInteger(target.exitCode) || Number.isSafeInteger(target.exit_code)) {
    return resultIndicatesFailure(target, command) ? "failed" : "complete";
  }
  if (!nested && (status === "success" || status === "succeeded")) return;
  return agentState(status);
}

/** Apply the same receipt semantics to native tasks and legacy text-only history. */
export function taskReceipt(row: Message, stop: boolean, command?: string) {
  if (row.result == null) return;
  const result = recordOf(row.result);
  if (stop && (resultIndicatesFailure(row.result, command) || result.subtype === "error" ||
      /^(?:aborted|cancelled|canceled|interrupted|killed)$/i.test(argText(result.status) ?? ""))) return;
  const task = result.task && typeof result.task === "object" ? recordOf(result.task) : undefined;
  const logs = stop ? {} : commandOutput(row.result);
  const nested = !stop && task ? commandOutput(task) : undefined;
  const output = nested?.output ?? logs.output;
  const stderr = nested?.stderr ?? logs.stderr;
  const truncated = !stop && (result.outputTruncated === true || task?.outputTruncated === true);
  const state = stop ? "stopped" : outputTaskState(task ?? result, !!task, command);
  return {
    ...(output !== undefined && { output }),
    ...((output !== undefined || truncated) && {
      outputTruncated: truncated,
      outputSource: truncated ? { seq: row.seq, toolCallId: row.toolCallId ?? undefined } : undefined,
    }),
    ...(stderr !== undefined && { stderr }),
    ...(state && { state, endedAtMs: state === "active" ? undefined : parseTimestampMs(row.ts) }),
  };
}

export function applyTaskReceipt(
  target: ClaudeTaskReport | BackgroundTaskItem, receipt: ReturnType<typeof taskReceipt>,
) {
  if (!receipt) return false;
  const { state, endedAtMs, ...logs } = receipt;
  Object.assign(target, logs);
  if (!state || (state === "active" && terminal(target.state))) return false;
  target.state = state;
  target.endedAtMs = endedAtMs;
  return true;
}

type ClaudeReports = {
  byId: Map<string, ClaudeTaskReport>;
  byToolCall: Map<string, ClaudeTaskReport>;
  byTaskId: Map<string, ClaudeTaskReport[]>;
  ambiguousCalls: Set<string>;
};

function receiptTarget(reports: ClaudeTaskReport[], runId: string | undefined, row: Message) {
  if (runId) return reports.find((report) => report.runId === runId);
  const target = row.claudeStopTarget;
  if (target) {
    // A call-only generation can acquire its run id while the request waits.
    return reports.find((report) => report.id === target.taskId && (target.runId === undefined || report.runId === target.runId) &&
      report.toolCallId === target.toolCallId && report.generation === target.generation);
  }
  // A single *active* report isn't enough. An older request may have been
  // acknowledged after the id was assigned to its successor.
  return reports.length === 1 ? reports[0] : undefined;
}

function terminal(state: BackgroundTaskItem["state"]) {
  return state === "failed" || state === "complete" || state === "stopped";
}

type Signal = { row: Message; index: number };

function compareReceipts(a: Signal, b: Signal): number {
  return (a.row.receiptOrder ?? 0) - (b.row.receiptOrder ?? 0) || a.index - b.index;
}

const claudeReports = new WeakMap<Message[], ClaudeReports>();

export function claudeTaskReports(messages: Message[]): ClaudeReports {
  const cached = claudeReports.get(messages);
  if (cached) return cached;
  const byId = new Map<string, ClaudeTaskReport>();
  const byTaskId = new Map<string, ClaudeTaskReport[]>();
  const byToolCall = new Map<string, ClaudeTaskReport>();
  const ambiguousCalls = new Set<string>();
  const indexed = { byId, byToolCall, byTaskId, ambiguousCalls };
  const { signals, tools } = runRowsOf(messages);
  if (!signals.some(({ row }) => row.role === AGENT_STATUS_ROLE && recordOf(row.result).claudeTask)) {
    claudeReports.set(messages, indexed);
    return indexed;
  }
  const calls = new Map<string, Signal>();
  for (const entry of tools) {
    const call = entry.row.toolCallId;
    if (!call) continue;
    if (calls.has(call)) ambiguousCalls.add(call);
    calls.set(call, entry);
  }

  // A live tool result patches the original call in place. Replay receipts
  // after historical rows, preserving transcript order for legacy history.
  const ordered = signals.some((entry, i) => i > 0 && compareReceipts(entry, signals[i - 1]) < 0)
    ? [...signals].sort(compareReceipts)
    : signals;
  for (const { row, index } of ordered) {
    if (row.role === "tool") {
      const control = taskControl(row);
      if (!control?.id) continue;
      const candidates = byTaskId.get(control.id);
      if (!candidates) continue;
      const report = receiptTarget(candidates, control.runId, row);
      if (!report) continue;
      const origin = report.toolCallId && calls.get(report.toolCallId);
      const receipt = taskReceipt(row, control.stop, origin ? commandArgument(origin.row.args) : undefined);
      if (applyTaskReceipt(report, receipt)) report.index = index;
      continue;
    }
    if (row.role !== AGENT_STATUS_ROLE) continue;
    const task = recordOf(recordOf(row.result).claudeTask);
    const id = argText(task.id);
    if (!id) continue;
    const runId = argText(task.run_id);
    const call = argText(task.tool_use_id);
    const key = runId ? `${id}\u0000${runId}` : id;
    const runs = byTaskId.get(id) ?? [];
    let report = byId.get(key);
    if (runId && call && !report) {
      // Only a shared call can connect a late run id to a runless start.
      // Re-key the existing generation so its details and captured receipts survive.
      const matches = runs.filter(run => run.toolCallId === call && !run.runId);
      const prior = matches.length === 1 ? matches[0] : undefined;
      if (prior && !(task.event === "started" && terminal(prior.state))) {
        byId.delete(byId.get(id) === prior ? id : `${id}\u0000\u0000${prior.generation}`);
        prior.runId = runId;
        byId.set(key, prior);
        report = prior;
      }
    } else if (!runId && task.event === "started" && report &&
        (!call || call !== report.toolCallId || terminal(report.state))) {
      // Keep the old generation addressable by its own call. Nothing on it
      // (particularly tool_use_id) may become a default for this new start.
      byId.set(`${id}\u0000\u0000${report.generation}`, report);
      report = undefined;
    } else if (!runId && task.event !== "started" && runs.length) {
      const matches = call ? runs.filter(run => run.toolCallId === call) : runs;
      if (matches.length === 1) report = matches[0];
      else if (runs.length === 1 && !runs[0].toolCallId) report = runs[0];
      else continue;
    }
    if (!report) {
      report = { id, runId, index, generation: runs.length + 1, state: "active" };
      runs.push(report);
      byTaskId.set(id, runs);
      byId.set(key, report);
    }
    if (call && report.toolCallId && call !== report.toolCallId) continue;
    const state = agentState(task.status) ?? report.state;
    if (terminal(report.state) && !terminal(state) && task.event !== "started") continue;
    const summary = argText(task.summary);
    const lastTool = argText(task.last_tool_name);
    if (lastTool) {
      const activity = report.activity ??= [];
      const status = state === "active" ? summary : undefined;
      if (activity.at(-1)?.label !== lastTool) activity.push({ label: lastTool, status });
      else if (status) activity[activity.length - 1] = { label: lastTool, status };
    }
    report.index = index;
    report.state = state;
    report.toolCallId ??= call;
    report.type = argText(task.task_type) ?? report.type;
    if (typeof task.is_backgrounded === "boolean") report.backgrounded = task.is_backgrounded;
    report.model = reportedModel(task) ?? report.model;
    report.description = argText(task.description) ?? report.description;
    report.summary = summary ?? report.summary;
    report.endedAtMs = state === "active" ? undefined : parseTimestampMs(row.ts);
  }

  for (const report of byId.values()) {
    const call = report.toolCallId;
    if (!call) continue;
    if (byToolCall.has(call)) ambiguousCalls.add(call);
    else byToolCall.set(call, report);
  }
  // A tool-level failure has no run id. Resolve ambiguity before applying
  // the receipt as well as before exposing a binding to the controls.
  for (const call of ambiguousCalls) byToolCall.delete(call);
  for (const [call, report] of byToolCall) {
    const origin = calls.get(call);
    if (!origin || !resultIndicatesFailure(origin.row.result, commandArgument(origin.row.args))) continue;
    if (compareReceipts(origin, { row: messages[report.index], index: report.index }) > 0) {
      report.state = "failed";
      report.index = origin.index;
      report.endedAtMs = parseTimestampMs(origin.row.ts);
      report.summary = topLevelResultText(origin.row.result);
      report.output = undefined;
      report.outputSource = undefined;
      report.stderr = undefined;
    }
  }
  claudeReports.set(messages, indexed);
  return indexed;
}

export function nativeTaskBinding(reports: ClaudeReports, toolCallId?: string) {
  const report = toolCallId ? reports.byToolCall.get(toolCallId) : undefined;
  const ambiguous = toolCallId !== undefined && reports.ambiguousCalls.has(toolCallId);
  return {
    toolCallId,
    nativeTaskId: report?.id,
    nativeTaskRunId: report?.runId,
    nativeTaskRunAmbiguous: ambiguous || !!(report && !report.runId && reports.byTaskId.get(report.id)?.at(-1) !== report),
  };
}
