import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";

export type AgentTaskStepState = "active" | "complete";
export type AgentOutcome = "failed" | "timeout" | "stopped";

interface JobState {
  state: AgentTaskStepState;
  outcome?: AgentOutcome;
  durationMs?: number;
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
export function resolveDispatch(
  id: string,
  dispatched: Map<string, SubagentRef>,
): SubagentRef | undefined {
  const exact = dispatched.get(id);
  if (exact) return exact;
  const base = id.replace(/-\d+$/, "");
  return base === id ? undefined : dispatched.get(base);
}

const ACTIVE: JobState = { state: "active" };
const COMPLETE: JobState = { state: "complete" };
const FAILED: JobState = { state: "complete", outcome: "failed" };
const TIMEOUT: JobState = { state: "complete", outcome: "timeout" };
const STOPPED: JobState = { state: "complete", outcome: "stopped" };
const statusWords = new Map<string, JobState>([
  ["active", ACTIVE], ["in_progress", ACTIVE], ["pending", ACTIVE], ["queued", ACTIVE], ["running", ACTIVE],
  ["complete", COMPLETE], ["completed", COMPLETE], ["done", COMPLETE], ["finished", COMPLETE],
  ["idle", COMPLETE], ["parked", COMPLETE], ["succeeded", COMPLETE], ["success", COMPLETE],
  ["error", FAILED], ["errored", FAILED], ["failed", FAILED],
  ["timed_out", TIMEOUT], ["timeout", TIMEOUT],
  ["aborted", STOPPED], ["canceled", STOPPED], ["cancelled", STOPPED],
  ["killed", STOPPED], ["stopped", STOPPED],
]);

export function jobState(status: unknown): Readonly<JobState> | undefined {
  return typeof status === "string" ? statusWords.get(status.trim().toLowerCase()) : undefined;
}

/** Engine status word → panel state. One table for both the panel and the
 *  hidden-delivery filter: a word this returns `undefined` for is never
 *  treated as settled by either side. */
export function agentState(status: unknown): AgentTaskStepState | undefined {
  return jobState(status)?.state;
}

/** Shared empty result: most rows carry no tool result, and the fold runs on
 *  every stream flush, so allocating a Map per row is pure churn. Callers only
 *  read it. */
const NO_JOB_STATES: ReadonlyMap<string, JobState> = new Map();

/** Job states from tool results and hidden status deliveries: `details.jobs`
 *  on a wait, `details.peers` on a roster, `details.progress` on a dispatch.
 *  Unknown states are ignored instead of being guessed terminal. */
function jobStatesFromResult(result: unknown): ReadonlyMap<string, JobState> {
  if (!result || typeof result !== "object") return NO_JOB_STATES;
  const details = (result as Record<string, unknown>).details;
  if (!details || typeof details !== "object") return NO_JOB_STATES;
  const states = new Map<string, JobState>();
  const buckets = ["jobs", "peers", "progress"].map((key) =>
    (details as Record<string, unknown>)[key],
  );
  for (const bucket of buckets) {
    if (!Array.isArray(bucket)) continue;
    for (const entry of bucket) {
      if (!entry || typeof entry !== "object") continue;
      const row = entry as Record<string, unknown>;
      const id = argText(row.id) ?? argText(row.agentId) ?? argText(row.jobId);
      const job = jobState(row.status);
      if (!id || !job) continue;
      // A message's duration is the whole turn. Only trust the matched job.
      const ms = row.durationMs;
      states.set(id, typeof ms === "number" && Number.isFinite(ms) && ms > 0 ? { ...job, durationMs: ms } : job);
    }
  }
  return states;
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

/** Per-message inputs of the fold. A message's args/result never change in
 *  place (patches replace the row) and the fold re-runs on every stream
 *  flush, so each row's JSON work is done once per row identity. */
interface ToolRowFacts {
  refs?: (SubagentRef | undefined)[];
  waitIds?: string[];
  argsKey?: string;
  jobStates?: ReadonlyMap<string, JobState>;
  roster?: boolean;
  progress?: Map<SubagentRef, string>;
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

type Dispatch = (SubagentRef | undefined)[];

function argsKey(message: Message): string {
  return factsOf(message).argsKey ??= JSON.stringify(message.args ?? null);
}

/** Progress positions belong to one dispatch. Duplicate keys are ambiguous,
 * including history rows whose original call id has not been persisted. */
function indexDispatches(messages: Message[]) {
  const byCall = new Map<string, Dispatch | null>();
  const byArgs = new Map<string, Dispatch | null>();
  const waitNamed = new Set<string>();
  const names = new Set<string>();
  const repeatedNames = new Set<string>();
  for (const message of messages) {
    if (message.role !== "tool") continue;
    const facts = factsOf(message);
    for (const id of (facts.waitIds ??= waitIdsFromArgs(message.args))) waitNamed.add(id);
    const refs = facts.refs ??= dispatchRefsByIndex(message.args);
    for (const ref of refs) {
      if (!ref) continue;
      if (names.has(ref.id)) repeatedNames.add(ref.id);
      names.add(ref.id);
    }
    if (!refs.some(ref => ref !== undefined)) continue;
    const call = argText(message.toolCallId);
    const table = call ? byCall : byArgs;
    const key = call ?? argsKey(message);
    table.set(key, table.has(key) ? null : refs);
  }
  return { byCall, byArgs, waitNamed, repeatedNames };
}

type DispatchIndex = ReturnType<typeof indexDispatches>;

/** Scoped to one fold. Only immutable row facts are cached across folds. */
class AgentRuns {
  readonly states = new Map<string, JobState>();
  readonly previous = new Map<string, JobState>();
  readonly observed = new Set<string>();
  readonly lastRestart = new Map<string, number>();
  readonly dispatched = new Map<string, SubagentRef>();
  readonly runtimeIds = new Map<SubagentRef, string>();
  readonly runtimeDispatches = new Map<string, SubagentRef>();
  readonly refsByMessage = new Map<Message, SubagentRef[]>();

  restartCompleted(refs: Dispatch, at: number) {
    // A fresh dispatch may reuse a settled name. A historical row that
    // already has a result must not reset the verdict it re-reads.
    for (const ref of refs) {
      if (!ref) continue;
      const last = this.states.get(ref.id);
      if (last?.state !== "complete" || !this.observed.has(ref.id)) continue;
      // The fold keeps the first and latest generation of a reused name.
      if (!this.previous.has(ref.id)) this.previous.set(ref.id, last);
      this.states.delete(ref.id);
      this.observed.delete(ref.id);
      this.lastRestart.set(ref.id, at);
      const alias = this.runtimeIds.get(ref);
      if (alias) this.lastRestart.set(alias, at);
    }
  }

  readSnapshot(message: Message, facts?: ToolRowFacts) {
    const snapshot = facts
      ? (facts.jobStates ??= jobStatesFromResult(message.result))
      : jobStatesFromResult(message.result);
    const roster = facts
      ? (facts.roster ??= isCompleteJobsRoster(message))
      : isCompleteJobsRoster(message);
    if (roster) {
      for (const [id, job] of this.states) {
        if (job.state === "active" && !snapshot.has(id)) {
          this.states.set(id, COMPLETE);
          this.observed.add(id);
        }
      }
    }
    for (const [id, state] of snapshot) {
      this.states.set(id, state);
      this.observed.add(id);
    }
  }

  bindHiddenResult(message: Message, index: DispatchIndex) {
    const call = argText(message.toolCallId);
    const refs = call ? index.byCall.get(call) : index.byArgs.get(argsKey(message));
    if (!refs) return;
    for (const [ref, id] of dispatchIdsFromProgress(refs, message.result)) {
      this.runtimeIds.set(ref, id);
      if (!this.runtimeDispatches.has(id)) this.runtimeDispatches.set(id, ref);
    }
  }

  bindTool(message: Message, index: DispatchIndex, current: boolean) {
    const facts = factsOf(message);
    const dispatch = facts.refs ?? [];
    const refs = dispatch.filter((ref): ref is SubagentRef => ref !== undefined);
    const waitIds = facts.waitIds ?? [];
    for (const [ref, id] of (facts.progress ??= dispatchIdsFromProgress(dispatch, message.result))) {
      this.runtimeIds.set(ref, id);
    }
    for (const ref of refs) {
      if (!this.dispatched.has(ref.id)) this.dispatched.set(ref.id, ref);
      const id = this.runtimeIds.get(ref) ?? ref.id;
      if (!this.runtimeDispatches.has(id)) this.runtimeDispatches.set(id, ref);
    }
    for (const id of waitIds) refs.push({ id });
    this.refsByMessage.set(message, refs);
    if (current) {
      for (const ref of refs) {
        const id = this.runtimeIds.get(ref) ?? ref.id;
        if (!this.states.has(id)) this.states.set(id, ACTIVE);
      }
    }
    this.inferWaitAliases(waitIds, index);
  }

  private inferWaitAliases(waitIds: string[], index: DispatchIndex) {
    // Legacy transcripts have no progress id. Infer a suffixed id only
    // when neither a dispatch nor a wait also names the base agent.
    for (const id of waitIds) {
      if (this.dispatched.has(id) || this.runtimeDispatches.has(id)) continue;
      const base = id.replace(/-\d+$/, "");
      const source = this.dispatched.get(base);
      if (base === id || !source || index.repeatedNames.has(base) ||
          index.waitNamed.has(base) || this.runtimeIds.has(source)) continue;
      this.runtimeIds.set(source, id);
      this.runtimeDispatches.set(id, source);
    }
  }
}

export function collectAgentRuns(messages: Message[], turnStart: number) {
  const index = indexDispatches(messages);
  const runs = new AgentRuns();
  for (let i = 0; i < messages.length; i++) {
    const message = messages[i];
    const facts = message.role === "tool" || message.role === AGENT_STATUS_ROLE ? factsOf(message) : undefined;
    if (message.role === "tool" && message.result == null) runs.restartCompleted(facts?.refs ?? [], i);
    runs.readSnapshot(message, facts);
    if (message.role === AGENT_STATUS_ROLE) runs.bindHiddenResult(message, index);
    if (message.role === "tool") runs.bindTool(message, index, i >= turnStart);
  }
  // An alias allocated before a restart belongs to the previous generation.
  for (const [ref, id] of runs.runtimeIds) {
    const at = runs.lastRestart.get(ref.id);
    if (at !== undefined) runs.lastRestart.set(id, at);
  }
  return runs;
}
