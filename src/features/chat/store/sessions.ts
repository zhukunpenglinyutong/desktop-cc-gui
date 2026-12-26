import { joinCodexPatches } from "../codex-patches";
import { normalizeOmpServiceTier } from "@/lib/omp-service-tier";
import {
  AGENT_STATUS_ROLE,
  ipc,
  type EngineInfo,
  type Message,
  type SessionMeta,
  type SessionPage,
  type Workspace,
} from "@/lib/ipc";
import type { EffortLevel } from "@/components/application/ai-chat/cli-menu";
import { listenEngineEvents, listenSessionsChanged, listenComputerUseEscape } from "@/lib/events";
import { errorText } from "@/lib/errors";
import { writeStored } from "@/lib/storage";
import { subscribeTauriEvent } from "@/hooks/use-tauri-event";
import {
  CLI_CONFIG_CHANGED_EVENT,
  engineCurrents,
} from "@/features/settings/providers";
import {
  ENGINE_PREF_KEY,
  dedupeTabs,
  persistActiveTab,
  persistTabs,
  readPersistedActive,
  readPersistedTabs,
  sameTab,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import {
  applyHistoryReceipts, applyPendingStream, drainPending, EMPTY_SESSION,
  patchSession, rememberReplyOverlap, sameToolValue,
  beginRefreshCheck, cancelRefreshCheck, hasUnackedSend, routedRunsFor, runRouting, stoppingRuns,
} from "./stream";
import { handleEngineEvents, interruptingRunTerminals, settleOrphanedRuns, upsertSessionMetaInto } from "./engine-events";
import { computerUseRuns } from "./computer-use";
import {
  mergePlanReviewHistory,
  planReviewsIn,
  updatePendingPlanReviews,
  withoutPendingPlanReviews,
} from "./plan-review";
import { dropComposerState } from "./attachments";
import i18n from "@/lib/i18n";
import {
  listExternalSessionMetas,
  setSessionSourcesChangedCallback,
} from "@/features/plugins/runtime/session-source";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { canonicalProvider, isRemoteWorkspace, outstandingModelPick, sessionSelection } from "./selection";
import { defaultProviderUpdates } from "./preferences";
import {
  dispatchSessionClosed,
  dispatchSessionRestored,
} from "@/features/plugins/runtime/hooks";
import { clearScopedContributions, sessionLifecycleBase } from "./lifecycle";
import {
  mergeExternalSessions,
  preserveUnscannedSessions,
  visibleSessions,
} from "./session-utils";
import type { ChatStore } from "./types";
import type { LoadHistoryPage, StoreGet, StoreSet } from "./context";
import { isCompactSummaryRow } from "../internal-rows";
import {
  agentState,
  deriveAgentTaskSteps,
  dispatchRefsFromArgs,
  isCompleteJobsRoster,
  type AgentTaskStepState,
} from "../components/agent-task-steps";

// Match the Windows host paths even when the UI runs in a remote browser.
function windowsAgyWorkspace(tab: ActiveSession, sessions: SessionMeta[]) {
  if (tab.engine !== "agy" || !tab.sessionId || !/^[a-z]:[\\/]/i.test(tab.workspacePath)) {
    return tab.workspacePath;
  }
  const indexed = sessions.find(
    (row) => !row.remote && row.engine === "agy" && row.sessionId === tab.sessionId,
  );
  return indexed?.filePath && /^[a-z]:[\\/]/i.test(indexed.workspacePath)
    ? indexed.workspacePath
    : tab.workspacePath;
}

function syncWindowsAgyTab(tab: ActiveSession, sessions: SessionMeta[]): ActiveSession {
  const workspacePath = windowsAgyWorkspace(tab, sessions);
  return workspacePath === tab.workspacePath ? tab : { ...tab, workspacePath };
}

/** Config reads are ordered by request id. A successful local edit also
 * invalidates earlier reads for that engine, even after an A → B → A edit. */
function refreshedProviders(
  state: ChatStore,
  providers: ChatStore["providers"],
  atStart: ChatStore["providerRevisions"],
) {
  for (const engine of Object.keys(providers)) {
    if (atStart[engine] !== state.providerRevisions[engine]) providers[engine] = state.providers[engine];
  }
  return providers;
}

/** A read started before a channel switch can return the previous binding
 * after the switch succeeded. Keep newer selectors, still accept transcript edits. */
function preserveNewerSelections(rows: SessionMeta[], previous: SessionMeta[], atStart: SessionMeta[]) {
  const keyOf = (row: SessionMeta) => sessionKey(row.engine, row.sessionId, row.workspacePath);
  const saved = new Map(previous.map(row => [keyOf(row), row]));
  const initial = previous === atStart ? undefined : new Map(atStart.map(row => [keyOf(row), row.provider ?? null]));
  return rows.map(row => {
    const key = keyOf(row);
    const prior = saved.get(key);
    if (initial && prior?.provider != null && prior.provider !== row.provider &&
        initial.get(key) === (row.provider ?? null)) {
      return { ...row, provider: prior.provider, model: prior.model, modelStamp: prior.modelStamp };
    }
    if (prior?.modelStamp == null || prior.modelStamp === row.modelStamp ||
        canonicalProvider(prior.provider) !== canonicalProvider(row.provider) ||
        (row.modelStamp != null && BigInt(prior.modelStamp) <= BigInt(row.modelStamp))) return row;
    return { ...row, model: prior.model, modelStamp: prior.modelStamp };
  });
}

/** Both list refresh paths supply next-turn selections. Keep a live request
 * intact, but retire its tab override as soon as persistence takes over. */
function reconcileSessionSelections(
  state: ChatStore,
  sessions: SessionMeta[],
  bySession: ChatStore["bySession"],
) {
  const clearTabModels = new Set<string>();
  for (const meta of sessions) {
    const key = sessionKey(meta.engine, meta.sessionId, meta.workspacePath);
    const current = bySession[key];
    if (!current) continue;
    const provider = meta.provider ?? current.activeProvider ??
      (current.localModelPick && !isRemoteWorkspace(state, meta.workspacePath) ? state.providers[meta.engine] : undefined);
    const pick = outstandingModelPick(current.localModelPick, provider, meta);
    const changed = current.activeProvider != null &&
      canonicalProvider(current.activeProvider) !== canonicalProvider(provider);
    const retired = current.localModelPick && !pick;
    if (changed || retired || (!pick && meta.model != null && current.requestedModel != null &&
        meta.model !== current.requestedModel)) clearTabModels.add(key);
    const model = meta.model ?? (changed || retired ? "" : undefined);
    bySession[key] = {
      ...current,
      localModelPick: pick,
      activeEffort: meta.effort ?? current.activeEffort,
      ...(!current.streaming ? {
        activeProvider: meta.provider ?? current.activeProvider,
        activeModel: pick ? current.activeModel : model ?? current.activeModel,
        requestedModel: pick?.model ?? model ?? current.requestedModel,
        ...(changed ? { reportedModel: null } : {}),
      } : {}),
    };
  }
  return (tab: ActiveSession) => tab.model !== undefined &&
    clearTabModels.has(sessionKey(tab.engine, tab.sessionId, tab.workspacePath))
    ? { ...tab, model: undefined } : tab;
}

function omitKey(rec: Record<string, boolean>, key: string) {
  const next = { ...rec };
  delete next[key];
  return next;
}

function archivedKeyMap(sessions: SessionMeta[]): Record<string, true> {
  return Object.fromEntries(
    sessions.map((session) => [
      sessionKey(session.engine, session.sessionId, session.workspacePath),
      true as const,
    ]),
  );
}

// Refresh can return the same archive list repeatedly. Only new removals
// invalidate outstanding callbacks, otherwise polling would exhaust the log.
function dropArchivedAttachments(s: ChatStore, archived: Record<string, true>) {
  const removed = Object.keys(archived).filter(
    (key) => !s.archivedSessionKeys[key] || s.composerAttachments[key],
  );
  return removed.length ? dropComposerState(s, removed) : {};
}

function withoutArchived(
  sessions: SessionMeta[],
  archived: Record<string, true>,
): SessionMeta[] {
  return sessions.filter(
    (session) =>
      !archived[sessionKey(session.engine, session.sessionId, session.workspacePath)],
  );
}

const SUBAGENT_STATUS_RETRY_DELAYS_MS = [2_000, 10_000, 30_000] as const;
const SUBAGENT_STATUS_PAGE_SIZE = 100;
/** After the backoff, keep polling at the capped interval for roughly ten
 *  minutes: a job whose completion never reaches the transcript (killed
 *  task, crashed engine) must not keep this tab reading forever. */
const SUBAGENT_STATUS_MAX_RETRIES = 20;
/** Only the pi-family extractor turns async completions into status rows. */
const SUBAGENT_STATUS_ENGINES: Record<string, true> = { pi: true, omp: true };
/** A hung read (remote / WSL page fetch) would otherwise hold `task.promise`
 *  forever and freeze every later refresh for this session. */
const SUBAGENT_STATUS_READ_TIMEOUT_MS = 60_000;
const SUBAGENT_STATUS_BUCKETS = ["jobs", "peers", "progress"] as const;

function withStatusReadTimeout<T>(read: Promise<T>, ms: number): Promise<T> {
  const { promise, resolve, reject } = Promise.withResolvers<T>();
  const timer = window.setTimeout(
    () => reject(new Error("subagent status read timed out")),
    ms,
  );
  read.then(
    (value) => {
      window.clearTimeout(timer);
      resolve(value);
    },
    (error) => {
      window.clearTimeout(timer);
      reject(error);
    },
  );
  return promise;
}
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

function markTranscriptRows(rows: Message[]): void {
  for (const row of rows) transcriptRows.add(row);
}

function pendingControl(row: Message): boolean {
  return row.question?.status === "pending" || (row.grant?.status === "pending" && !!row.path);
}

/** Keep the original callback identity even when history occupies its seq. */
function appendAfterHistory(history: Message[], rows: Message[]): Message[] {
  if (!rows.length) return history;
  let seq = history.at(-1)?.seq ?? 0;
  return [...history, ...rows.map((row) => {
    seq = Math.max(seq + 1, row.seq);
    if (seq === row.seq) return row;
    return pendingControl(row)
      ? { ...row, seq, actionSeq: row.actionSeq ?? row.seq }
      : { ...row, seq };
  })];
}

function matchesTranscriptRow(saved: Message, incoming: Message): boolean {
  if (saved.role !== incoming.role) return false;
  if (saved.role === "tool" && saved.toolCallId && incoming.toolCallId) {
    return saved.toolCallId === incoming.toolCallId;
  }
  if (saved.text !== incoming.text) return false;
  if (saved.role === "tool") {
    return (saved.path ?? null) === (incoming.path ?? null) && sameToolValue(saved.args, incoming.args)
      && (saved.result === undefined || incoming.result === undefined || sameToolValue(saved.result, incoming.result));
  }
  return saved.role === "assistant" || saved.role === "thinking" ||
    (saved.role === "user" && sameToolValue(saved.images, incoming.images));
}

/** The transcript may already include the beginning of a turn observed while
 * its first page was in flight. Compare only a contiguous suffix/prefix, never
 * unrelated equal rows elsewhere in history. Local seq and host clocks differ. */
function mergeFirstPage(history: Message[], live: Message[], priorCount: number): Message[] {
  // An evicted window can still contain the tail of a completed run. Only
  // controls and plans survive from that window; preserve all new arrivals.
  const arrivals = live.filter((m, i) => i >= priorCount || m.planReview || pendingControl(m));
  const joined = joinCodexPatches(history, arrivals, matchesTranscriptRow);
  if (joined) history = joined.messages;
  const tail = joined?.remaining ?? arrivals;
  const incoming = tail.filter(m => !m.planReview && !m.question && !m.grant);
  if (!incoming.length) return appendAfterHistory(history, tail);
  // A compaction marker exists only on disk. Compare the surrounding messages
  // in order, retaining their original positions so we can restore every marker.
  const alreadySaved = (row: Message) => isCompactSummaryRow(row) || joined?.matched.has(row);
  const positions: number[] = [];
  for (let i = 0; i < history.length; i++) {
    if (!alreadySaved(history[i])) positions.push(i);
  }
  let overlap = Math.min(positions.length, incoming.length);
  for (; overlap > 0; overlap--) {
    const start = positions.length - overlap;
    let i = 0;
    while (i < overlap && matchesTranscriptRow(history[positions[start + i]], incoming[i])) i++;
    if (i === overlap) break;
  }
  if (!overlap) return appendAfterHistory(history, tail);
  const start = positions[positions.length - overlap];
  const tentative = isCompactSummaryRow(history[history.length - 1]) &&
    incoming[0].observedTurn != null && incoming.every(m => m.live);
  // Never consume just the thinking or text half of an observed live segment.
  if (tentative && (overlap !== incoming.length || positions.at(-1) !== start + overlap - 1)) {
    return appendAfterHistory(history, tail);
  }
  const merged: Message[] = [];
  let index = start;
  for (const row of tail) {
    if (row.planReview || row.question || row.grant || index === history.length) {
      merged.push(row);
      continue;
    }
    // Keep runtime-only fields (live segments, tool ids) for future patches.
    const saved = history[index++];
    merged.push({ ...saved, ...row, seq: saved.seq });
    while (index < history.length && alreadySaved(history[index])) {
      merged.push(history[index++]);
    }
  }
  const result = appendAfterHistory(history.slice(0, start), merged);
  if (tentative && isCompactSummaryRow(result[result.length - 1])) {
    // The page may be shared by concurrent readers. Scope the association to this merge.
    const marker = { ...result[result.length - 1] };
    result[result.length - 1] = marker;
    rememberReplyOverlap(marker, {
      saved: history.slice(start, start + overlap), live: incoming, distance: history.length - start,
    });
  }
  return result;
}

type StatusRefreshTask = {
  retriesScheduled: number;
  /** Retry attempts since the last `done` / `error` / tab revisit; unlike
   *  `retriesScheduled` this is not capped by the delay table. */
  retriesTotal: number;
  timer: number | null;
  promise: Promise<void> | null;
  cancelled: boolean;
  refreshAfterCancel: boolean;
  /** An arm that arrived while a cancelled read still held the slot; the
   *  backoff is re-scheduled once that read settles. */
  pendingArm: boolean;
};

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
        statusJobEntries(row).some((job) => job.id === jobId && job.state === "complete") &&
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
        (job) => job.id === jobId && job.state === "complete",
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

function freshStatusRows(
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


function hasActiveSubagents(messages: Message[], engine: string): boolean {
  return deriveAgentTaskSteps(messages, false, engine).some(
    // `pending` covers a dispatch the current turn has not settled yet: its
    // display state may already be inferred as complete, but only a status
    // row can prove it.
    (step) => step.state === "active" || step.pending,
  );
}
/**
 * Session lifecycle: init/refresh of the session/engine catalogs, history
 * paging, and sidebar session ops (archive/delete/pin/rename).
 */

export interface SessionDeps {
  set: StoreSet;
  get: StoreGet;
  loadHistoryPage: LoadHistoryPage;
  /** Module-scope unlisteners (store.ts) init pushes into; HMR dispose runs them. */
  eventTeardowns: Array<() => void>;
  activateTab: (tab: ActiveSession | null) => void;
  removeTab: (
    engine: string,
    sessionId: string | null,
    workspacePath: string,
  ) => void;
  forgetClosedTab: (key: string) => void;
  drainQueue: (key: string) => void;
  markUnseenIfBackground: (key: string) => void;
  /** 一轮结束后的复盘计数钩子（store.ts 接记忆模块）。 */
  turnSettled: (key: string) => void;
}

export function createSessionActions(
  deps: SessionDeps,
): Pick<
  ChatStore,
  | "init"
  | "refreshSessions"
  | "refreshEngines"
  | "selectSession"
  | "refreshSubagentStatus"
  | "cancelSubagentStatusRefresh"
  | "reloadSession"
  | "forkSession"
  | "loadEarlier"
  | "archiveSession"
  | "deleteSession"
  | "pinSession"
  | "renameSession"
> {
  const {
    set,
    get,
    loadHistoryPage,
    eventTeardowns,
    activateTab,
    removeTab,
    forgetClosedTab,
    drainQueue,
    markUnseenIfBackground,
    turnSettled,
  } = deps;
  let historyReloadId = 0;
  // A scan or native rename can finish while startup or a plugin source is
  // still loading. Only successful reads supersede older snapshots.
  let listRequest = 0;
  let appliedList = 0;
  let appliedEngines = 0;

  const ownsRead = (key: string, id: number) =>
    get().bySession[key]?.historyReadId === id && !get().archivedSessionKeys[key];

  const statusRefreshes = new Map<string, StatusRefreshTask>();

  function createStatusTask(key: string): StatusRefreshTask {
    const task: StatusRefreshTask = {
      retriesScheduled: 0,
      retriesTotal: 0,
      timer: null,
      promise: null,
      cancelled: false,
      refreshAfterCancel: false,
      pendingArm: false,
    };
    statusRefreshes.set(key, task);
    return task;
  }

  const cancelStatusRefresh = (key: string) => {
    const task = statusRefreshes.get(key);
    if (!task) return;
    if (task.timer !== null) {
      window.clearTimeout(task.timer);
      task.timer = null;
    }
    task.cancelled = true;
    task.refreshAfterCancel = false;
    task.pendingArm = false;
    if (!task.promise) statusRefreshes.delete(key);
  };

  const runStatusRefresh = (key: string, task: StatusRefreshTask): Promise<void> => {
    if (statusRefreshes.get(key) !== task || task.cancelled) return Promise.resolve();
    if (task.promise) return task.promise;

    const request = (async () => {
      const beforeStore = get();
      const tab = beforeStore.openTabs.find(
        (item) => sessionKey(item.engine, item.sessionId, item.workspacePath) === key,
      );
      const before = beforeStore.bySession[key];
      if (
        !tab?.sessionId ||
        !before ||
        !SUBAGENT_STATUS_ENGINES[tab.engine] ||
        before.streaming ||
        beforeStore.streamingByKey[key] ||
        !hasActiveSubagents([...before.subagentHistory, ...before.messages], tab.engine)
      ) {
        cancelStatusRefresh(key);
        return;
      }

      const sessionId = tab.sessionId;
      const readPage = (beforeSeq: number | null) =>
        withStatusReadTimeout(
          loadHistoryPage(
            tab.engine,
            sessionId,
            tab.workspacePath,
            SUBAGENT_STATUS_PAGE_SIZE,
            beforeSeq,
          ),
          SUBAGENT_STATUS_READ_TIMEOUT_MS,
        );
      // The read in flight may finish after the window moved (a stream, a
      // reload, another history page); only fold it over the exact window it
      // was requested for. A cancelled task is left untouched: `clearRequest`
      // owns its restart (or the pending arm), so clearing its flag here would
      // drop the refresh that was queued for it.
      const stillFresh = (): boolean => {
        if (statusRefreshes.get(key) !== task) return false;
        if (task.cancelled) return false;
        const store = get();
        const current = store.bySession[key];
        if (!current || current.streaming || store.streamingByKey[key]) {
          cancelStatusRefresh(key);
          return false;
        }
        if (
          !store.openTabs.some(
            (item) => sessionKey(item.engine, item.sessionId, item.workspacePath) === key,
          )
        ) {
          cancelStatusRefresh(key);
          return false;
        }
        if (current.messages !== before.messages || current.subagentHistory !== before.subagentHistory) {
          if (hasActiveSubagents([...current.subagentHistory, ...current.messages], tab.engine)) {
            scheduleStatusRetry(key, task, tab.engine);
          } else {
            cancelStatusRefresh(key);
          }
          return false;
        }
        return true;
      };
      const collectFresh = (pages: SessionPage[]): Message[] => {
        const pageRows = pages.flatMap((entry) => [...entry.subagentHistory, ...entry.messages]);
        const currentRows = [...before.subagentHistory, ...before.messages];
        // Appended rows must sort after every transcript row on screen — the
        // folded history uses the same sequence space as `messages`.
        let firstSequence = 1;
        for (const message of [...currentRows, ...pageRows]) {
          if (message.seq >= firstSequence) firstSequence = message.seq + 1;
        }
        return freshStatusRows(currentRows, pageRows, firstSequence);
      };

      try {
        // `page.messages` carries the deliveries inside the newest window and
        // `page.subagentHistory` every one before it, so this single page is
        // the whole transcript's status. Paging older never adds a delivery.
        const page = await readPage(null);
        if (!stillFresh()) return;
        const rows = collectFresh([page]);
        if (rows.length > 0) {
          patchSession(set, key, { messages: [...before.messages, ...rows] });
        }
        const current = get().bySession[key];
        if (
          current &&
          !current.streaming &&
          !get().streamingByKey[key] &&
          hasActiveSubagents([...current.subagentHistory, ...current.messages], tab.engine)
        ) {
          scheduleStatusRetry(key, task, tab.engine);
        } else {
          cancelStatusRefresh(key);
        }
      } catch {
        if (statusRefreshes.get(key) !== task || task.cancelled) return;
        const latestStore = get();
        const latest = latestStore.bySession[key];
        if (latest?.streaming || latestStore.streamingByKey[key]) {
          cancelStatusRefresh(key);
        } else if (
          latest &&
          hasActiveSubagents([...latest.subagentHistory, ...latest.messages], tab.engine)
        ) {
          scheduleStatusRetry(key, task, tab.engine);
        } else {
          cancelStatusRefresh(key);
        }
      }
    })();
    task.promise = request;
    const clearRequest = () => {
      if (statusRefreshes.get(key) !== task || task.promise !== request) return;
      task.promise = null;
      if (task.refreshAfterCancel) {
        task.refreshAfterCancel = false;
        task.cancelled = false;
        task.retriesScheduled = 0;
        task.retriesTotal = 0;
        void runStatusRefresh(key, task);
      } else if (task.pendingArm) {
        // Manual reload finished while this read was in flight: restart the
        // backoff on the reloaded window instead of leaving the poll dead.
        task.pendingArm = false;
        task.cancelled = false;
        task.retriesScheduled = 0;
        task.retriesTotal = 0;
        const engine = get().openTabs.find(
          (item) => sessionKey(item.engine, item.sessionId, item.workspacePath) === key,
        )?.engine;
        if (engine) scheduleStatusRetry(key, task, engine);
        else statusRefreshes.delete(key);
      } else if (task.cancelled || task.timer === null) {
        statusRefreshes.delete(key);
      }
    };
    void request.then(clearRequest, clearRequest);
    return request;
  };

  const scheduleStatusRetry = (
    key: string,
    task: StatusRefreshTask,
    engine: string,
  ) => {
    if (statusRefreshes.get(key) !== task || task.timer !== null) return;
    const latestStore = get();
    const latest = latestStore.bySession[key];
    if (
      !latest ||
      latest.streaming ||
      latestStore.streamingByKey[key] ||
      !latestStore.openTabs.some((tab) => sessionKey(tab.engine, tab.sessionId, tab.workspacePath) === key) ||
      !hasActiveSubagents([...latest.subagentHistory, ...latest.messages], engine)
    ) {
      cancelStatusRefresh(key);
      return;
    }
    // The transcript can settle after the engine's `done` event; keep polling
    // at the capped interval while the delegated task still appears active.
    if (task.retriesTotal >= SUBAGENT_STATUS_MAX_RETRIES) {
      cancelStatusRefresh(key);
      return;
    }
    task.retriesTotal += 1;
    const delayIndex = Math.min(
      task.retriesScheduled,
      SUBAGENT_STATUS_RETRY_DELAYS_MS.length - 1,
    );
    task.retriesScheduled = delayIndex + 1;
    const delay = SUBAGENT_STATUS_RETRY_DELAYS_MS[delayIndex];
    task.timer = window.setTimeout(() => {
      task.timer = null;
      void runStatusRefresh(key, task);
    }, delay);
  };

  const refreshSubagentStatus = (key: string): Promise<void> => {
    let task = statusRefreshes.get(key);
    if (task?.promise) {
      const activeTask = task;
      const inFlight = task.promise;
      if (!activeTask.cancelled) {
        // The turn just settled / failed: the read in flight still belongs to
        // the new signal, so restart the retry budget from here.
        activeTask.retriesScheduled = 0;
        activeTask.retriesTotal = 0;
        return inFlight;
      }
      activeTask.refreshAfterCancel = true;
      return inFlight.then(() => {
        if (statusRefreshes.get(key) === activeTask) return activeTask.promise ?? undefined;
      });
    }
    if (task?.timer !== null && task?.timer !== undefined) {
      window.clearTimeout(task.timer);
      task.timer = null;
    }
    task ??= createStatusTask(key);
    task.cancelled = false;
    // A fresh signal (turn settled, failure, tab revisit) re-arms the budget.
    task.retriesScheduled = 0;
    task.retriesTotal = 0;
    return runStatusRefresh(key, task);
  };

  /** The page just loaded is already the newest page, so reading it again
   *  right away can only return the same rows. When it still shows a running
   *  subagent, wait out the first backoff instead. */
  const armStatusRetry = (key: string): void => {
    const store = get();
    const tab = store.openTabs.find(
      (item) => sessionKey(item.engine, item.sessionId, item.workspacePath) === key,
    );
    const session = store.bySession[key];
    if (
      !tab ||
      !session ||
      !SUBAGENT_STATUS_ENGINES[tab.engine] ||
      session.streaming ||
      store.streamingByKey[key] ||
      !hasActiveSubagents([...session.subagentHistory, ...session.messages], tab.engine)
    ) {
      return;
    }
    let task = statusRefreshes.get(key);
    if (task?.timer !== null && task?.timer !== undefined) return;
    if (task?.promise) {
      // A cancelled read (manual reload took over) still holds the slot; arm
      // once it settles instead of dropping the backoff for good.
      if (task.cancelled) task.pendingArm = true;
      return;
    }
    task ??= createStatusTask(key);
    task.cancelled = false;
    task.refreshAfterCancel = false;
    task.retriesScheduled = 0;
    task.retriesTotal = 0;
    scheduleStatusRetry(key, task, tab.engine);
  };

  /** Migrate the engine pref off a CLI that is gone or disabled in
   * settings. All CLIs disabled: leave the pref alone — the composer shows
   * the "no CLI enabled" placeholder instead of a misleading fallback. */
  function ensureUsableEngine(engines: EngineInfo[]) {
    const usable = engines.filter((e) => e.enabled);
    if (usable.length === 0 || usable.some((e) => e.id === get().activeEngine))
      return;
    get().setActiveEngine(usable.find((e) => e.available)?.id ?? usable[0].id);
  }

  return {
    refreshSubagentStatus,
    cancelSubagentStatusRefresh: cancelStatusRefresh,

    init: async () => {
      if (get().initialized) return;
      const { thinkingAutoRevision, thinkingDefaultRevision } = get();
      set({ initialized: true });
      // Remember revisions changed live until the startup database snapshot is applied.
      let changedPlans: Set<string> | null = new Set();
      eventTeardowns.push(
        subscribeTauriEvent(() =>
          listenEngineEvents((events) => {
            if (changedPlans) {
              for (const event of events) {
                if (event.kind === "plan_review" || event.kind === "plan_review_settled") {
                  const id = (event.data as { planId?: string } | null)?.planId;
                  if (id) changedPlans.add(id);
                }
              }
            }
            handleEngineEvents(events, {
              set,
              get,
              drainQueue,
              markUnseenIfBackground,
              upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
              refreshSessionUsage: (k) => get().refreshSessionUsage(k),
              refreshSubagentStatus: (k) => void refreshSubagentStatus(k),
              cancelSubagentStatusRefresh: cancelStatusRefresh,
              turnSettled,
            });
          }),
        ),
        subscribeTauriEvent(() =>
          listenSessionsChanged(() => void get().refreshSessions()),
        ),
        // Global Esc during a computer-use run: the backend arms that hotkey
        // only while a run is active, so this fires exactly when the user
        // needs the escape hatch out of a machine-driving turn.
        subscribeTauriEvent(() =>
          listenComputerUseEscape(() => {
            // Esc stops all local computer-use runs and no unrelated chat.
            for (const id of computerUseRuns(get())) {
              if (stoppingRuns.has(id) || interruptingRunTerminals.has(id)) continue;
              void get().interrupt(null, id).catch((error) => {
                set({ actionError: errorText(error) });
              });
            }
          }),
        ),
      );
      // Settings' CLI enable switch / channel edits: re-filter history and
      // picker options without a restart.
      const onCliConfigChanged = () => void get().refreshEngines();
      window.addEventListener(CLI_CONFIG_CHANGED_EVENT, onCliConfigChanged);
      eventTeardowns.push(() =>
        window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, onCliConfigChanged),
      );
      const request = ++listRequest;
      const [workspaces, initialSessions, archivedSessions, initialEngines, settings, pendingPlans] = await Promise.all([
        ipc.listWorkspaces().catch(() => [] as Workspace[]),
        ipc.listSessions().catch(() => [] as SessionMeta[]),
        ipc.listArchivedSessions().catch(() => [] as SessionMeta[]),
        ipc.listEngines().catch(() => [] as EngineInfo[]),
        ipc.getAppSettings().catch(() => null),
        ipc.listPendingPlanReviews().catch(() => []),
      ]);
      // Plugin session sources (remote/容器内 CLI) merge under the local
      // scan so WSL 等远端会话进侧栏,且重启时已开标签不至于因“会话表无
      // 此会话”被清掉。
      setSessionSourcesChangedCallback(() => void get().refreshSessions());
      const external = await listExternalSessionMetas();
      const stale = request < appliedList;
      const engines = request < appliedEngines ? get().engines : initialEngines;
      const sessions = stale ? get().sessions : initialSessions;
      const archivedSessionKeys = stale ? get().archivedSessionKeys : archivedKeyMap(archivedSessions);
      if (!stale) appliedList = request;
      const allSessions = withoutArchived(
        mergeExternalSessions(sessions, external, workspaces.map((w) => w.path)),
        archivedSessionKeys,
      );
      set({
        workspaces,
        workspaceDefaultEngines: settings?.workspaceDefaultEngines ?? {},
        sessions: visibleSessions(allSessions, engines),
        archivedSessionKeys,
        engines,
      });
      const available = new Set(get().sessions.map((s) => sessionKey(s.engine, s.sessionId, s.workspacePath)));
      set((s) => {
        let index = s.pendingPlanReviewsByKey;
        for (const plan of pendingPlans) {
          const key = sessionKey(plan.engine, plan.sessionId, plan.workspacePath);
          if (available.has(key) && !s.archivedSessionKeys[key] && !changedPlans?.has(plan.planId)) {
            index = updatePendingPlanReviews(index, key, [plan], null);
          }
        }
        return { pendingPlanReviewsByKey: index };
      });
      changedPlans = null;
      ensureUsableEngine(engines);
      // Restore persisted tabs; drop ones whose workspace/session is gone.
      const savedTabs = readPersistedTabs();
      const syncedTabs = savedTabs.map((tab) => syncWindowsAgyTab(tab, sessions));
      const restoredTabs = dedupeTabs(syncedTabs).filter(
        (t) =>
          workspaces.some((w) => w.path === t.workspacePath) &&
          (t.sessionId === null ||
            allSessions.some(
              (s) => s.engine === t.engine && s.sessionId === t.sessionId,
            )),
      ).map((tab) => {
        if (tab.sessionId === null || tab.model === undefined) return tab;
        const meta = allSessions.find((item) =>
          item.engine === tab.engine && item.sessionId === tab.sessionId,
        );
        // A restored model is safe only when it belongs to the persisted
        // provider; null means the new provider has no explicit model.
        if (meta?.provider != null && (meta.model == null ||
            (tab.provider != null && tab.provider !== meta.provider))) {
          return { ...tab, model: undefined };
        }
        if (meta?.provider != null && meta.model != null && tab.model !== meta.model) {
          return { ...tab, model: undefined };
        }
        return tab;
      });
      set({ openTabs: restoredTabs });
      const savedActive = readPersistedActive();
      const persistedActive = savedActive && syncWindowsAgyTab(savedActive, sessions);
      const restoredActive = persistedActive && restoredTabs.find((tab) =>
        sameTab(tab, persistedActive.engine, persistedActive.sessionId, persistedActive.workspacePath),
      );
      const activeTab = restoredActive ?? restoredTabs[0] ?? null;
      if (restoredTabs.length !== savedTabs.length ||
          restoredTabs.some((tab, index) => tab !== savedTabs[index])) {
        persistTabs(restoredTabs, activeTab);
      }
      // Hydrate the selection inputs (default models / current providers)
      // BEFORE the first activation: the retained session://activated payload
      // reads them via sessionSelection, and nothing re-emits after they
      // land — a plugin loading later would replay null provider/model
      // forever (until the user switches tabs or changes a pick).
      if (settings) {
        set({
          efforts: (settings.defaultEfforts ?? {}) as Record<
            string,
            EffortLevel
          >,
          ompServiceTier: normalizeOmpServiceTier(
            settings.ompOpenaiServiceTier,
          ),
          codexServiceTier: normalizeOmpServiceTier(
            settings.codexServiceTier,
          ),
          models: settings.defaultModels ?? {},
          threadLimit: settings.sidebarThreadLimit ?? 5,
          workspaceGroups: settings.workspaceGroups ?? [],
          workspaceAliases: settings.workspaceAliases ?? {},
          archivedWorkspaces: settings.archivedWorkspaces ?? [],
          sendShortcut: settings.composerSendShortcut ?? "enter",
          ...(get().thinkingAutoRevision === thinkingAutoRevision && {
            thinkingAutoCollapse: settings.thinkingAutoCollapse ?? true,
          }),
          ...(get().thinkingDefaultRevision === thinkingDefaultRevision && {
            thinkingDefaultCollapsed: settings.thinkingDefaultCollapsed ?? false,
          }),
          alwaysShowReplyDetails: settings.alwaysShowReplyDetails ?? false,
          wideLayout: settings.chatWideLayout ?? false,
        });
      }
      const { providerRevisions } = get();
      await Promise.resolve(ipc.getCliConfig?.())
        .then((config) => {
          if (config && request >= appliedEngines) {
            set(s => ({ providers: refreshedProviders(s, engineCurrents(config), providerRevisions) }));
          }
        })
        .catch(() => {});
      if (activeTab) activateTab(activeTab);
    },

    refreshSessions: async () => {
      const request = ++listRequest;
      const atStart = get().sessions;
      const [sessions, external, archivedSessions] = await Promise.all([
        ipc.listSessions().catch(() => null),
        listExternalSessionMetas(),
        ipc.listArchivedSessions().catch(() => null),
      ]);
      if (!sessions || !archivedSessions || request < appliedList) return;
      appliedList = request;
      const archivedSessionKeys = archivedKeyMap(archivedSessions);
      const merged = withoutArchived(
        preserveNewerSelections(
          mergeExternalSessions(sessions, external, get().workspaces.map((w) => w.path)), get().sessions, atStart,
        ),
        archivedSessionKeys,
      );
      for (const session of archivedSessions) {
        const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
        cancelRefreshCheck(key);
        if (!get().archivedSessionKeys[key]) forgetClosedTab(key);
        clearScopedContributions(set, session.engine, session.sessionId, session.workspacePath);
        const tab = get().openTabs.find((candidate) =>
          sameTab(candidate, session.engine, session.sessionId, session.workspacePath),
        );
        if (tab) dispatchSessionClosed(sessionLifecycleBase(get, tab));
      }
      set((s) => {
        const visible = visibleSessions(
          withoutArchived(
            preserveUnscannedSessions(merged, s.sessions, s.bySession),
            archivedSessionKeys,
          ),
          s.engines,
        );
        const bySession = { ...s.bySession };
        const drafts = { ...s.drafts };
        const unseen = { ...s.unseen };
        const streamingByKey = { ...s.streamingByKey };
        const retryingByKey = { ...s.retryingByKey };
        for (const key of Object.keys(archivedSessionKeys)) {
          delete bySession[key];
          delete drafts[key];
          delete unseen[key];
          delete streamingByKey[key];
          delete retryingByKey[key];
        }
        const reconcileTab = reconcileSessionSelections(s, merged, bySession);
        const survivingTabs = s.openTabs.filter(
          (tab) =>
            tab.sessionId === null ||
            !archivedSessionKeys[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)],
        );
        const syncedTabs = survivingTabs.map((tab) => reconcileTab(syncWindowsAgyTab(tab, sessions)));
        const openTabs = syncedTabs.some((tab, index) => tab !== survivingTabs[index])
          ? dedupeTabs(syncedTabs)
          : survivingTabs;
        const syncedActive = s.active && reconcileTab(syncWindowsAgyTab(s.active, sessions));
        const active =
          s.active?.sessionId &&
          archivedSessionKeys[
            sessionKey(s.active.engine, s.active.sessionId, s.active.workspacePath)
          ]
            ? (openTabs[0] ?? null)
            : syncedActive;
        persistTabs(openTabs, active);
        return {
          sessions: visible,
          archivedSessionKeys,
          bySession,
          pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, Object.keys(archivedSessionKeys)),
          drafts,
          unseen,
          streamingByKey,
          retryingByKey,
          ...dropArchivedAttachments(s, archivedSessionKeys),
          openTabs,
          active,
        };
      });
    },

    refreshEngines: async () => {
      const request = ++listRequest;
      const { sessions: atStart, providerRevisions } = get();
      const [engines, sessions, external, archivedSessions, config] = await Promise.all([
        ipc.listEngines().catch(() => null),
        ipc.listSessions().catch(() => null),
        listExternalSessionMetas(),
        ipc.listArchivedSessions().catch(() => null),
        ipc.getCliConfig?.().catch(() => null) ?? Promise.resolve(null),
      ]);
      if (!engines || request < appliedEngines) return;
      appliedEngines = request;
      const useList = request >= appliedList && sessions && archivedSessions;
      const previousEngines = get().engines;
      if (useList) appliedList = request;
      set((s) => {
        const keys = useList
          ? archivedKeyMap(archivedSessions)
          : s.archivedSessionKeys;
        const providers = config ? refreshedProviders(s, engineCurrents(config), providerRevisions) : s.providers;
        const changed = new Set<string>();
        if (config) {
          for (const engine of Object.keys(providers)) {
            if (s.providers[engine] !== undefined &&
                canonicalProvider(providers[engine]) !== canonicalProvider(s.providers[engine])) {
              changed.add(engine);
            }
          }
        }
        let selection: Partial<ChatStore> = {};
        if (useList) {
          const merged = preserveNewerSelections(
            mergeExternalSessions(sessions, external, s.workspaces.map((w) => w.path)), s.sessions, atStart,
          );
          const bySession = { ...s.bySession };
          const reconcileTab = reconcileSessionSelections({ ...s, providers }, merged, bySession);
          const openTabs = s.openTabs.map(reconcileTab);
          const active = s.active && reconcileTab(s.active);
          const tabsChanged = active !== s.active || openTabs.some((tab, i) => tab !== s.openTabs[i]);
          if (tabsChanged) persistTabs(openTabs, active);
          selection = {
            bySession,
            ...(tabsChanged ? { openTabs, active } : {}),
            sessions: visibleSessions(
              withoutArchived(preserveUnscannedSessions(merged, s.sessions, bySession), keys), engines,
            ),
          };
        }
        return {
          engines,
          ...selection,
          ...defaultProviderUpdates({ ...s, ...selection }, providers, changed),
          archivedSessionKeys: keys,
          ...dropArchivedAttachments(s, keys),
          pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, Object.keys(keys)),
        };
      });
      ensureUsableEngine(engines);
      // A newer list may have been filtered using the previous engine set.
      if (!useList && (previousEngines.length !== engines.length ||
        engines.some((e) => !previousEngines.some((old) => old.id === e.id && old.enabled === e.enabled)))) {
        await get().refreshSessions();
      }
    },

    selectSession: async (engine, sessionId, requestedWorkspace) => {
      const workspacePath = windowsAgyWorkspace(
        { engine, sessionId, workspacePath: requestedWorkspace },
        get().sessions,
      );
      const key = sessionKey(engine, sessionId, workspacePath);
      const syncEngine = engine !== get().activeEngine;
      if (syncEngine) writeStored(ENGINE_PREF_KEY, engine);
      let shouldDispatchRestored = false;
      set((s) => {
        // The session remembers the model/effort/provider it ran, and our own
        // record is the only place that carries the provider ("agentrouter qunyou/x",
        // while the engine transcript keeps the bare "x"). Fold any missing
        // remembered fields, tab activation, unseen clearing, and restored
        // bookkeeping into ONE store commit so tab switches do not fan out
        // multiple renders.
        const meta = s.sessions.find(
          (x) => x.engine === engine && x.sessionId === sessionId,
        );
        const curSession = s.bySession[key];
        let bySession = s.bySession;
        if (meta) {
          const needModel = meta.model != null && curSession?.activeModel == null;
          const needRequestedModel = meta.model != null && curSession?.requestedModel == null;
          const needEffort = Boolean(meta.effort && !curSession?.activeEffort);
          const needProvider = Boolean(meta.provider && !curSession?.activeProvider);
          if (needModel || needRequestedModel || needEffort || needProvider) {
            bySession = {
              ...s.bySession,
              [key]: {
                ...(curSession ?? EMPTY_SESSION),
                ...(needModel ? { activeModel: meta.model } : {}),
                ...(needRequestedModel ? { requestedModel: meta.model } : {}),
                ...(needEffort ? { activeEffort: meta.effort } : {}),
                ...(needProvider ? { activeProvider: meta.provider } : {}),
              },
            };
          }
        }
        // Native sessions read effort/provider from SessionState/database.
        // Strip legacy per-tab fields only when actually present; otherwise
        // preserve the stored tab & openTabs references so the sidebar and
        // tab-strip memos skip rebuilding on every switch.
        const stored = s.openTabs.find((t) =>
          sameTab(t, engine, sessionId, workspacePath),
        );
        const stripLegacy =
          stored !== undefined &&
          (stored.effort !== undefined || stored.provider !== undefined);
        const tab: ActiveSession = stored
          ? stripLegacy
            ? { ...stored, effort: undefined, provider: undefined }
            : stored
          : { engine, sessionId, workspacePath };
        const openTabs = !stored
          ? [...s.openTabs, tab]
          : stripLegacy
            ? s.openTabs.map((t) => (t === stored ? tab : t))
            : s.openTabs;
        if (openTabs !== s.openTabs) persistTabs(openTabs, tab);
        else if (s.active !== tab) persistActiveTab(tab);
        const unseen = key in s.unseen ? omitKey(s.unseen, key) : s.unseen;
        shouldDispatchRestored = !s.restoredSessionKeys[key];
        const restoredSessionKeys = shouldDispatchRestored
          ? { ...s.restoredSessionKeys, [key]: true as const }
          : s.restoredSessionKeys;
        if (
          openTabs === s.openTabs &&
          s.active === tab &&
          unseen === s.unseen &&
          s.activeEngine === engine &&
          bySession === s.bySession &&
          restoredSessionKeys === s.restoredSessionKeys
        ) {
          return {};
        }
        return {
          openTabs,
          active: tab,
          unseen,
          activeEngine: engine,
          ...(bySession !== s.bySession ? { bySession } : {}),
          ...(restoredSessionKeys !== s.restoredSessionKeys
            ? { restoredSessionKeys }
            : {}),
        };
      });
      // A selection restores the session whether or not its messages are
      // already cached (e.g. reopened after a tab close): the hook fires once
      // per frontend lifetime, before any load.
      if (shouldDispatchRestored) {
        dispatchSessionRestored({ ...sessionLifecycleBase(get, { engine, sessionId, workspacePath }), sessionId });
      }
      emitSessionActivated(
        engine,
        sessionId,
        sessionSelection(get(), engine, sessionId, workspacePath),
      );
      const existing = get().bySession[key];
      // A follow-up can resume after its original transcript was evicted.
      // Defer the missing page until the next idle selection, so a disk
      // snapshot cannot overwrite live chunks.
      if (existing?.loading || (existing?.historyEvicted && existing.streaming)) return;
      if (existing && !existing.historyEvicted && existing.messages.length > 0) {
        void refreshSubagentStatus(key);
        return;
      }
      const reopened = get().pendingPlanReviewsByKey[key]?.find((review) => review.status === "deferred");
      const readId = ++historyReloadId;
      patchSession(set, key, {
        loading: true,
        error: null,
        historyReadId: readId,
        ...(reopened && { planReviewResume: `${reopened.planId}:${reopened.revision}` }),
      });
      // 并行取计划审批历史:失败静默降级为无历史计划,绝不阻塞会话加载。
      const plansPromise = ipc
        .listPlanReviews(engine, sessionId)
        .catch(() => null);
      try {
        const page = await loadHistoryPage(engine, sessionId, workspacePath, 100);
        if (!ownsRead(key, readId)) return;
        const current = get().bySession[key];
        const history = applyHistoryReceipts(page.messages, current.historyReceipts);
        markTranscriptRows(history);
        markTranscriptRows(page.subagentHistory);
        const pending = drainPending(key);
        const liveMessages = applyPendingStream(current, pending);
        patchSession(set, key, {
          messages: mergeFirstPage(history, liveMessages, existing?.messages.length ?? 0),
          historyReceipts: undefined,
          historyEvicted: false,
          recoverEarlyHistory: undefined,
          subagentHistory: page.subagentHistory,
          nextBefore: page.nextBefore,
          loading: false,
          // A late snapshot must not replace a newer live error or usage report.
          usage: current.usage !== (existing?.usage ?? null)
            ? current.usage
            : [...page.messages].reverse().find((m) => m.usage)?.usage ?? page.latestUsage ?? null,
        });
        armStatusRetry(key);
        // 历史页应用后再并入计划卡片(按 planId+revision 去重;活跃等待点
        // 可否恢复由后端状态保证,前端只按 record.status 渲染)。
        const plans = await plansPromise;
        if (!ownsRead(key, readId)) return;
        set((s) => {
          const cur = s.bySession[key];
          if (!cur) return {};
          const reviews = [...(plans ?? []), ...(s.pendingPlanReviewsByKey[key] ?? [])];
          if (!reviews.length) return {};
          // History must not insert a settled card between two deltas of a
          // growing Markdown row. Both thinking and assistant can be live.
          let end = cur.messages.length;
          while (end && cur.messages[end - 1].live) end--;
          const settled = end === cur.messages.length ? cur.messages : cur.messages.slice(0, end);
          const merged = mergePlanReviewHistory(settled, reviews);
          if (!merged) return {};
          const messages = appendAfterHistory(merged, cur.messages.slice(end));
          return {
            bySession: { ...s.bySession, [key]: { ...cur, messages } },
            pendingPlanReviewsByKey: updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, planReviewsIn(messages), cur.planReviewResume),
          };
        });
      } catch (error) {
        if (ownsRead(key, readId)) {
          patchSession(set, key, { loading: false, historyReceipts: undefined, error: get().bySession[key].error ?? String(error) });
        }
      }
    },

    reloadSession: async (session, options) => {
      const { engine, sessionId, workspacePath } = session;
      const key = sessionKey(engine, sessionId, workspacePath);
      const isRunning = () => Boolean(get().streamingByKey[key] || get().bySession[key]?.streaming);
      if (get().archivedSessionKeys[key]) return;
      cancelRefreshCheck(key);
      // A delayed completion may already have lowered both UI flags. The
      // pending launch and the routed IDs remain authoritative in that case.
      const ids = routedRunsFor(key);
      const blocked = () => hasUnackedSend(key) ||
        ids.some(id => stoppingRuns.has(id) || interruptingRunTerminals.has(id));
      const refuse = () => set({ actionError: i18n.t("chat.sessionRefreshRunning") });
      if (blocked() || (!ids.length && isRunning())) return refuse();
      if (ids.length) {
        const check = beginRefreshCheck(key);
        const wanted = () => check.current() && !get().archivedSessionKeys[key];
        try {
          const live = await ipc.liveRuns(ids);
          if (!wanted()) return;
          if (live.length || check.dirty || blocked()) return refuse();
          // An automatic sweep may already have taken some of the IDs.
          // Keep settlement and the history snapshot in this same turn:
          // an extra await here can lose a whole resumed reply.
          settleOrphanedRuns(set, ids.filter(id => runRouting.get(id) === key).map(id => [id, key]));
          if (!wanted()) return;
          if (check.dirty || blocked() || isRunning()) return refuse();
        } catch (error) {
          if (wanted()) set({ actionError: i18n.t("chat.sessionRefreshCheckFailed", { error: errorText(error) }) });
          return;
        } finally {
          check.finish();
        }
      }
      const existing = get().bySession[key];
      if (existing?.historyReloadId != null) {
        options?.onAccepted?.();
        return;
      }
      // Supersede a first-page or older-page read by taking its ownership.
      // Include the requested older page in the new window. Its original
      // response can no longer prepend stale rows after this refresh.
      const extra = existing?.loading && existing.nextBefore != null ? 100 : 0;
      // A status append replaces `messages`, which would make every `unchanged`
      // check below fail and drop this refresh without any feedback.
      cancelStatusRefresh(key);
      patchSession(set, key, {
        loading: true, historyReadId: undefined, historyReloadId: ++historyReloadId,
        // Recovering missing deltas must not dismiss the terminal error.
        error: existing?.recoverEarlyHistory ? existing.error : null,
      });
      set({ actionError: null });
      const snapshot = get().bySession[key];
      options?.onAccepted?.();
      const plansPromise = ipc.listPlanReviews(engine, sessionId).catch(() => null);
      const unchanged = () => {
        const current = get().bySession[key];
        return current && current.historyReloadId === snapshot.historyReloadId && !get().archivedSessionKeys[key] &&
          !get().streamingByKey[key] && !current.streaming &&
          current.messages === snapshot.messages &&
          current.settledRunIds === snapshot.settledRunIds;
      };
      try {
        // Keep the already-visible history window, including more than one native page.
        let remaining = Math.max(100, snapshot.messages.length + extra);
        let before: number | null = null;
        let subagentHistory = snapshot.subagentHistory;
        let latestUsage: unknown = null;
        const pages = [];
        do {
          const page = await loadHistoryPage(engine, sessionId, workspacePath, Math.min(500, remaining), before, session, pages.length === 0);
          if (!unchanged()) return;
          markTranscriptRows(page.messages);
          markTranscriptRows(page.subagentHistory);
          if (pages.length === 0) latestUsage = page.latestUsage ?? null;
          pages.push(page.messages);
          remaining -= page.messages.length;
          before = page.nextBefore;
          subagentHistory = page.subagentHistory;
          if (page.messages.length === 0) break;
        } while (remaining > 0 && before !== null);
        let messages = pages.reverse().flat();
        const plans = await plansPromise;
        if (!unchanged()) return;
        const reviews = plans ?? [...planReviewsIn(snapshot.messages), ...(get().pendingPlanReviewsByKey[key] ?? [])];
        messages = appendAfterHistory(
          mergePlanReviewHistory(messages, reviews) ?? messages,
          snapshot.messages.filter(pendingControl),
        );
        let usage: unknown = latestUsage;
        for (let index = messages.length - 1; index >= 0; index--) {
          if (messages[index].usage) {
            usage = messages[index].usage;
            break;
          }
        }
        set((s) => {
          const cur = s.bySession[key];
          return {
            bySession: {
              ...s.bySession,
              [key]: {
                ...cur, messages, subagentHistory, nextBefore: before, usage, turnUsage: null,
                loading: false, historyEvicted: false, recoverEarlyHistory: undefined, historyReceipts: undefined,
              },
            },
            pendingPlanReviewsByKey: updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, planReviewsIn(messages), cur.planReviewResume),
          };
        });
      } catch (error) {
        if (unchanged()) set({ actionError: i18n.t("chat.sessionRefreshFailed", { error: errorText(error) }) });
      } finally {
        // Deleted/archived entries must not be recreated by a late completion.
        if (get().bySession[key]?.historyReloadId === snapshot.historyReloadId) {
          patchSession(set, key, { loading: false, historyReloadId: undefined });
          // A failed reload keeps the previous window, which can still have
          // running agents just like a successfully refreshed window.
          armStatusRetry(key);
        }
      }
    },

    forkSession: async (engine, sessionId, workspacePath, anchor) => {
      const key = sessionKey(engine, sessionId, workspacePath);
      // 防重入：分叉是一次"点击即落盘"的 IPC，连点两次会让后端各建一个分支——
      // 各自分配标题编号，用户拿到两条看起来一样的会话。同一来源会话在飞期间，
      // 后续点击直接丢弃；入口据此置灰成"进行中"。
      //
      // 注意范围：`forkingByKey` 是**本窗口**的 store 状态，只挡同一个渲染进程里的
      // 重复点击。局域网网页客户端与桌面端同时分叉时驱动的是同一个进程，由后端把
      // 分叉逐个执行（`fork_session_blocking` 的进程内锁），编号不会撞。仍挡不住的
      // 只有同一个数据目录跑起两个进程（应用没有单实例锁）：编号是「读标题快照 →
      // 之后才写」两步，两个进程之间没有原子性，可能取到同一个 `#N`。
      if (get().forkingByKey[key]) return;
      set((s) => ({ forkingByKey: { ...s.forkingByKey, [key]: true } }));
      try {
        // 后端**点击即落盘**：算切点、写好继承过来的前缀转录本、登记 sessions
        // 行，一次搞定。所以这里拿到 plan 时分支已经是一个真实会话——不需要
        // 再发一条消息才"落地"（惰性落地会让分支窗口在点击后是空的）。
        // 分支标题由**后端**生成（`<来源标题> (fork #N)`）：编号要与已有标题查重，
        // 只有后端知道现有标题；后缀语言中立，所以不必经过 i18n。
        //
        // ⚠️ 这一步单独 try：**只有分叉本身失败**才说"创建分支失败"。下面插页签、
        // 读历史失败时分支其实已经建好了，再套那句话会让用户以为白点了一次。
        let plan;
        try {
          plan = await ipc.forkSession(engine, sessionId, anchor ?? null);
        } catch (error) {
          // 说明**是哪件事**失败了：只丢一句原始错误，用户不知道这是分叉出错
          // （可能是定位不到该轮、来源文件被外部改过等）。
          set({ actionError: i18n.t("chat.forkFailed", { reason: errorText(error) }) });
          return;
        }
        // 分支的 `sessions` 行是后端按**来源会话的工作区**写的，页签必须跟着它，
        // 否则来源是从搜索/插件等入口打开、调用方工作区与它不一致时，分支首轮
        // 会以别的 cwd 启动——而引擎按 cwd 解析转录本，`--resume` 可能找不到
        // 刚写好的分支文件。旧后端不返回该字段时回退到调用方工作区。
        const branchWorkspace = plan.workspacePath ?? workspacePath;
        // 降级要**说出来**：分支已经建好，但链路最后一步（继承原会话的模型 / 思考
        // 档位 / 供应商）有失败项时，分支首轮会用引擎默认值。后端只打日志，打包后
        // 的 GUI 没有控制台，不说用户就永远不知道——他只会觉得"分支怎么换了模型"。
        if (plan.degraded && plan.degraded.length > 0) {
          set({
            actionError: i18n.t("chat.forkDegraded", {
              items: plan.degraded.map((item) => i18n.t(`chat.forkDegradedItem.${item}`)).join("、"),
            }),
          });
        }
        set((s) => {
          const tab: ActiveSession = {
            engine: plan.sourceEngine,
            sessionId: plan.targetSessionId,
            workspacePath: branchWorkspace,
          };
          // 已经开过这个分支就不重复插入（重复点击）。
          const openTabs = s.openTabs.some((t) =>
            sameTab(t, tab.engine, tab.sessionId, branchWorkspace),
          )
            ? s.openTabs
            : [...s.openTabs, tab];
          persistTabs(openTabs, tab);
          return { openTabs, active: tab, activeEngine: tab.engine };
        });
        // 立刻把继承过来的历史读进时间线：分支页签要**马上**显示分叉点之前的
        // 对话，而不是等用户切走再切回来。会话激活广播由 selectSession 发出
        // （tabs.ts 的 activateTab 也走同一条路径），这里不再补发第二次。
        //
        // 这一步失败时分支已经建好、页签也已插入，所以**不**报"创建分支失败"：
        // 让 `selectSession` 自己的错误通道处理（它会把 error 挂到会话上、界面
        // 显示读取失败并给重试）。这里只留一条日志，便于区分"分叉没成功"和
        // "分叉成功但历史没读进来"。
        try {
          await get().selectSession(plan.sourceEngine, plan.targetSessionId, branchWorkspace);
        } catch (error) {
          console.error("[fork] 分支已创建，但读取历史失败", error);
        }
      } finally {
        // 失败也要清，否则入口会永远停在"进行中"。
        set((s) => {
          const forkingByKey = { ...s.forkingByKey };
          delete forkingByKey[key];
          return { forkingByKey };
        });
      }
    },

    loadEarlier: async (key) => {
      const { active, bySession, openTabs } = get();
      // 分屏里每格各自向上加载历史：不带 key 时仍按激活会话。
      const targetKey =
        key ??
        (active
          ? sessionKey(active.engine, active.sessionId, active.workspacePath)
          : "");
      if (!targetKey) return;
      const tab = openTabs.find(
        (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === targetKey,
      );
      if (!tab?.sessionId) return;
      const state = bySession[targetKey];
      if (!state?.nextBefore || state.loading) return;
      const readId = state.historyReadId ?? ++historyReloadId;
      patchSession(set, targetKey, { loading: true, historyReadId: readId });
      try {
        const page = await loadHistoryPage(
          tab.engine,
          tab.sessionId,
          tab.workspacePath,
          100,
          state.nextBefore,
        );
        if (!ownsRead(targetKey, readId)) return;
        const current = get().bySession[targetKey];
        const history = applyHistoryReceipts(page.messages, current.historyReceipts);
        markTranscriptRows(history);
        markTranscriptRows(page.subagentHistory);
        patchSession(set, targetKey, {
          messages: [...history, ...current.messages],
          historyReceipts: undefined,
          nextBefore: page.nextBefore,
          subagentHistory: page.subagentHistory,
          loading: false,
        });
      } catch {
        if (ownsRead(targetKey, readId)) patchSession(set, targetKey, { loading: false, historyReceipts: undefined });
      }
    },

    archiveSession: async (session) => {
      const { engine, sessionId, workspacePath } = session;
      const key = sessionKey(engine, sessionId, workspacePath);
      if (get().streamingByKey[key]) {
        set({ actionError: i18n.t("chat.archiveRunning") });
        return;
      }
      try {
        await ipc.archiveSession(session);
        cancelRefreshCheck(key);
      } catch (error) {
        set({ actionError: errorText(error) });
        return;
      }
      set((s) => {
        const bySession = { ...s.bySession };
        const drafts = { ...s.drafts };
        delete bySession[key];
        delete drafts[key];
        return {
          sessions: s.sessions.filter(
            (item) => !(item.engine === engine && item.sessionId === sessionId),
          ),
          archivedSessionKeys: { ...s.archivedSessionKeys, [key]: true },
          bySession,
          pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, [key]),
          drafts,
          ...dropComposerState(s, [key]),
          unseen: omitKey(s.unseen, key),
          actionError: null,
        };
      });
      forgetClosedTab(key);
      const tab = get().openTabs.find(
        (item) => item.engine === engine && item.sessionId === sessionId,
      );
      if (tab) get().closeTab(engine, sessionId, tab.workspacePath);
      else clearScopedContributions(set, engine, sessionId, workspacePath);
    },

    deleteSession: async (engine, sessionId) => {
      // 远程(插件会话源,如 WSL 发行版内 CLI)会话没有本地 db 行,本地
      // delete_session 只会 "session not found";走远程通道删 remotePath。
      const meta = get().sessions.find(
        (x) => x.engine === engine && x.sessionId === sessionId,
      );
      try {
        if (meta?.remote && meta.remotePath) {
          await ipc.deleteRemoteSession(meta.workspacePath, engine, sessionId, meta.remotePath);
        } else {
          await ipc.deleteSession(engine, sessionId);
        }
      } catch (error) {
        set({ actionError: errorText(error) });
        return;
      }
      set({ actionError: null });
      const key = sessionKey(engine, sessionId, "");
      cancelRefreshCheck(key);
      const tab = get().openTabs.find(
        (t) => t.engine === engine && t.sessionId === sessionId,
      );
      // The session is gone: its remembered contributions go with it.
      clearScopedContributions(set, engine, sessionId, "");
      set((s) => {
        // Permanent delete: the cached session state is dead weight.
        const bySession = { ...s.bySession };
        const drafts = { ...s.drafts };
        const streamingByKey = { ...s.streamingByKey };
        const retryingByKey = { ...s.retryingByKey };
        delete bySession[key];
        delete drafts[key];
        // Deleting a running session must clear its flat-map flags too:
        // nothing re-scans a deleted key later (archive is swept by
        // refreshSessions; a delete is gone for good).
        delete streamingByKey[key];
        delete retryingByKey[key];
        return {
          sessions: s.sessions.filter(
            (x) => !(x.engine === engine && x.sessionId === sessionId),
          ),
          bySession,
          pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, [key]),
          drafts,
          ...dropComposerState(s, [key]),
          streamingByKey,
          retryingByKey,
          unseen: omitKey(s.unseen, key),
        };
      });
      // The closed-tab reopen cache must not keep the dead key either.
      forgetClosedTab(key);
      if (tab) {
        // removeTab activates the neighboring tab when the deleted one was active.
        removeTab(engine, sessionId, tab.workspacePath);
      } else {
        set((s) => ({
          active:
            s.active?.sessionId === sessionId && s.active.engine === engine
              ? null
              : s.active,
        }));
      }
    },

    pinSession: async (engine, sessionId, pinned) => {
      try {
        await ipc.pinSession(engine, sessionId, pinned);
        await get().refreshSessions();
        set({ actionError: null });
      } catch (error) {
        set({ actionError: errorText(error) });
      }
    },

    renameSession: async (engine, sessionId, title) => {
      try {
        await ipc.renameSession(engine, sessionId, title);
        await get().refreshSessions();
        set({ actionError: null });
      } catch (error) {
        set({ actionError: errorText(error) });
      }
    },
  };
}
