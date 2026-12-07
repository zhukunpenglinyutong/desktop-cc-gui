import { AGENT_STATUS_ROLE, type Message, type TodoItem, type TodosPayload } from "@/lib/ipc";

export type AgentTaskStepState = "active" | "complete";

export interface AgentTaskStep {
  /** Stable identity across renders (steps only append within a run). */
  key: string;
  label: string;
  state: AgentTaskStepState;
  /** Subagent type / role, e.g. "code-reviewer", "planner" */
  subagentType?: string;
  /** Detailed description or prompt preview */
  detail?: string;
  /** The subagent's final report, when the host can confidently attribute
   *  one to this specific agent (a per-job result field, or a single-agent
   *  dispatch's own tool result). Absent when a batch's shared result can't
   *  be split per agent, or the agent hasn't reported one yet. */
  result?: string;
  /** The current turn names this agent but no row reports its state. Display
   *  may infer "complete" from the turn's shape; a status refresh must keep
   *  asking, or a late background delivery would never settle it. */
  pending?: boolean;
  /** Dispatch timestamp (ms) when available from message.ts. */
  startedAtMs?: number;
  /** Completion timestamp (ms) when available from tool result/follow-up row. */
  endedAtMs?: number;
  /** Message seq of the main-conversation tool call that spawned this step. */
  sourceSeq?: number;
  nativeTaskId?: string;
  activity?: { label: string; status?: string }[];
}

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
  if (SHELLS.test(commandHead(head).name)) return false;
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

/** Extract descriptive label, role type, and detail from tool call payload. */
export function extractSubagentTaskInfo(message: Message): {
  label: string;
  subagentType?: string;
  detail?: string;
} {
  const args = (message.args && typeof message.args === "object" ? message.args : {}) as Record<string, unknown>;

  const subagentType =
    typeof args.subagent_type === "string" && args.subagent_type.trim()
      ? args.subagent_type.trim()
      : typeof args.type === "string" && args.type.trim()
        ? args.type.trim()
        : undefined;

  const descCandidates = [
    args.description,
    args.subject,
    args.activeForm,
    args.title,
    args.task,
    args.prompt,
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

  let detail: string | undefined;
  if (typeof args.prompt === "string" && args.prompt.trim() && args.prompt.trim() !== description) {
    detail = args.prompt.trim();
  } else if (typeof args.description === "string" && args.description.trim() && args.description.trim() !== description) {
    detail = args.description.trim();
  }

  return { label, subagentType, detail };
}

export type SubagentRef = {
  id: string;
  label?: string;
  agent?: string;
  detail?: string;
};

const argText = (value: unknown) =>
  typeof value === "string" && value.trim() ? value.trim() : undefined;

/** Tool args reach the panel as the harness wrote them, and some runs encode
 *  an array as its JSON text; a non-array, non-parsing value names nobody. */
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
function dispatchRefsByIndex(args: unknown): (SubagentRef | undefined)[] {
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
function dispatchIdsFromProgress(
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
function waitIdsFromArgs(args: unknown): string[] {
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
function resolveDispatch(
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
    case "aborted":
    case "canceled":
    case "cancelled":
    case "complete":
    case "completed":
    case "done":
    case "error":
    case "errored":
    case "failed":
    case "finished":
    case "idle":
    case "killed":
    case "parked":
    case "stopped":
    case "succeeded":
    case "success":
    case "timed_out":
    case "timeout":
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
function jobStatesFromResult(result: unknown): ReadonlyMap<string, AgentTaskStepState> {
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

/** A readable result string off a result-shaped object: common field names
 *  across the engines' delegation protocols. */
function resultTextFromRow(row: Record<string, unknown>): string | undefined {
  for (const key of ["result", "output", "summary", "report", "message"]) {
    const value = row[key];
    if (typeof value === "string" && value.trim()) return value.trim();
  }
  return undefined;
}

function reportedActivity(value: unknown): AgentTaskStep["activity"] {
  if (!value || typeof value !== "object") return undefined;
  const source = value as { steps?: unknown; details?: { steps?: unknown } };
  const steps = source.steps ?? source.details?.steps;
  if (!Array.isArray(steps)) return undefined;
  const activity = steps.flatMap((step) => {
    if (typeof step === "string" && step.trim()) return [{ label: step.trim() }];
    if (!step || typeof step !== "object") return [];
    const label = argText(step.title) ?? argText(step.label) ?? argText(step.name);
    return label ? [{ label, status: argText(step.status) }] : [];
  });
  return activity.length ? activity : undefined;
}

/** Per-job final reports from `details.jobs` / `details.peers` /
 *  `details.progress` \u2014 the same buckets `jobStatesFromResult` reads
 *  states from, kept as a separate map so this purely-additive read never
 *  changes the existing state fold's behavior or its cache. */
function jobResultsFromResult(result: unknown): ReadonlyMap<string, string> {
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

/** The result of a tool call itself, when readable as text \u2014 used as the
 *  fallback report for a solo step or a single-agent dispatch (no per-job
 *  result bucket to split by agent). */
function topLevelResultText(result: unknown): string | undefined {
  if (typeof result === "string" && result.trim()) return result.trim();
  if (result && typeof result === "object") return resultTextFromRow(result as Record<string, unknown>);
  return undefined;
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
function toolHead(text: string): string | undefined {
  const head = text.split("·")[0].trim().split(/[\s/\\]+/)[0];
  if (!head || head.length > 24) return undefined;
  return head.toLowerCase() === "hub" ? undefined : head;
}

/** Edit-class tool labels (write/edit/patch families) — the file
 * modification surface. Mirrors the edit branch of ProcessDisclosure's
 * toolTypeKey. */
export function isEditToolLabel(text: string): boolean {
  const head = text.split("·")[0].trim().toLowerCase();
  const first = head.split(/[\s/\\]+/)[0].replace(/-/g, "_");
  return [
    "write",
    "edit",
    "write_file",
    "edit_file",
    "apply_patch",
    "applypatch",
    "patch",
    "notebook_edit",
    "multiedit",
    "multi_edit",
  ].includes(first);
}

type ClaudeTaskReport = {
  id: string;
  state: BackgroundTaskState;
  toolCallId?: string;
  type?: string;
  description?: string;
  summary?: string;
  step?: string;
  endedAtMs?: number;
};

const claudeReports = new WeakMap<Message[], Map<string, ClaudeTaskReport>>();
function claudeTaskReports(messages: Message[]) {
  const cached = claudeReports.get(messages);
  if (cached) return cached;
  const reports = new Map<string, ClaudeTaskReport>();
  for (const { row } of runRowsOf(messages).signals) {
    if (row.role !== AGENT_STATUS_ROLE || !row.result || typeof row.result !== "object") continue;
    const data = (row.result as Record<string, unknown>).claudeTask;
    if (!data || typeof data !== "object") continue;
    const task = data as Record<string, unknown>;
    const id = argText(task.id);
    if (!id) continue;
    const previous = reports.get(id);
    const state = task.status === "failed" ? "failed" : agentState(task.status) ?? previous?.state ?? "active";
    reports.set(id, {
      id, state,
      toolCallId: argText(task.tool_use_id) ?? previous?.toolCallId,
      type: argText(task.task_type) ?? previous?.type,
      description: argText(task.description) ?? previous?.description,
      summary: argText(task.summary) ?? previous?.summary,
      step: argText(task.last_tool_name) ?? previous?.step,
      endedAtMs: state === "active" ? undefined : parseTimestampMs(row.ts),
    });
  }
  claudeReports.set(messages, reports);
  return reports;
}

type IndexedRow = { row: Message; index: number };
interface RunRows {
  turnStart: number;
  tools: IndexedRow[];
  signals: IndexedRow[];
  edits: Message[];
}
const runRowsCache = new WeakMap<Message[], RunRows>();

function runRowsOf(messages: Message[]): RunRows {
  const cached = runRowsCache.get(messages);
  if (cached) return cached;
  const index: RunRows = { turnStart: 0, tools: [], signals: [], edits: [] };
  for (let i = 0; i < messages.length; i++) {
    const row = messages[i];
    if (row.role === "user") index.turnStart = i + 1;
    if (row.role === "tool") {
      const entry = { row, index: i };
      index.tools.push(entry);
      index.signals.push(entry);
      if (row.path && isEditToolLabel(row.text) && !/^[a-z][a-z0-9+.-]*:\/\//i.test(row.path)) {
        index.edits.push(row);
      }
    } else if (row.role === AGENT_STATUS_ROLE || row.result != null) {
      index.signals.push({ row, index: i });
    }
  }
  runRowsCache.set(messages, index);
  return index;
}

export function editToolRows(messages: Message[]): readonly Message[] {
  return runRowsOf(messages).edits;
}

/** Per-message inputs of the fold. A message's args/result never change in
 *  place (patches replace the row) and the fold re-runs on every stream
 *  flush, so each row's JSON work is done once per row identity. */
interface ToolRowFacts {
  refs?: (SubagentRef | undefined)[];
  waitIds?: string[];
  argsKey?: string;
  jobStates?: ReadonlyMap<string, AgentTaskStepState>;
  jobResults?: ReadonlyMap<string, string>;
  roster?: boolean;
  progress?: Map<SubagentRef, string>;
  mainTool?: ReturnType<typeof classifyMainTool>;
  controlTool?: boolean;
  backgroundCommand?: boolean;
}
const toolRowFacts = new WeakMap<Message, ToolRowFacts>();
function factsOf(message: Message): ToolRowFacts {
  let facts = toolRowFacts.get(message);
  if (!facts) {
    facts = {};
    toolRowFacts.set(message, facts);
  }
  return facts;
}

/** Whether two message arrays feed the summary folds identically. Assistant
 *  and thinking text grows on every stream frame, while the folds read only
 *  row kinds, tool payloads and hidden status rows — re-running them for a
 *  text delta re-reads the whole session for no change. */
export function sameSummaryHistory(a: Message[], b: Message[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < b.length; i++) {
    if (a[i] === b[i]) continue;
    const left = a[i];
    const right = b[i];
    if (left.seq !== right.seq || left.role !== right.role || left.ts !== right.ts) return false;
    // Only tool rows and hidden status rows carry fold inputs (args, result,
    // todos, toolCallId). A growing answer or thinking row changes nothing.
    if (right.role === "tool" || right.role === AGENT_STATUS_ROLE || left.result !== right.result) return false;
    if (right.role === "assistant" && Boolean(left.text.trimStart()) !== Boolean(right.text.trimStart())) return false;
  }
  return true;
}

/**
 * Fold subagent tool rows across the session into panel steps.
 * Steps in prior turns are settled/complete; current-turn steps stay active
 * while streaming until tool result returns or subsequent assistant response arrives.
 *
 * A call is counted by the subagents it names, not by the call itself: one
 * `task` can dispatch four agents ("Spawned 4 background agents") and one
 * `hub` wait can cover them again, so a per-call count showed 2 where four
 * were running. Ids name the subagent, so a later wait on them adds nothing.
 */
export function deriveAgentTaskSteps(
  messages: Message[],
  streaming: boolean,
  engine: string,
): AgentTaskStep[] {
  const { turnStart, tools, signals } = runRowsOf(messages);
  const blockingSpawn = engine === "claude";
  // A Codex sub-agent lives on the app-server of its turn, which the host
  // tears down when the turn ends: a state still "running" after that is the
  // last report before the teardown, not a live agent.
  const turnScopedAgents = engine === "codex";

  // Pass 1 — one state per allocated agent. Dispatch progress supplies the
  // identity; later tool and hidden snapshots advance that identity's state.
  // `observed` holds the ids a row explicitly reported a state for; the
  // initial "spawned in this turn" fallback is an inference and must not
  // outrank a later reply's completion inference.
  const states = new Map<string, AgentTaskStepState>();
  const activeIds = new Set<string>();
  const observed = new Set<string>();
  const setAgentState = (id: string, state: AgentTaskStepState) => {
    states.set(id, state);
    if (state === "active") activeIds.add(id);
    else activeIds.delete(id);
  };
  // Per-agent final reports, populated from the same job snapshots `states`
  // reads from — purely additive, never influences settlement.
  const results = new Map<string, string>();
  const reportedSteps = new Map<string, AgentTaskStep["activity"]>();
  // Every `tasks[]` entry, by the name its dispatch asked for: the only place
  // an agent's kind and assignment are stated.
  const dispatched = new Map<string, SubagentRef>();
  // Ids a `hub` call names on its own, gathered before any remap decision: a
  // wait naming both "PluginReview" and "PluginReview-2" is two live agents
  // (an original and its re-spawn), not one agent under two names.
  const waitNamed = new Set<string>();
  // Bind aliases to this dispatch entry, not its requested name: two calls
  // can request the same name and receive different allocated agent ids.
  const runtimeIds = new Map<SubagentRef, string>();
  const runtimeDispatches = new Map<string, SubagentRef>();
  const refsByMessage = new Map<Message, SubagentRef[]>();
  const dispatchesByMessage = new Map<Message, (SubagentRef | undefined)[]>();
  const dispatchesByCall = new Map<string, (SubagentRef | undefined)[] | null>();
  // History rows carry no `toolCallId`; a hidden dispatch result re-read from
  // the transcript binds by its own `tasks[]` arguments instead. Distinct
  // dispatches pass different assignments, so only an exact argument match
  // qualifies, and a repeated argument is ambiguous.
  const dispatchArgs = new Map<string, number>();
  const dispatchesByArgs = new Map<string, (SubagentRef | undefined)[] | null>();
  const dispatchNames = new Set<string>();
  const repeatedNames = new Set<string>();
  let canDelegate = false;
  for (const { row: message } of tools) {
    const facts = factsOf(message);
    const refs = (facts.refs ??= dispatchRefsByIndex(message.args));
    const waitIds = (facts.waitIds ??= waitIdsFromArgs(message.args));
    for (const id of waitIds) waitNamed.add(id);
    const hasDispatch = refs.some((ref) => ref !== undefined);
    if (hasDispatch || waitIds.length || isSubagentToolLabel(message.text)) canDelegate = true;
    if (!hasDispatch) continue;
    dispatchesByMessage.set(message, refs);
    for (const ref of refs) {
      if (!ref) continue;
      if (dispatchNames.has(ref.id)) repeatedNames.add(ref.id);
      dispatchNames.add(ref.id);
    }
    const callId = argText(message.toolCallId);
    if (callId) {
      dispatchesByCall.set(callId, dispatchesByCall.has(callId) ? null : refs);
      continue;
    }
    // A transcript re-read drops the call id from both the dispatch and its
    // result, so only such rows may bind by arguments: a live hidden row that
    // lost its id is a different call, even when the arguments coincide.
    const args = (facts.argsKey ??= JSON.stringify(message.args ?? null));
    dispatchArgs.set(args, (dispatchArgs.get(args) ?? 0) + 1);
    dispatchesByArgs.set(args, refs);
  }
  // A fresh dispatch of a name after its recorded terminal state starts a new
  // run; the previous generation's step must keep its own verdict.
  if (!canDelegate) return [];
  const lastRestart = new Map<string, number>();
  for (const { row: message, index: i } of signals) {
    // A dispatch that has not run yet, appearing after a recorded terminal
    // state for the same name, is a new run: the previous completion says
    // nothing about it. A fetched copy of an already-ended dispatch carries
    // its result and must not reset the state it re-reads.
    if (message.role === "tool" && message.result == null) {
      for (const ref of dispatchesByMessage.get(message) ?? []) {
        if (!ref || states.get(ref.id) !== "complete" || !observed.has(ref.id)) continue;
        states.delete(ref.id);
        observed.delete(ref.id);
        lastRestart.set(ref.id, i);
        const alias = runtimeIds.get(ref);
        if (alias) lastRestart.set(alias, i);
      }
    }
    const facts = factsOf(message);
    const snapshot = (facts.jobStates ??= jobStatesFromResult(message.result));
    const roster = (facts.roster ??= isCompleteJobsRoster(message));
    if (roster) {
      for (const id of activeIds) {
        if (!snapshot.has(id)) {
          setAgentState(id, "complete");
          observed.add(id);
        }
      }
    }
    for (const [id, state] of snapshot) {
      setAgentState(id, state);
      observed.add(id);
    }
    const resultSnapshot = (facts.jobResults ??= jobResultsFromResult(message.result));
    for (const [id, text] of resultSnapshot) results.set(id, text);
    const details = message.result && typeof message.result === "object"
      ? (message.result as { details?: Record<string, unknown> }).details : undefined;
    for (const bucket of [details?.jobs, details?.peers, details?.progress]) {
      if (!Array.isArray(bucket)) continue;
      for (const report of bucket) {
        if (!report || typeof report !== "object") continue;
        const id = argText(report.id) ?? argText(report.agentId) ?? argText(report.jobId);
        const steps = reportedActivity(report);
        if (id && steps) reportedSteps.set(id, steps);
      }
    }
    if (message.role === AGENT_STATUS_ROLE) {
      // Refreshes can carry a tool result as a hidden row with a new seq.
      // Bind it to its own dispatch by call id, or — for history rows that
      // have none — by the dispatch arguments it carries.
      const callId = argText(message.toolCallId);
      const args = (factsOf(message).argsKey ??= JSON.stringify(message.args ?? null));
      const refs = callId
        ? dispatchesByCall.get(callId)
        : dispatchArgs.get(args) === 1 ? dispatchesByArgs.get(args) : undefined;
      if (refs) {
        for (const [ref, id] of dispatchIdsFromProgress(refs, message.result)) {
          runtimeIds.set(ref, id);
          if (!runtimeDispatches.has(id)) runtimeDispatches.set(id, ref);
        }
      }
    }
    if (message.role !== "tool") continue;
    const toolFacts = facts;
    const dispatchRefs = dispatchesByMessage.get(message) ?? [];
    const waitIds = (toolFacts.waitIds ??= waitIdsFromArgs(message.args));
    if (!dispatchRefs.length && !waitIds.length) continue;
    const refs = dispatchRefs.filter((ref): ref is SubagentRef => ref !== undefined);
    for (const [ref, id] of (toolFacts.progress ??= dispatchIdsFromProgress(dispatchRefs, message.result))) {
      runtimeIds.set(ref, id);
    }
    for (const ref of refs) {
      if (!dispatched.has(ref.id)) dispatched.set(ref.id, ref);
      const id = runtimeIds.get(ref) ?? ref.id;
      if (!runtimeDispatches.has(id)) runtimeDispatches.set(id, ref);
    }
    for (const id of waitIds) refs.push({ id });
    refsByMessage.set(message, refs);
    if (i >= turnStart) {
      for (const ref of refs) {
        const id = runtimeIds.get(ref) ?? ref.id;
        if (!states.has(id)) setAgentState(id, "active");
      }
    }
    // Old transcripts have no progress identity. Preserve their wait-based
    // suffix inference, but never override an id confirmed by the dispatch.
    for (const id of waitIds) {
      if (dispatched.has(id) || runtimeDispatches.has(id)) continue;
      const base = id.replace(/-\d+$/, "");
      const source = dispatched.get(base);
      if (base === id || !source || repeatedNames.has(base) || waitNamed.has(base) || runtimeIds.has(source)) continue;
      runtimeIds.set(source, id);
      runtimeDispatches.set(id, source);
    }
  }

  // A runtime id allocated before the restart belongs to the previous run:
  // carry the boundary over so its step still reads the old verdict.
  for (const [ref, id] of runtimeIds) {
    const at = lastRestart.get(ref.id);
    if (at !== undefined) lastRestart.set(id, at);
  }

  // Pass 2 — display order: one step per agent, first naming wins.
  const steps: AgentTaskStep[] = [];
  const seen = new Set<string>();
  // The settle checks only ever look forward. Index the next reply/boundary row
  // once so a long session stays linear instead of O(tool rows × messages).
  const nextSettleRow = new Int32Array(messages.length + 1).fill(-1);
  const nextAssistantRow = new Int32Array(messages.length + 1).fill(-1);
  let settleAt = -1;
  let assistantAt = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    nextSettleRow[i] = settleAt;
    nextAssistantRow[i] = assistantAt;
    const role = messages[i].role;
    if (role === "assistant") assistantAt = i;
    if (role === "assistant" || role === "thinking") settleAt = i;
  }

  for (const { row: message, index: i } of tools) {
    // Naming ids is itself proof of delegation (`hub` waits carry a generic
    // "hub ·…" label the name heuristic cannot classify).
    const refs = refsByMessage.get(message) ?? [];
    const declaresTaskList =
      !!message.args &&
      typeof message.args === "object" &&
      Object.prototype.hasOwnProperty.call(message.args, "tasks");
    if (refs.length === 0 && (declaresTaskList || !isSubagentToolLabel(message.text))) continue;

    const isCurrentTurn = i >= turnStart;
    let settled = !isCurrentTurn || !streaming;

    if (!settled) {
      if (message.result !== undefined && message.result !== null) {
        settled = true;
      } else {
        settled = blockingSpawn ? i + 1 < messages.length : nextSettleRow[i] !== -1;
      }
    }
    const hasLaterAssistant = nextAssistantRow[i] !== -1;
    const settledTurn = !streaming && (!isCurrentTurn || hasLaterAssistant);

    const info = extractSubagentTaskInfo(message);
    const state = settled ? "complete" : "active";
    const startedAtMs = parseTimestampMs(message.ts);
    const nextRowTs = nextSettleRow[i] !== -1 ? parseTimestampMs(messages[nextSettleRow[i]].ts) : undefined;
    if (refs.length === 0) {
      const soloState = settledTurn ? "complete" : state;
      steps.push({
        key: String(message.seq),
        label: info.label,
        state: soloState,
        sourceSeq: message.seq,
        activity: reportedActivity(message.result),
        subagentType: info.subagentType,
        detail: info.detail,
        // 单独一次工具调用本身就是这个“子智能体”，它自己的 result 就是
        // 最终汇报——没有批量派发那种拆不清是谁的结果的问题。
        result: message.result !== undefined ? topLevelResultText(message.result) : undefined,
        ...(startedAtMs !== undefined ? { startedAtMs } : {}),
        ...(soloState === "complete" && nextRowTs !== undefined ? { endedAtMs: nextRowTs } : {}),
      });
      continue;
    }
    const dispatchCount = refs.length - (factsOf(message).waitIds?.length ?? 0);
    for (const [index, ref] of refs.entries()) {
      const runtimeId = runtimeIds.get(ref) ?? ref.id;
      // A re-dispatch of the same name starts a second run: let its own step
      // through, while the previous one keeps the verdict it ended with.
      const restartAt = lastRestart.get(runtimeId) ?? lastRestart.get(ref.id);
      if (restartAt === i) seen.delete(runtimeId);
      if (seen.has(runtimeId)) continue;
      seen.add(runtimeId);
      const source = runtimeDispatches.get(runtimeId) ?? resolveDispatch(ref.id, dispatched);
      const previousRun = restartAt !== undefined && i < restartAt;
      const reportedState = previousRun
        ? "complete"
        : observed.has(runtimeId)
          ? states.get(runtimeId)
          // A dispatch with no later reply may still be running after its turn
          // settles; only that fallback outranks the settle inference.
          : !hasLaterAssistant && states.get(runtimeId) === "active" ? "active" : undefined;
      const finalState = turnScopedAgents && (!isCurrentTurn || !streaming)
        ? "complete"
        : reportedState ?? state;
      const pending = !previousRun && isCurrentTurn && !observed.has(runtimeId);
      steps.push({
        // The engine can allocate a new name after the chip is selected.
        // Keep its dispatch position as the identity across that update.
        key: index < dispatchCount ? `${message.seq}:dispatch:${index}` : `${message.seq}:wait:${ref.id}`,
        label: ref.label && ref.label !== ref.id ? ref.label : runtimeId,
        state: finalState,
        sourceSeq: message.seq,
        activity: previousRun ? undefined : reportedSteps.get(runtimeId),
        ...(pending ? { pending } : {}),
        subagentType: ref.agent ?? source?.agent ?? info.subagentType ?? toolHead(message.text),
        detail: ref.detail ?? source?.detail ?? info.detail,
        // 优先用按 job id 拆分出来的结果（hub wait/roster 场景，能精确对应
        // 到某一个子智能体）；批量派发里拆不开时，只有只派了一个 agent 的批次
        // 才退回用派发工具自己的 result 兜底，避免把一整批的共享结果
        // 错挂到某一个 agent 名下。
        result: results.get(runtimeId) ?? (refs.length === 1 ? topLevelResultText(message.result) : undefined),
        ...(startedAtMs !== undefined ? { startedAtMs } : {}),
        ...(finalState === "complete" && nextRowTs !== undefined ? { endedAtMs: nextRowTs } : {}),
      });
    }
  }
  return steps;
}

/**
 * Unique files touched by edit-class tools across the whole loaded session,
 * in first-edit order — the reference app's contract: the 已编辑 pill is
 * session-scoped (survives turn boundaries and history reopen), not
 * turn-scoped. Paths come from the tool start's path arg, so only edits
 * with a real file target count.
 */
export function deriveEditedFiles(messages: Message[]): string[] {
  return [...new Set(editToolRows(messages).map((message) => message.path!))];
}

/**
 * Fold todo tool payloads across the whole loaded session into the current
 * list. Two wire semantics: `replace` snapshots swap the list outright
 * (TodoWrite-style full rewrites, init/clear ops); otherwise the payload is
 * a patch matched by id or content (start/done/block/unblock), and "dropped"
 * removes the item. Session-scoped like the edited-files pill.
 */
function parseTodoFromResult(result: unknown): TodosPayload | null {
  if (!result) return null;
  let parsed = result;
  if (typeof result === "string") {
    // Only the phases envelope is JSON text. Shell output and file bodies —
    // the overwhelming majority of tool results — would otherwise pay a
    // throwing JSON.parse (stack capture included) on every fold, which is
    // what made a long session's status strip cost ~150ms per stream flush.
    if (!result.includes('"phases"')) return null;
    try {
      parsed = JSON.parse(result);
    } catch {
      return null;
    }
  }
  if (!parsed || typeof parsed !== "object") return null;
  const record = parsed as Record<string, unknown>;
  const details = record.details && typeof record.details === "object"
    ? record.details as Record<string, unknown>
    : record;
  const phases = details.phases;
  if (!Array.isArray(phases)) return null;
  const items: TodoItem[] = [];
  for (const phase of phases) {
    if (!phase || typeof phase !== "object") continue;
    const phaseName = typeof (phase as Record<string, unknown>).name === "string"
      ? ((phase as Record<string, unknown>).name as string).trim()
      : typeof (phase as Record<string, unknown>).phase === "string"
        ? ((phase as Record<string, unknown>).phase as string).trim()
        : undefined;
    const tasks = (phase as Record<string, unknown>).tasks;
    if (!Array.isArray(tasks)) continue;
    for (const task of tasks) {
      if (!task || typeof task !== "object") continue;
      const t = task as Record<string, unknown>;
      const content = typeof t.content === "string" ? t.content.trim() : "";
      if (!content) continue;
      const rawStatus = typeof t.status === "string" ? t.status.trim().toLowerCase() : "";
      let status: TodoItem["status"] = "pending";
      if (rawStatus === "completed" || rawStatus === "complete" || rawStatus === "done") {
        status = "complete";
      } else if (rawStatus === "in_progress" || rawStatus === "active" || rawStatus === "running") {
        status = "active";
      } else if (rawStatus === "blocked") {
        status = "blocked";
      } else if (rawStatus === "abandoned" || rawStatus === "dropped") {
        status = "dropped";
      }
      const reason = typeof t.blocker === "string" ? t.blocker.trim() : typeof t.reason === "string" ? t.reason.trim() : undefined;
      const detail = typeof t.detail === "string" ? t.detail.trim() : typeof t.description === "string" ? t.description.trim() : undefined;
      items.push({
        content,
        status,
        phase: phaseName || (typeof t.phase === "string" ? t.phase.trim() : undefined),
        reason: reason || undefined,
        detail: detail || undefined,
      });
    }
  }
  if (items.length === 0) return null;
  return { items, replace: true };
}

/** A message's result never changes in place — the store replaces the row
 *  when it patches — so the parse is cached per message identity. The fold
 *  itself runs on every stream flush over the whole session. */
const todoPayloadCache = new WeakMap<Message, TodosPayload | null>();
function todoPayloadOf(message: Message): TodosPayload | null {
  if (message.role !== "tool" && message.role !== AGENT_STATUS_ROLE) return null;
  const cached = todoPayloadCache.get(message);
  if (cached !== undefined) return cached;
  const payload = parseTodoFromResult(message.result) ?? message.todos ?? null;
  todoPayloadCache.set(message, payload);
  return payload;
}

export function deriveTodoList(messages: Message[]): TodoItem[] {
  let items: TodoItem[] = [];
  const { tools, signals } = runRowsOf(messages);

  // Map taskId -> original task subject for Claude Code TaskCreate/TaskUpdate tracking
  const taskIdToContent = new Map<string, string>();
  for (const { row: message } of tools) {
    const toolName = message.text.toLowerCase();
    if (toolName.includes("taskcreate") || toolName.includes("task_create")) {
      const args = (message.args && typeof message.args === "object" ? message.args : {}) as Record<string, unknown>;
      const subject = typeof args.subject === "string" ? args.subject.trim() : "";
      if (subject && typeof message.result === "string") {
        const match = message.result.match(/Task\s*#?(\w+)/i);
        if (match) {
          taskIdToContent.set(match[1], subject);
        }
      }
    }
  }

  const lastSnapshot = signals.findLastIndex(({ row }) => todoPayloadOf(row)?.replace);
  for (let i = Math.max(0, lastSnapshot); i < signals.length; i++) {
    const payload = todoPayloadOf(signals[i].row);
    if (!payload) continue;
    if (payload.replace) {
      items = payload.items
        .filter((item) => item.status !== "dropped")
        .map((item) => ({ ...item, status: item.status ?? "pending" }));
      continue;
    }
    for (const patch of payload.items) {
      // Content is the fallback key for id-less items only: two tasks that
      // share a subject but carry different ids are two tasks.
      const mayBe = (item: TodoItem) => !patch.id || !item.id || item.id === patch.id;
      let idx = -1;
      if (patch.id) {
        idx = items.findIndex((item) => item.id === patch.id);
        if (idx < 0 && taskIdToContent.has(patch.id)) {
          const mappedContent = taskIdToContent.get(patch.id);
          idx = items.findIndex((item) => item.content === mappedContent && mayBe(item));
        }
      }
      if (idx < 0 && patch.content) {
        idx = items.findIndex((item) => item.content === patch.content && mayBe(item));
      }

      if (patch.status === "dropped") {
        if (idx >= 0) items = items.filter((_, j) => j !== idx);
        continue;
      }
      if (idx >= 0) {
        const existing = items[idx];
        items[idx] = {
          ...existing,
          ...patch,
          status: patch.status ?? existing.status,
          content: patch.content ? patch.content : existing.content,
          phase: patch.phase ?? existing.phase,
          reason: patch.reason ?? existing.reason,
          detail: patch.detail ?? existing.detail,
        };
      } else if (patch.content) {
        items.push({ ...patch, status: patch.status ?? "pending" });
      }
    }
  }
  return items;
}

export function parseTimestampMs(ts: string | null | undefined): number | undefined {
  if (!ts) return undefined;
  const parsed = Date.parse(ts);
  return Number.isFinite(parsed) ? parsed : undefined;
}

export type BackgroundTaskState = "active" | "complete" | "failed";

export interface BackgroundTaskItem {
  key: string;
  taskId?: string;
  nativeTaskId?: string;
  toolCallId?: string;
  label?: string;
  operation: CommandTaskLabel;
  command?: string;
  taskType: string;
  state: BackgroundTaskState;
  isPersistent: boolean;
  output?: string;
  stderr?: string;
  startedAtMs?: number;
  endedAtMs?: number;
  seq: number;
}

function isBackgroundCommandTool(message: Message): boolean {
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

function commandOutput(value: unknown): { output?: string; stderr?: string } {
  const result = value && typeof value === "object" ? value as Record<string, unknown> : {};
  const nested = result.details && typeof result.details === "object" ? result.details as Record<string, unknown> : {};
  return {
    output: argText(result.stdout) ?? argText(nested.stdout) ?? argText(result.aggregatedOutput) ??
      argText(nested.output) ?? topLevelResultText(value),
    stderr: argText(result.stderr) ?? argText(nested.stderr),
  };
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

function resultIndicatesFailure(result: unknown): boolean {
  if (!result || typeof result !== "object") return false;
  const rec = result as Record<string, unknown>;
  if (rec.isError === true || rec.is_error === true || rec.error === true) return true;
  if (typeof rec.exitCode === "number" && rec.exitCode !== 0) return true;
  if (typeof rec.exit_code === "number" && rec.exit_code !== 0) return true;
  const status = typeof rec.status === "string" ? rec.status.toLowerCase() : "";
  return status === "error" || status === "failed" || status === "errored";
}

/**
 * Derive background tasks (e.g. `run_in_background` shell commands, daemons)
 * across the loaded session, tracking lifecycle updates from TaskOutput / TaskStop.
 */
export function deriveBackgroundTasks(messages: Message[], streaming: boolean): BackgroundTaskItem[] {
  const tasks: BackgroundTaskItem[] = [];
  const byTaskId = new Map<string, BackgroundTaskItem>();
  const { turnStart, tools } = runRowsOf(messages);

  for (const { row: message, index: i } of tools) {
    const args = message.args && typeof message.args === "object" ? (message.args as Record<string, unknown>) : {};
    const head = message.text.split("·")[0].trim().toLowerCase().replace(/-/g, "_");

    // TaskStop / kill_shell settles a tracked background task.
    if (head === "taskstop" || head === "task_stop" || head === "kill_shell" || head === "stop_background") {
      const targetId = argText(args.task_id) ?? argText(args.taskId) ?? argText(args.shell_id) ?? argText(args.id);
      if (targetId && byTaskId.has(targetId) && message.result != null && !resultIndicatesFailure(message.result)) {
        const target = byTaskId.get(targetId)!;
        target.state = "complete";
        target.endedAtMs = parseTimestampMs(message.ts) ?? target.endedAtMs;
      }
      continue;
    }

    // TaskOutput can update state/output of a tracked background task.
    if (head === "taskoutput" || head === "task_output" || head === "bash_output") {
      const targetId = argText(args.task_id) ?? argText(args.taskId) ?? argText(args.bash_id) ?? argText(args.id);
      if (targetId && byTaskId.has(targetId)) {
        const target = byTaskId.get(targetId)!;
        const { output, stderr } = commandOutput(message.result);
        if (output !== undefined) target.output = output;
        if (stderr !== undefined) target.stderr = stderr;
        const resObj = message.result && typeof message.result === "object" ? (message.result as Record<string, unknown>) : null;
        const explicitState = resObj ? agentState(resObj.status) : undefined;
        if (resultIndicatesFailure(message.result)) {
          target.state = "failed";
          target.endedAtMs = parseTimestampMs(message.ts) ?? target.endedAtMs;
        } else if (explicitState === "complete" || (!explicitState && message.result !== undefined && !resultIndicatesBackgroundRunning(message.result) && args.block !== false)) {
          target.state = "complete";
          target.endedAtMs = parseTimestampMs(message.ts) ?? target.endedAtMs;
        }
      }
      continue;
    }

    if (!(factsOf(message).backgroundCommand ??= isBackgroundCommandTool(message))) continue;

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
    const taskId = backgroundTaskIdFromMessage(message);
    const startedAtMs = parseTimestampMs(message.ts);
    const { output, stderr } = commandOutput(message.result);
    const isCurrentTurn = i >= turnStart;

    let state: BackgroundTaskState = "active";
    if (resultIndicatesFailure(message.result)) {
      state = "failed";
    } else if (message.result != null) {
      const result = typeof message.result === "object" ? message.result as Record<string, unknown> : {};
      const reported = agentState(result.status);
      state = reported ?? (resultIndicatesBackgroundRunning(message.result) ? "active" : "complete");
    } else if (!isCurrentTurn || !streaming) {
      state = "complete";
    }
    const endedAtMs = state === "active" ? undefined : parseTimestampMs(messages[i + 1]?.ts) ?? startedAtMs;

    const item: BackgroundTaskItem = {
      key: `bg:${message.seq}`,
      taskId,
      toolCallId: message.toolCallId ?? undefined,
      label: label || undefined,
      operation,
      ...(command ? { command } : {}),
      taskType,
      state,
      isPersistent,
      ...(output ? { output } : {}),
      ...(stderr ? { stderr } : {}),
      startedAtMs,
      endedAtMs,
      seq: message.seq,
    };
    tasks.push(item);
    if (taskId) byTaskId.set(taskId, item);
  }

  if (claudeTaskReports(messages).size) {
    const byCall = new Map(tasks.map((task) => [task.toolCallId, task]));
    for (const report of claudeTaskReports(messages).values()) {
      const task = byTaskId.get(report.id) ?? (report.toolCallId ? byCall.get(report.toolCallId) : undefined);
      if (!task) continue;
      task.nativeTaskId = report.id;
      task.state = report.state;
      task.endedAtMs = report.endedAtMs;
    }
  }
  return tasks;
}

export type MainFlowStepKind = "read" | "edit" | "exec" | "dispatch" | "tool";
export type MainFlowStepState = "active" | "complete" | "failed";
type CommandTaskLabel = "readFiles" | "searchCode" | "editCode" | "runTests" | "buildCheck" | "queryStatus" | "runCommand";
type MainFlowStepLabel = CommandTaskLabel | "callTool" | "dispatchAgents";

export interface MainFlowStep {
  key: string;
  kind: MainFlowStepKind;
  label: MainFlowStepLabel;
  title?: string;
  tool: string;
  target?: string;
  editPath?: string;
  detail?: string;
  result?: string;
  state: MainFlowStepState;
  startedAtMs?: number;
  endedAtMs?: number;
  seq: number;
}

export interface PhaseGroup {
  key: string;
  kind: MainFlowStepKind | "mixed";
  label: MainFlowStepLabel | "researchCode" | "moreActions";
  title?: string;
  steps: MainFlowStep[];
  state: MainFlowStepState;
  startedAtMs?: number;
  endedAtMs?: number;
}

const turnWindows = new WeakMap<Message[], Message[]>();
export function currentTurnMessages(messages: Message[]): Message[] {
  const cached = turnWindows.get(messages);
  if (cached) return cached;
  const { turnStart } = runRowsOf(messages);
  const turn = turnStart === 0 ? messages : messages.slice(turnStart - 1);
  turnWindows.set(messages, turn);
  return turn;
}

export function groupMainPhases(steps: readonly MainFlowStep[]): PhaseGroup[] {
  const groups: PhaseGroup[] = [];
  for (const step of steps) {
    const previous = groups.at(-1);
    if (previous?.kind === step.kind && (step.kind === "read" || step.kind === "edit" || step.kind === "dispatch")) {
      previous.steps.push(step);
      if (step.kind === "read") previous.label = "researchCode";
      previous.state = step.state;
      previous.endedAtMs = step.endedAtMs;
      previous.startedAtMs ??= step.startedAtMs;
      continue;
    }
    groups.push({
      key: step.key, kind: step.kind, label: step.label, title: step.title,
      steps: [step], state: step.state, startedAtMs: step.startedAtMs, endedAtMs: step.endedAtMs,
    });
  }
  if (groups.length <= 6) return groups;
  // Keep the most recent stages individually addressable. The older segment
  // still opens every action in execution order, including its failures.
  const earlier = groups.splice(0, groups.length - 5);
  const last = earlier.at(-1)!;
  groups.unshift({
    key: earlier[0].key, kind: "mixed", label: "moreActions",
    steps: earlier.flatMap((phase) => phase.steps),
    state: last.state, startedAtMs: earlier[0].startedAtMs, endedAtMs: last.endedAtMs,
  });
  return groups;
}

function commandArgument(value: unknown): string | undefined {
  if (typeof value === "string") return value;
  if (!value || typeof value !== "object") return;
  const args = value as Record<string, unknown>;
  const command = args.command ?? args.cmd ?? args.script;
  if (typeof command === "string") return command;
  if (Array.isArray(command) && command.every((part) => typeof part === "string")) {
    return command.map((part, index) => index === 0 && /\s/.test(part) ? `"${part}"` : part).join(" ");
  }
}

function commandHead(command: string) {
  const token = /^\s*(?:&\s+)?(?:"([^"]+)"|'([^']+)'|([^\s"']+))\s*/.exec(command);
  const executable = token?.[1] ?? token?.[2] ?? token?.[3] ?? "";
  return {
    name: executable.split(/[\\/]+/).at(-1)!.toLowerCase().replace(/\.exe$/, ""),
    rest: token ? command.slice(token[0].length) : "",
  };
}

const SHELLS = /^(?:powershell|pwsh|cmd|bash|sh|zsh|dash|ksh|fish)$/;
const COMMAND_TOOLS = /^(?:shell|shell_command|run_shell_command|exec|exec_command|run_command|terminal|command|command_execution)$/;

function unwrapShellCommand(command: string): ReturnType<typeof commandHead> {
  let { name, rest } = commandHead(command);
  for (let i = 0; i < 4 && SHELLS.test(name); i++) {
    const flag = /^(?:powershell|pwsh)$/.test(name)
      ? /(?:^|\s)-(?:command|c)\s+/i
      : name === "cmd" ? /(?:^|\s)\/[ck]\s+/i : /(?:^|\s)-[a-z]*c\s+/i;
    const payload = flag.exec(rest);
    if (!payload) return { name, rest: "" };
    const body = rest.slice(payload.index + payload[0].length).trim();
    const quote = body[0];
    ({ name, rest } = commandHead((quote === '"' || quote === "'") && body.endsWith(quote) ? body.slice(1, -1) : body));
  }
  return { name, rest };
}

/** Only recognized executables and verbs appear outside the inspector. */
function commandTitle(command: string): string | undefined {
  let { name, rest } = unwrapShellCommand(command);
  if (/^(?:pnpm|npm|npx|yarn|bun)$/.test(name)) {
    const verb = /^(?:run|exec|x)\s+/.exec(rest)?.[0];
    const next = commandHead(rest.slice(verb?.length ?? 0));
    if (/^(?:dev|watch|serve|start|preview|test|build|check)$/.test(next.name)) return next.name;
    ({ name, rest } = next);
  }
  const verb = /^(test|build|check|lint|clippy|dev|watch|serve|start|preview)(?:\s|$)/i.exec(rest)?.[1]?.toLowerCase();
  if (verb && /^(?:cargo|go|dotnet|tauri|next|vite|npm|pnpm|yarn|bun)$/.test(name)) return name + " " + verb;
  if (/^(?:pytest|vitest|jest|ctest|tsc|eslint|vite|storybook)$/.test(name)) return name;
}

function persistentCommand(command: string): boolean {
  const title = commandTitle(command);
  return title !== undefined && /(?:^| )(?:dev|watch|serve|preview|start|vite|storybook)$/.test(title);
}

export function shortTaskTitle(text: string): string {
  const title = text.split(/\r?\n/).find((line) => line.trim())?.trim().replace(/^#+\s*/, "") ?? "";
  const chars = Array.from(title);
  return chars.length > 42 ? chars.slice(0, 41).join("") + "…" : title;
}

function taskToolName(text: string): string {
  const value = text.split("·")[0].trim();
  return /^[\w./:-]{1,80}$/.test(value) && !/^(?:[A-Za-z]:|\/)/.test(value) ? value : "shell";
}

export function commandTaskLabel(command: string): CommandTaskLabel {
  const { name, rest } = unwrapShellCommand(command);
  if (/^(?:rg|grep|ag|fd|find|findstr|select-string)$/.test(name) || name === "git" && /^grep\b/i.test(rest)) {
    return "searchCode";
  }
  if (/^(?:cat|head|tail|type|ls|dir|get-content|get-childitem)$/.test(name) || name === "sed" && /^-n\b/.test(rest)) {
    return "readFiles";
  }
  if (/^(?:apply_patch|set-content|add-content|out-file)$/.test(name) || name === "sed" && /^-i\b/.test(rest)) {
    return "editCode";
  }
  if (/^(?:get-process|get-service|tasklist|whoami|ps)$/.test(name) || name === "git" && /^status\b/i.test(rest)) {
    return "queryStatus";
  }
  const task = /^(?:(?:run|exec|x)\s+)?([a-z][\w:-]*)\b/i.exec(rest)?.[1]?.toLowerCase() ?? "";
  if (/^(?:pytest|vitest|jest|playwright|ctest)$/.test(name) ||
      /^(?:pnpm|npm|npx|yarn|bun|cargo|go|dotnet|mvn|gradle|uv)$/.test(name) &&
      /^(?:test(?::[\w-]+)?|pytest|vitest|jest|ctest)$/.test(task)) {
    return "runTests";
  }
  if (/^(?:tsc|make|cmake|eslint)$/.test(name) ||
      /^(?:pnpm|npm|npx|yarn|bun|cargo|go|dotnet|mvn|gradle|vite)$/.test(name) &&
      /^(?:build(?::[\w-]+)?|check|typecheck|lint|verify|compile|clippy|tsc|eslint)$/.test(task)) {
    return "buildCheck";
  }
  return "runCommand";
}

function classifyMainTool(message: Message): Pick<MainFlowStep, "kind" | "label" | "detail" | "title"> {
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

  const classifyCommand = (value: string): ReturnType<typeof classifyMainTool> => {
    const label = commandTaskLabel(value);
    return {
      kind: label === "readFiles" || label === "searchCode" ? "read" : label === "editCode" ? "edit" : "exec",
      label, detail, title: commandTitle(value),
    };
  };
  if (shell) return classifyCommand(command ?? title);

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
    return classifyCommand(command);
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

/** Keep individual operations for the inspector. The canvas groups them into phases. */
export function deriveMainFlowSteps(messages: Message[], streaming: boolean): MainFlowStep[] {
  const { turnStart, tools } = runRowsOf(messages);
  const steps: MainFlowStep[] = [];
  for (const { row, index } of tools) {
    if (index < turnStart) continue;
    const facts = factsOf(row);
    if ((facts.backgroundCommand ??= isBackgroundCommandTool(row)) ||
        (facts.controlTool ??= isTodoOrControlTool(row))) continue;

    const dispatch = isSubagentToolLabel(row.text) ||
      (facts.refs ??= dispatchRefsByIndex(row.args)).some((ref) => ref !== undefined);
    const classification = dispatch
      ? { kind: "dispatch" as const, label: "dispatchAgents" as const }
      : (facts.mainTool ??= classifyMainTool(row));
    const args = row.args && typeof row.args === "object" ? row.args as Record<string, unknown> : {};
    const nested = args.arguments && typeof args.arguments === "object" ? args.arguments as Record<string, unknown> : args;
    const path = row.path ?? argText(nested.file_path) ?? argText(nested.filePath) ?? argText(nested.path);
    const target = path ?? argText(nested.pattern) ?? argText(nested.query);
    const editPath = classification.kind === "edit" && path && !/^[a-z][a-z0-9+.-]*:\/\//i.test(path) ? path : undefined;
    const startedAtMs = parseTimestampMs(row.ts);
    const next = messages[index + 1];
    const nextTime = next ? parseTimestampMs(next.ts) : undefined;
    const reported = row.result && typeof row.result === "object"
      ? agentState((row.result as Record<string, unknown>).status) : undefined;
    const complete = !streaming || (reported !== "active" &&
      (row.result != null || (!row.toolCallId && index < messages.length - 1))) || dispatch;
    const state = resultIndicatesFailure(row.result) ? "failed" : complete ? "complete" : "active";
    const result = dispatch ? undefined
      : commandOutput(row.result).output ??
        (row.result != null && typeof row.result === "object" ? JSON.stringify(row.result, null, 2) : undefined);
    steps.push({
      ...classification,
      key: `main:${row.seq}`, seq: row.seq, tool: taskToolName(row.text),
      target, editPath,
      result, state, startedAtMs,
      endedAtMs: state === "active" ? undefined : nextTime ?? startedAtMs,
    });
  }
  return steps;
}

export type SessionRunMode = "idle" | "single" | "multi-agent";

export interface SessionRunGraph {
  mode: SessionRunMode;
  mainSteps: MainFlowStep[];
  phases: PhaseGroup[];
  subagents: AgentTaskStep[];
  backgroundTasks: BackgroundTaskItem[];
  persistentTasks: BackgroundTaskItem[];
  activeCount: number;
  completedCount: number;
  activeItem: ({ key: string; startedAtMs?: number } & (
    | { kind: "subagent"; label: string }
    | { kind: "background"; label?: string; operation: CommandTaskLabel }
    | { kind: "main"; label: MainFlowStepLabel; title?: string }
  )) | null;
}

const mergedHistories = new WeakMap<Message[], WeakMap<Message[], Message[]>>();
export function joinedRunHistory(messages: Message[], subagentHistory: Message[]): Message[] {
  if (!subagentHistory.length) return messages;
  let histories = mergedHistories.get(messages);
  if (!histories) mergedHistories.set(messages, histories = new WeakMap());
  let joined = histories.get(subagentHistory);
  if (!joined) histories.set(subagentHistory, joined = [...subagentHistory, ...messages]);
  return joined;
}

const graphs = new WeakMap<Message[], WeakMap<Message[], Map<string, SessionRunGraph>>>();

/**
 * Build a unified execution graph for the active session covering:
 * - Single-model runs (tool steps + optional background tasks)
 * - Multi-agent concurrent runs (main steps + subagents + optional background tasks)
 */
export function deriveSessionRunGraph(
  messages: Message[],
  subagentHistory: Message[],
  streaming: boolean,
  engine: string,
): SessionRunGraph {
  let byHistory = graphs.get(messages);
  if (!byHistory) graphs.set(messages, byHistory = new WeakMap());
  let byRun = byHistory.get(subagentHistory);
  if (!byRun) byHistory.set(subagentHistory, byRun = new Map());
  const runKey = engine + (streaming ? ":streaming" : ":settled");
  const cached = byRun.get(runKey);
  if (cached) return cached;

  const allHistory = joinedRunHistory(messages, subagentHistory);
  let subagents = deriveAgentTaskSteps(allHistory, streaming, engine);
  if (engine === "claude" && claudeTaskReports(allHistory).size) {
    const calls = new Map(runRowsOf(allHistory).tools.map(({ row }) => [row.seq, row.toolCallId]));
    const reports = new Map([...claudeTaskReports(allHistory).values()].map((task) => [task.toolCallId, task]));
    subagents = subagents.map((agent) => {
      const call = agent.sourceSeq === undefined ? undefined : calls.get(agent.sourceSeq);
      const report = call ? reports.get(call) : undefined;
      if (!report) return agent;
      const steps = report.step ? [{ label: report.step, status: report.summary }] : agent.activity;
      return {
        ...agent,
        nativeTaskId: report.id,
        state: report.state === "active" ? "active" : "complete",
        activity: steps,
        result: agent.result ?? (report.state === "active" ? undefined : report.summary),
        endedAtMs: report.endedAtMs ?? agent.endedAtMs,
      };
    });
  }
  const backgroundTasks = deriveBackgroundTasks(allHistory, streaming);
  const mainSteps = deriveMainFlowSteps(messages, streaming);
  const phases = groupMainPhases(mainSteps);
  const persistentTasks = backgroundTasks.filter((task) => task.isPersistent && task.state === "active");

  const activeSubagents = subagents.filter((s) => s.state === "active");
  const activeBg = backgroundTasks.filter((b) => b.state === "active" && !b.isPersistent);
  const activeMain = mainSteps.filter((m) => m.state === "active");

  const doneSubagents = subagents.filter((s) => s.state === "complete").length;
  const doneBg = backgroundTasks.filter((b) => b.state !== "active").length;
  const doneMain = mainSteps.filter((m) => m.state === "complete").length;

  const mode: SessionRunMode = subagents.length > 0
    ? "multi-agent"
    : backgroundTasks.length > 0 || mainSteps.length > 0
      ? "single"
      : "idle";

  const running: NonNullable<SessionRunGraph["activeItem"]>[] = [
    ...activeMain.map((step) => ({ kind: "main" as const, key: step.key, label: step.label, title: step.title, startedAtMs: step.startedAtMs })),
    ...activeSubagents.map((step) => ({ kind: "subagent" as const, key: step.key, label: shortTaskTitle(step.label), startedAtMs: step.startedAtMs })),
    ...activeBg.map((task) => ({ kind: "background" as const, key: task.key, label: task.label, operation: task.operation, startedAtMs: task.startedAtMs })),
  ];
  const activeItem = running.reduce<SessionRunGraph["activeItem"]>((oldest, item) =>
    !oldest || (item.startedAtMs ?? Infinity) < (oldest.startedAtMs ?? Infinity) ? item : oldest, null);

  const graph: SessionRunGraph = {
    mode,
    mainSteps,
    phases,
    subagents,
    backgroundTasks,
    persistentTasks,
    activeCount: activeSubagents.length + activeBg.length + (activeSubagents.length === 0 && activeBg.length === 0 ? activeMain.length : 0),
    completedCount: subagents.length > 0 || backgroundTasks.length > 0 ? doneSubagents + doneBg : doneMain,
    activeItem,
  };
  byRun.set(runKey, graph);
  return graph;
}
