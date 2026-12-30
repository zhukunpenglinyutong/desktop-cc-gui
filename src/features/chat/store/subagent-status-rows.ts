import { statusRowDispatches } from "../components/agent-task-steps/history";
import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";
import { agentState, dispatchRefsFromArgs, isCompleteJobsRoster, type AgentTaskStepState } from "../components/agent-task-steps";

const SUBAGENT_STATUS_BUCKETS = ["jobs", "peers", "progress"] as const;

type StatusJob = { id: string; state: AgentTaskStepState };
/** What an appended row was read from, before any job was filtered out:
 *  re-reads must be deduplicated against the source, not against what the
 *  display happened to keep. */
type StatusRowSource = {
  seq: number;
  signature: string | null;
  jobs: StatusJob[];
};
// Appending rows changes their local seq, not their transcript identity/order.
const statusRowSources = new WeakMap<Message, StatusRowSource>();
// Rows parsed from a transcript carry the engine host's clock; rows appended
// from the live event stream carry this machine's. The two clocks are not
// comparable (a WSL / remote host can run minutes behind after a suspend), so
// supersede checks only trust timestamps from transcript rows.
const transcriptRows = new WeakSet<Message>();

export function markTranscriptRows(rows: Message[]): void {
  for (const row of rows) transcriptRows.add(row);
}

function recordValue(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function statusJobId(value: unknown): string | undefined {
  const entry = recordValue(value);
  if (!entry || agentState(entry.status) === undefined) return undefined;
  const id = typeof entry.id === "string" ? entry.id.trim() : "";
  // `agentId` is the real agent identity; `jobId` may carry a collision
  // suffix on the background handle (the backend also normalizes this).
  const agentId = typeof entry.agentId === "string" ? entry.agentId.trim() : "";
  const jobId = typeof entry.jobId === "string" ? entry.jobId.trim() : "";
  return id || agentId || jobId || undefined;
}

/** The ids and states one message asserts for its jobs. A roster row also
 *  asserts that an absent active job has ended, so callers that need that
 *  semantics must check `isCompleteJobsRoster` themselves. */
function statusJobEntries(message: Message): StatusJob[] {
  if (message.role !== "tool" && message.role !== AGENT_STATUS_ROLE) return [];
  const details = recordValue(recordValue(message.result)?.details);
  if (!details) return [];
  const entries: StatusJob[] = [];
  for (const bucket of SUBAGENT_STATUS_BUCKETS) {
    const values = details[bucket];
    if (!Array.isArray(values)) continue;
    for (const value of values) {
      const entry = recordValue(value);
      const id = statusJobId(value);
      const state = entry ? agentState(entry.status) : undefined;
      if (id && state) entries.push({ id, state });
    }
  }
  return entries;
}

function statusJobIds(message: Message): string[] {
  return statusJobEntries(message).map((job) => job.id);
}

function isNewerTranscriptRow(message: Message, candidate: Message): boolean {
  if (message === candidate) return false;
  // Both sides sort in the transcript's sequence space: history rows keep the
  // file's seq and appended status rows carry the source seq recorded in
  // `statusRowSources`. Timestamps win when both sides have one; a live row's
  // clock is not comparable with the engine host's, and the caller gates that
  // case before trusting a time comparison.
  const timestamp = message.ts ? Date.parse(message.ts) : NaN;
  const candidateTimestamp = candidate.ts ? Date.parse(candidate.ts) : NaN;
  if (Number.isFinite(timestamp) && Number.isFinite(candidateTimestamp) && timestamp !== candidateTimestamp) {
    return timestamp > candidateTimestamp;
  }
  return (statusRowSources.get(message)?.seq ?? message.seq) >
    (statusRowSources.get(candidate)?.seq ?? candidate.seq);
}

function hasNewerJobEvidence(
  candidate: Message,
  jobId: string,
  transcript: Message[],
  sameClock: (message: Message) => boolean,
): boolean {
  // A live dispatch that follows a recorded terminal status for the same id is
  // a new run of that name; one that does not is the run the candidate
  // reports on, re-delivered live (its clock is not comparable). The store
  // appends live rows in arrival order, so the recorded row's position is the
  // only reliable "before" evidence across the two clocks. That recorded row
  // shares the candidate's clock: a candidate stamped after it reports on a
  // later run (the re-dispatch's own, with the host clock lagging), so only a
  // candidate no newer than it belongs to the run the re-dispatch replaced.
  const redispatchIndex = transcript.indexOf(candidate);
  const liveRedispatch = (dispatchRow: Message) => {
    const index = transcript.indexOf(dispatchRow);
    if (index < 0) return false;
    for (let i = 0; i < index && i < redispatchIndex; i++) {
      const row = transcript[i];
      if (row.role !== AGENT_STATUS_ROLE) continue;
      if (
        statusJobEntries(row).some((job) => job.id === jobId && job.state !== "active" && job.state !== "paused") &&
        !isNewerTranscriptRow(candidate, row)
      ) {
        return true;
      }
    }
    return false;
  };
  return transcript.some((message) => {
    if (!isNewerTranscriptRow(message, candidate)) return false;
    const dispatched = message.role === "tool" &&
      dispatchRefsFromArgs(message.args).some((ref) => ref.id === jobId);
    // A live row's timestamp comes from this machine, the delivery's from the
    // engine host. When the host clock runs behind, the delivery looks older
    // than the last live snapshot even though it happened after. Only a live
    // *re-dispatch* proves the candidate belongs to an earlier run of the id;
    // a live terminal snapshot agrees with the delivery's own verdict, and a
    // live "running" snapshot must not drop the terminal delivery.
    if (message.ts && candidate.ts && !sameClock(message)) {
      if (dispatched) return liveRedispatch(message);
      return statusJobEntries(message).some(
        (job) => job.id === jobId && job.state !== "active" && job.state !== "paused",
      );
    }
    return dispatched || statusJobIds(message).includes(jobId);
  });
}

function withoutSupersededJobs(
  message: Message,
  transcript: Message[],
  sameClock: (message: Message) => boolean,
): Message | null {
  const result = recordValue(message.result);
  const details = recordValue(result?.details);
  if (!result || !details) return null;
  // A complete roster's meaning is "every active agent not listed has ended";
  // filtering an entry out would turn it into a statement about the others.
  if (isCompleteJobsRoster(message)) return message;
  let changed = false;
  let remaining = 0;
  const nextDetails = { ...details };
  // Completion supersedes the running state, not the dispatch's authoritative
  // index -> runtime id association. History rows carry no `toolCallId`, so
  // the dispatch's own `tasks[]` args also keep that identity.
  const keepProgressIdentity = dispatchRefsFromArgs(message.args).length > 0;
  for (const bucket of SUBAGENT_STATUS_BUCKETS) {
    const values = details[bucket];
    if (!Array.isArray(values)) continue;
    const filtered: unknown[] = [];
    let bucketChanged = false;
    for (const value of values) {
      const id = statusJobId(value);
      if (id && hasNewerJobEvidence(message, id, transcript, sameClock)) {
        bucketChanged = true;
        const entry = recordValue(value);
        if (bucket === "progress" && keepProgressIdentity && typeof entry?.id === "string") {
          filtered.push({ id: entry.id, index: entry.index });
          remaining++;
        }
      } else {
        filtered.push(value);
        if (id) remaining++;
      }
    }
    if (bucketChanged) {
      changed = true;
      nextDetails[bucket] = filtered;
    }
  }
  if (!remaining) return null;
  return changed
    ? { ...message, result: { ...result, details: nextDetails } }
    : message;
}

function statusRowSignature(message: Message): string | null {
  const source = statusRowSources.get(message);
  if (source) return source.signature;
  try {
    // The timestamp is part of the identity: the same jobs at a later instant
    // are a new assertion (a re-delivery whose payload repeats an earlier one
    // must not be dropped as a duplicate).
    return JSON.stringify([message.ts, message.text, message.args ?? null, message.result ?? null]);
  } catch {
    return null;
  }
}

function isDispatchForJob(row: Message, jobId: string): boolean {
  return row.role === "tool" && dispatchRefsFromArgs(row.args).some((ref) => ref.id === jobId);
}

/** Two rows from the engine transcript describe the same dispatch even when
 *  one came from a cached page and the other from the fresh read. */
function sameDispatchRow(left: Message, right: Message): boolean {
  if (left === right) return true;
  if (left.role !== "tool" || right.role !== "tool") return false;
  if (left.seq !== right.seq || (left.ts ?? null) !== (right.ts ?? null)) return false;
  if ((left.toolCallId ?? null) !== (right.toolCallId ?? null)) return false;
  return JSON.stringify(left.args ?? null) === JSON.stringify(right.args ?? null);
}

/** Resolve the dispatch a status receipt followed in the source transcript to
 *  the matching row in the store's history. The page carries every older
 *  delegation in source order, so a receipt belongs to the last dispatch
 *  before it there — never to a newer local dispatch that merely shares the
 *  same name and arguments. */
function sourceDispatchFor(
  sourceHistory: Message[],
  storeHistory: Message[],
  source: Message,
  jobId: string,
): Message | null {
  const sourceIndex = sourceHistory.indexOf(source);
  if (sourceIndex < 0) return null;
  const sourceDispatches = sourceHistory.slice(0, sourceIndex).filter((row) => isDispatchForJob(row, jobId));
  if (sourceDispatches.length === 0) return null;
  const storeDispatches = storeHistory.filter((row) => isDispatchForJob(row, jobId));
  let matched = 0;
  while (
    matched < sourceDispatches.length &&
    matched < storeDispatches.length &&
    sameDispatchRow(sourceDispatches[matched], storeDispatches[matched])
  ) matched++;
  if (matched === sourceDispatches.length) return storeDispatches[matched - 1];
  const sourceRemaining = sourceDispatches.length - matched;
  const storeRemaining = storeDispatches.length - matched;
  if (storeRemaining >= sourceRemaining) return storeDispatches[matched + sourceRemaining - 1];
  return sourceDispatches[sourceDispatches.length - 1];
}

export function freshStatusRows(
  current: Message[],
  pageMessages: Message[],
  firstSequence: number,
): Message[] {
  const transcript = [...current, ...pageMessages];
  // The page and previously appended transcript rows share the engine's
  // clock; everything else in `current` is live.
  const pageRows = new WeakSet(pageMessages);
  const sameClock = (message: Message) =>
    pageRows.has(message) || transcriptRows.has(message);
  // A tool snapshot can supersede a delivery only if its state is retained
  // too. Keep it hidden rather than adding a second visible hub/task row.
  const sourceKey = (message: Message) => JSON.stringify([
    statusRowSources.get(message)?.seq ?? message.seq,
    message.ts,
    statusRowSignature(message),
  ]);
  const currentSources = new Set(current
    .filter((message) =>
      statusRowSources.has(message) ||
      statusJobIds(message).length > 0 ||
      isCompleteJobsRoster(message))
    .map(sourceKey));
  // A delivery is identified by its timestamp, but two deliveries can land in
  // the same millisecond — including the running and the terminal snapshot of
  // one job. Coverage therefore keeps the state as well as the id, and it is
  // rebuilt from the rows' original sources: a locally filtered row must not
  // make an already-recorded job look new on the next read.
  const timestampJobs = new Map<string, Map<string, AgentTaskStepState>>();
  for (const message of current) {
    if (message.role !== AGENT_STATUS_ROLE || !message.ts) continue;
    const known = timestampJobs.get(message.ts) ?? new Map<string, AgentTaskStepState>();
    const jobs = statusRowSources.get(message)?.jobs ?? statusJobEntries(message);
    for (const job of jobs) {
      if (known.get(job.id) !== "complete") known.set(job.id, job.state);
    }
    timestampJobs.set(message.ts, known);
  }
  const signatures = new Set(
    current
      .filter((message) => message.role === AGENT_STATUS_ROLE)
      .map(statusRowSignature)
      .filter((signature): signature is string => Boolean(signature)),
  );
  const rows = pageMessages
    .filter((message) =>
      message.role === AGENT_STATUS_ROLE ||
      statusJobIds(message).length > 0 ||
      isCompleteJobsRoster(message))
    .sort((left, right) => left.seq - right.seq);
  const fresh: Message[] = [];
  let seq = firstSequence;
  for (const source of rows) {
    const signature = statusRowSignature(source);
    const key = sourceKey(source);
    if (source.role === "tool" && currentSources.has(key)) continue;
    if (signature && signatures.has(signature)) continue;
    const jobs = statusJobEntries(source);
    if (source.role === AGENT_STATUS_ROLE && source.ts && jobs.length > 0) {
      const known = timestampJobs.get(source.ts);
      if (known && jobs.every((job) => {
        const state = known.get(job.id);
        return state === "complete" || state === job.state;
      })) continue;
    }
    const message = withoutSupersededJobs(source, transcript, sameClock);
    if (!message) continue;
    const appended = { ...message, seq: seq++, role: AGENT_STATUS_ROLE, text: "" };
    transcriptRows.add(appended);
    const dispatches = new Map<string, Message | null>();
    for (const job of jobs) {
      dispatches.set(job.id, sourceDispatchFor(pageMessages, current, source, job.id));
    }
    statusRowDispatches.set(appended, dispatches);
    statusRowSources.set(appended, {
      seq: statusRowSources.get(source)?.seq ?? source.seq,
      signature,
      jobs,
    });
    fresh.push(appended);
    currentSources.add(key);
    if (signature) signatures.add(signature);
    if (source.ts && jobs.length > 0) {
      const known = timestampJobs.get(source.ts) ?? new Map<string, AgentTaskStepState>();
      for (const job of jobs) {
        if (known.get(job.id) !== "complete") known.set(job.id, job.state);
      }
      timestampJobs.set(source.ts, known);
    }
  }
  return fresh;
}
