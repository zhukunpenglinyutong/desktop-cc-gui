import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { type Message } from "@/lib/ipc";
import { argText, parseTimestampMs, resultTextFromRow, runRowsOf } from "./history";
import { commandArgument, commandHead, commandOutput, COMMAND_TOOLS, resultIndicatesFailure, RIPGREP, SHELLS } from "./shell-commands";
import type { AgentTaskStep, AgentTaskStepState, SubagentRef } from "./types";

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
  if (first === "spawn" || first === "spawn_agent" || first === "spawn_subagent") return true;
  if (first === "workflow" || first === "run_workflow" || first === "pipeline") return true;
  if (first === "dispatch" || first === "dispatch_agent" || first === "delegate") return true;
  if (/^subagent\s*\d+/.test(head)) return true;
  if (head.includes("spawn agent") || head.includes("spawn subagent")) return true;
  if (head.includes("agent swarm") || head.includes("agent_swarm")) return true;
  if (head.includes("workflow") || head.includes("subagent")) return true;
  return false;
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
};

/** A successful TaskStop names a task id, optionally with a run id. Run-id'd
 *  reports are keyed by `id\0runId`; resolve the receipt to the single report
 *  it can confirm: an explicit run id, the only report for the task, or the
 *  only active one when an id was reused. Ambiguous reuse leaves every run
 *  untouched rather than stopping the wrong one. */
function stoppableClaudeReport(
  byId: Map<string, ClaudeTaskReport>,
  id: string,
  runId?: string,
): { key: string; report: ClaudeTaskReport } | undefined {
  if (runId) {
    const key = `${id}\u0000${runId}`;
    const report = byId.get(key);
    return report ? { key, report } : undefined;
  }
  const matches = [...byId.entries()].filter(([, report]) => report.id === id);
  if (matches.length === 1) return { key: matches[0][0], report: matches[0][1] };
  const active = matches.filter(([, report]) => report.state === "active");
  if (active.length === 1) return { key: active[0][0], report: active[0][1] };
  return undefined;
}

const claudeReports = new WeakMap<Message[], {
  byId: Map<string, ClaudeTaskReport>;
  byToolCall: Map<string, ClaudeTaskReport>;
  byTaskId: Map<string, ClaudeTaskReport[]>;
}>();
export function claudeTaskReports(messages: Message[]) {
  const cached = claudeReports.get(messages);
  if (cached) return cached;
  const byId = new Map<string, ClaudeTaskReport>();
  for (const { row, index } of runRowsOf(messages).signals) {
    if (row.role === "tool" && /^(?:taskstop|task_stop|kill_shell|stop_background)$/.test(row.text.split("·")[0].trim().toLowerCase().replace(/-/g, "_"))) {
      const args = recordOf(row.args);
      const id = argText(args.task_id) ?? argText(args.taskId) ?? argText(args.shell_id) ?? argText(args.id);
      const runId = argText(args.run_id) ?? argText(args.runId);
      if (id && row.result != null && !resultIndicatesFailure(row.result)) {
        const target = stoppableClaudeReport(byId, id, runId);
        if (target) {
          byId.set(target.key, { ...target.report, state: "stopped", index, endedAtMs: parseTimestampMs(row.ts) });
        }
      }
      continue;
    }
    if (row.role !== AGENT_STATUS_ROLE || !row.result || typeof row.result !== "object") continue;
    const data = (row.result as Record<string, unknown>).claudeTask;
    if (!data || typeof data !== "object") continue;
    const task = data as Record<string, unknown>;
    const id = argText(task.id);
    if (!id) continue;
    const runId = argText(task.run_id);
    const reportKey = runId ? `${id}\u0000${runId}` : id;
    const previous = byId.get(reportKey);
    const state = task.status === "failed" ? "failed" : agentState(task.status) ?? previous?.state ?? "active";
    // A late task_progress from a run that already ended (the task id may have
    // been reused by a newer run) must not resurrect the archived report: only
    // an explicit task_started may reopen a terminal run.
    const previousTerminal = previous?.state === "failed" || previous?.state === "complete" || previous?.state === "stopped";
    if (previousTerminal && state === "active" && task.event !== "started") continue;
    const lastTool = argText(task.last_tool_name);
    const summary = argText(task.summary);
    let activity = previous?.activity;
    if (lastTool) {
      activity ??= [];
      const status = state === "active" ? summary : undefined;
      if (activity.at(-1)?.label !== lastTool) activity.push({ label: lastTool, status });
      else if (status) activity[activity.length - 1] = { label: lastTool, status };
    }
    byId.set(reportKey, {
      id, state, index, runId,
      toolCallId: argText(task.tool_use_id) ?? previous?.toolCallId,
      type: argText(task.task_type) ?? previous?.type,
      backgrounded: typeof task.is_backgrounded === "boolean" ? task.is_backgrounded : previous?.backgrounded,
      model: reportedModel(task) ?? previous?.model,
      description: argText(task.description) ?? previous?.description,
      summary: summary ?? previous?.summary,
      activity,
      endedAtMs: state === "active" ? undefined : parseTimestampMs(row.ts),
    });
  }
  const byToolCall = new Map<string, ClaudeTaskReport>();
  const byTaskId = new Map<string, ClaudeTaskReport[]>();
  const ambiguousCalls = new Set<string>();
  for (const report of byId.values()) {
    const reports = byTaskId.get(report.id) ?? [];
    reports.push(report);
    byTaskId.set(report.id, reports);
    if (!report.toolCallId) continue;
    if (byToolCall.has(report.toolCallId)) ambiguousCalls.add(report.toolCallId);
    else byToolCall.set(report.toolCallId, report);
  }
  for (const call of ambiguousCalls) byToolCall.delete(call);
  const indexed = { byId, byToolCall, byTaskId };
  claudeReports.set(messages, indexed);
  return indexed;
}
