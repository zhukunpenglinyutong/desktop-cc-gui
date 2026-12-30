import { joinCodexPatches } from "../codex-patches";
import { carryPendingInteractions } from "../pending-interactions";
import type { CodexForkChannel, Message } from "@/lib/ipc";
import { ToolPatchIndex, applyToolPatch, matchesToolOwner, type ToolMessageInput } from "./tool-patches";
import type { ResponseCheckState } from "../response-check";

export { sameToolValue, type ToolMessageInput } from "./tool-patches";

/**
 * Streaming buffers and bySession write helpers. Leaf module: functions are
 * generic over a minimal BySessionSlice so neither this file nor
 * engine-events needs a runtime import of the store itself (no cycles).
 */

export interface QueuedMessage {
  id: string;
  text: string;
  images: string[];
  queuedAt: number;
  /** Computer-use send: the flag rides the queue so the drained turn still
   *  mounts the driver instead of silently running text-only. */
  computerUse?: boolean;
}

/** One step of queue reorder. Directions are relative to the queue card,
 *  which paints newest-first: "up" moves the row toward the top (= later in
 *  send order), "down" toward the composer (= sooner). */
export type QueueMoveDirection = "up" | "down";

export interface SessionState {
  /** The session key alone cannot distinguish identical IDs from different workspaces. */
  historySource?: {
    workspacePath: string;
    remote?: boolean;
    remotePath?: string;
    filePath?: string;
    /** Only a new turn launched here may acquire its first remote route. */
    pendingWorkspaceId?: string;
  };
  messages: Message[];
  /** Older delegation metadata kept outside the paginated message window. */
  subagentHistory: Message[];
  nextBefore: number | null;
  loading: boolean;
  /** Ownership of an explicit history reload; live updates retain it until completion. */
  historyReloadId?: number;
  /** First-page/pagination read still owned by this particular cached entry. */
  historyReadId?: number;
  /** Final receipts for calls outside the loaded window while a page is in flight. */
  historyReceipts?: ReadonlyMap<string, ToolMessageInput>;
  /** Reload history on reopen. Pending controls and unsent input can outlive it. */
  historyEvicted?: boolean;
  /** An oversized pre-ACK batch lost deltas. Retry when the session is idle,
   * even if a queued send took over before the recovery microtask ran. */
  recoverEarlyHistory?: boolean;
  streaming: boolean;
  /** Local identity of an observed turn (no optimistic user row on this client). */
  observedTurn?: number;
  /** Epoch ms when the current streaming turn began; drives the tail
   * indicator's elapsed timer so it survives the indicator's unmount/remount
   * cycle (idle ↔ growing) instead of restarting from 0 every pause. */
  turnStartedAt: number | null;
  activeModel?: string | null;
  /** The model id this app last SENT for the session — the request side.
   *  `activeModel` also takes what the engine reported RUNNING, and a gateway
   *  may rename that id (e.g. a `-code` SKU suffix); the launch model is
   *  resolved from this record so a served name never becomes a request
   *  (see resolveLaunchModel, #1554). */
  requestedModel?: string | null;
  /** The model id the ENGINE last reported RUNNING. That is response-side
   *  evidence — a gateway may rename it — so the launch resolver refuses to
   *  start a turn with it even when it is the only name a session has left
   *  (see resolveLaunchModel, #1554). */
  reportedModel?: string | null;
  activeEffort?: string | null;
  /** In-app channel this session runs; spawn injects its env. */
  activeProvider?: string | null;
  /** Local request order handles reversed ACKs. Commit order guards older scans. */
  providerChoice?: { requested: number; committed: number };
  /** Requested vs served model/effort for the run in flight: the `launch`
   *  event opens it, `served` events fill the response side. Null outside a
   *  checked turn (reset on send and by the next launch). */
  responseCheck?: ResponseCheckState | null;
  /** Whether the current local turn was launched with 电脑操控. */
  activeComputerUse?: boolean;
  /** The local launch that owns Esc. A retry or observer can share its session. */
  computerUseRunId?: string;
  /** Newest single report: the context meter reads occupancy from it. */
  usage: unknown;
  /** Running total of the reply in flight (sum of its reports), so the tail
   *  indicator counts this reply instead of showing one request's slice. */
  turnUsage: unknown;
  /** Bounded terminal-run history; late events must not revive a finished turn. */
  settledRunIds?: string[];
  /** Only this automatic continuation may finish during a local handoff. */
  resumedRunId?: string;
  error: string | null;
  /** Only valid for the matching error from this failed turn. */
  codexProviderConflict?: {
    message: string;
    channel: CodexForkChannel;
    restored?: { text: string; images: string[] };
  };
  /** Keep the warning and queued prompts through a late terminal event. */
  deliveryUncertain?: boolean;
  /** Live provider-retry progress for the running turn ("重试中 2/5"). The
   * CLI is backing off and will re-issue the request, so this is progress,
   * not a failure: it clears on the next content event or when the turn
   * settles. `null` when nothing is being retried. */
  retry: { attempt: number; max: number; message: string } | null;
  /** Context compaction in progress. `automatic` means the engine started it
   *  mid-turn (omp rpc-ui `auto_compaction_*`) and the engine's own events
   *  clear it; a compaction we send ourselves keeps `automatic: false` and is
   *  cleared when the compact turn settles. `trigger` records who asked for
   *  ours: the composer action ("manual") or the per-session usage threshold
   *  ("threshold"); it only labels the indicator and never gates cleanup. */
  compaction:
    | { automatic: boolean; startedAt: number; trigger?: "manual" | "threshold" }
    | null;
  /** Messages typed while a turn streams; sent FIFO when the turn ends. */
  queue: QueuedMessage[];
  /** Set by interrupt(): the next "done" settles the turn but must not
   * auto-drain the queue — pressing stop is not "go on to the next". */
  interrupted: boolean;
  /** Deferred plan the user explicitly reopened from its timeline card
   *  (`"${planId}:${revision}"`): the approval dock mounts for it again.
   *  Pure UI state — the backend record stays `deferred` either way. */
  planReviewResume: string | null;
}

export const EMPTY_SESSION: SessionState = {
  messages: [],
  subagentHistory: [],
  nextBefore: null,
  loading: false,
  streaming: false,
  turnStartedAt: null,
  activeModel: null,
  requestedModel: null,
  reportedModel: null,
  activeEffort: null,
  activeProvider: null,
  responseCheck: null,
  usage: null,
  turnUsage: null,
  error: null,
  retry: null,
  compaction: null,
  queue: [],
  interrupted: false,
  planReviewResume: null,
};

/** The model one session runs with, most specific first:
 *
 *  1. the tab's own pick (an explicit choice for this session),
 *  2. what the engine reported running for this session,
 *  3. the model this session's history was written with,
 *  4. the engine default (new chats, sessions with no history yet).
 *
 * Used for event-stamped rows and the SDK's session report. The composer
 * and launch paths share resolveLaunchModel so a served id stays display-only.
 */
export function resolveSessionModel(
  tab: { engine: string; model?: string } | null | undefined,
  session: Pick<SessionState, "activeModel" | "messages"> | undefined,
  engineDefault?: string,
): string | undefined {
  if (!tab) return engineDefault;
  if (tab.model) return tab.model;
  if (session?.activeModel) return session.activeModel;
  const messages = session?.messages;
  if (messages) {
    for (let i = messages.length - 1; i >= 0; i--) {
      const model = messages[i].model;
      if (model) return model;
    }
  }
  return engineDefault;
}

/** The model id a send launches with: the tab's explicit pick, else the id
 *  this session actually sent last time, else the engine default.
 *
 *  Deliberately not `resolveSessionModel`: that chain falls back to what the
 *  engine REPORTED running and to the model a history row was stamped with,
 *  and both are response-side evidence. A gateway that renames the model
 *  (the `-code` suffix in #1554) would otherwise be fed back as the next
 *  `--model`, so every turn after the rename asks the relay for an id its
 *  model list does not have, and the CLI retries until the turn fails.
 *  Continuing a conversation still keeps that conversation's model — from
 *  the request-side record, which is spelled the way the picker spells it. */
export function resolveLaunchModel(
  tab: { engine: string; model?: string } | null | undefined,
  session: Pick<SessionState, "requestedModel"> | undefined,
  engineDefault?: string,
): string | undefined {
  if (!tab) return engineDefault;
  if (tab.model) return tab.model;
  if (session?.requestedModel) return session.requestedModel;
  // A historical row and `activeModel` are display-side evidence. They may
  // contain a gateway's renamed served id, and after a restart there is no
  // runtime marker left to distinguish it from a request selector.
  return engineDefault;
}

/** The reasoning level one session runs with. A native session owns its level
 * in SessionState/database; only a not-yet-created tab may carry a starting
 * override. This prevents stale persisted tab fields from shadowing a newer
 * level recorded by another client. */
export function resolveSessionEffort(
  tab: { engine: string; sessionId?: string | null; effort?: string | null } | null | undefined,
  session: Pick<SessionState, "activeEffort" | "messages"> | undefined,
  engineDefault?: string,
): string | undefined {
  if (!tab) return engineDefault;
  if (tab.sessionId === null && tab.effort) return tab.effort;
  if (session?.activeEffort) return session.activeEffort;
  const messages = session?.messages;
  if (messages) {
    for (let i = messages.length - 1; i >= 0; i--) {
      const effort = messages[i].effort;
      if (effort) return effort;
    }
  }
  return engineDefault;
}

/** The in-app channel one session runs with. A native session owns it in
 * SessionState / session_providers; only a not-yet-created tab may carry a
 * starting override. There is no message-history scan: the transcript does
 * not record the channel. */
export function resolveSessionProvider(
  tab: { engine: string; sessionId?: string | null; provider?: string | null } | null | undefined,
  session: Pick<SessionState, "activeProvider"> | undefined,
  engineDefault?: string,
): string | undefined {
  if (!tab) return engineDefault;
  if (tab.sessionId === null && tab.provider) return tab.provider;
  if (session?.activeProvider) return session.activeProvider;
  return engineDefault;
}

/** Minimal store shape these helpers touch. */
export interface BySessionSlice {
  bySession: Record<string, SessionState>;
}

export type SetFn<T extends BySessionSlice> = (fn: (s: T) => Partial<T>) => void;

/** runId -> sessionKey routing for engine events. Entries are removed when
 * the run settles (done/error) or is interrupted — the map must not grow
 * monotonically over the app's lifetime. */
export const runRouting = new Map<string, string>();

/** Bounded by engine-events. If a closed transcript is evicted, its run
 * can still be explicitly resumed without retaining that transcript. */
export const settledRuns = new Map<string, { kind: "done" | "error"; recovered?: boolean; evictedKey?: string; error?: string; sessionId?: string }>();

// An older backend may allocate a different id after the user has already
// stopped the pending launch. There may no longer be a session to mark.
export function recordTerminal(runId: string, kind: "done" | "error", recovered = false) {
  settledRuns.set(runId, { kind, ...(recovered && { recovered }) });
  if (settledRuns.size > 256) settledRuns.delete(settledRuns.keys().next().value!);
}

export function rememberSettledRun(session: SessionState | undefined, ...runIds: string[]): string[] {
  const recent = new Set(session?.settledRunIds);
  for (const id of runIds) {
    recent.delete(id);
    recent.add(id);
  }
  return [...recent].slice(-32);
}
/** runId -> last activity (stamped at routing, refreshed on each routed
 * event). A run that dies without done/error (engine crash, killed process,
 * an observer that missed the terminal event) never gets its routing entry
 * removed by the settling paths, so each newly routed run reports entries
 * silent for longer than the TTL — bounded, no timer. Silence alone is not
 * death (a long command or a question waiting on the user emits nothing), so
 * a reported run stays routed until the host confirms it is gone. */
const runActivity = new Map<string, number>();
const RUN_ORPHAN_TTL_MS = 30 * 60_000;

/** Route a run to its session key and stamp its activity. Returns the
 * `[runId, sessionKey]` pairs silent past the TTL: orphan candidates, still
 * routed until the caller confirms with the host (reapOrphanedRuns) and
 * drops them via settleOrphanedRuns. */
export function routeRun(runId: string, key: string): Array<[string, string]> {
  runRouting.set(runId, key);
  runActivity.set(runId, Date.now());
  noteSessionActivity(key);
  return staleRuns();
}

/** Refresh a live run's activity stamp on each routed event. */
export function touchRun(runId: string) {
  if (runActivity.has(runId)) runActivity.set(runId, Date.now());
}

/** Forget a settled run (its routing entry is dropped by the settling path). */
export function untrackRun(runId: string) {
  runActivity.delete(runId);
}

/** Retire a route and its orphan-sweep timestamp as a single operation. */
export function retireRunRoute(runId: string) {
  runRouting.delete(runId);
  untrackRun(runId);
}

/** Runs silent past the TTL. One whose routing is already gone has nothing
 * left to settle and is forgotten here. */
function staleRuns(): Array<[string, string]> {
  const now = Date.now();
  const stale: Array<[string, string]> = [];
  for (const [runId, seenAt] of runActivity) {
    if (now - seenAt < RUN_ORPHAN_TTL_MS) continue;
    const key = runRouting.get(runId);
    if (key === undefined) runActivity.delete(runId);
    else stale.push([runId, key]);
  }
  return stale;
}

/** A run may have spoken, moved or settled while the host was checking it.
 * Only a still-silent run can be retired by the sweep. */
export function staleRunKey(runId: string): string | undefined {
  const seenAt = runActivity.get(runId);
  if (seenAt === undefined || Date.now() - seenAt < RUN_ORPHAN_TTL_MS) return undefined;
  return runRouting.get(runId);
}

/** Run ids still routed to this session key. */
export function routedRunsFor(key: string): string[] {
  const runIds: string[] = [];
  for (const [runId, routedKey] of runRouting) {
    if (routedKey === key) runIds.push(runId);
  }
  return runIds;
}

/** Stop owns settlement until its IPC returns, even when a replacement
 * already owns the same session. Neither refresh nor the sweep may take it. */
export const stoppingRuns = new Set<string>();

/** Sends whose ipc.sendMessage has not answered yet. The host does not know
 * their provisional run id, so a liveRuns answer cannot speak for them.
 * Keyed by the pre-send session key; the provisional id finds the send after
 * an early session event moved its route to the native key. */
const unackedSends = new Set<{ key: string; runId: string }>();

/** Register a send that waits for its acknowledgment. Call the returned
 * function once, when the send is acknowledged, fails or is abandoned. */
export function trackUnackedSend(key: string, runId: string): () => void {
  const entry = { key, runId };
  unackedSends.add(entry);
  noteSessionActivity(key);
  return () => {
    unackedSends.delete(entry);
  };
}

/** True while a send to this session still waits for its acknowledgment. */
export function hasUnackedSend(key: string): boolean {
  for (const send of unackedSends) {
    if (send.key === key || runRouting.get(send.runId) === key) return true;
  }
  return false;
}

// Only the latest host check for each session can be accepted. Stop,
// archive and deletion invalidate it even if the session is reused later.
const refreshChecks = new Map<string, { dirty: boolean }>();

export function cancelRefreshCheck(key: string) {
  refreshChecks.delete(key);
}

export function beginRefreshCheck(key: string) {
  const check = { dirty: false };
  refreshChecks.set(key, check);
  const current = () => refreshChecks.get(key) === check;
  return {
    current,
    get dirty() { return check.dirty; },
    finish() {
      if (current()) refreshChecks.delete(key);
    },
  };
}

/** A send, a routed run or an engine event touched this session. */
export function noteSessionActivity(key: string) {
  const check = refreshChecks.get(key);
  if (check) check.dirty = true;
}

/** Mark the pending questions and tool approvals of the given runs (or of
 * every run, without `runIds`) as cancelled: nothing can answer them. */
export function cancelPendingQuestions(messages: Message[], runIds?: readonly string[]): Message[] {
  let changed = false;
  const next = messages.map((message) => {
    const question = message.question;
    if (question?.status !== "pending" || (runIds && !runIds.includes(question.runId))) return message;
    changed = true;
    return {
      ...message,
      question: {
        ...question,
        status: "cancelled" as const,
        ...(question.permission ? { permission: { toolName: question.permission.toolName } } : {}),
      },
    };
  });
  return changed ? next : messages;
}

/** One ordered stream chunk. Thinking and text deltas interleave within a
 * turn (extended thinking resumes between tool calls), so per-kind string
 * buffers would scramble their relative order; parts append in arrival order
 * and merge with the previous part when the kind matches. */
interface StreamPart {
  kind: "delta" | "thinking";
  text: string;
  runId?: string;
  runPhase?: number;
  model?: string | null;
  effort?: string | null;
}
interface PendingStream {
  parts: StreamPart[];
}
/** sessionKey -> ordered stream chunks not yet flushed into rows */
/** Sessions whose run is inside a provider-retry backoff. Kept out of the
 *  store read path on purpose: the delta handlers test this set (O(1)) rather
 *  than reading `bySession` for every streamed token. */
export const retryingKeys = new Set<string>();

const pendingStreams = new Map<string, PendingStream>();
let rafScheduled = false;
let fallbackScheduled = false;

// When an observer sees only text, a trailing compaction and matching prefix
// can mean either the same completed reply or a stale page from a prior turn.
// Show it once. Keep the originals on the marker, since a model event can
// replace live rows. Only a continuation of the same live segment may split it.
type ReplyOverlap = { saved: Message[]; live: Message[]; distance: number };
const tentativeReplies = new WeakMap<Message, ReplyOverlap>();

export function rememberReplyOverlap(marker: Message, overlap: ReplyOverlap) {
  tentativeReplies.set(marker, overlap);
}

function resumeAfterCompaction(messages: Message[], turn: number): Message[] {
  // A historical plan may have loaded after the transcript. Live plan
  // requests settle the segment, which the live check below still enforces.
  let end = messages.length;
  while (end && messages[end - 1].planReview) end--;
  if (!end) return messages;
  const pair = tentativeReplies.get(messages[end - 1]);
  if (!pair) return messages;
  const start = end - pair.distance;
  if (start < 0 || pair.live.some((row, i) => {
    const current = messages[start + i];
    return !current.live || current.observedTurn !== turn || row.observedTurn !== turn ||
      current.runId !== row.runId || (current.runPhase ?? 0) !== (row.runPhase ?? 0) ||
      current.text !== row.text || current.role !== row.role;
  })) return messages;
  const out = messages.slice();
  for (const [i, row] of pair.live.entries()) {
    const current = messages[start + i];
    out.push({ ...row, model: current.model, seq: out[out.length - 1].seq + 1 });
    out[start + i] = current.seq === pair.saved[i].seq ? pair.saved[i] : { ...pair.saved[i], seq: current.seq };
  }
  return out;
}

// Only immutable tool snapshots and their streaming extensions inherit
// these facts. Replacing, merging or paging history starts a fresh scan.
// Starts alone settle the rows without inspecting their sequence numbers.
const toolPrefixes = new WeakMap<Message[], { settled: number; ordered: number }>();

/** Fold stream parts into a private copy of the message list. omp interleaves the
 *  thinking and text channels within ONE assistant message (GLM emits
 *  reasoning deltas between text deltas), so each channel must grow a
 *  single row: appending to the last live row OF THAT ROLE — skipping the
 *  other channel's live row — instead of the last row overall. Text
 *  therefore stays one continuous markdown document (a mid-message split
 *  leaves `**`/backticks unclosed and renders literally) and thinking folds
 *  into one process section. A settled row ends its segment: tool starts
 *  and turn boundaries settle rows, so post-tool text correctly starts a
 *  fresh row. */
export function applyStreamParts(
  messages: Message[],
  parts: StreamPart[],
  model: string | null,
  effort: string | null = null,
  observedTurn?: number,
): Message[] {
  const base = observedTurn != null && parts.some(part => part.text)
    ? resumeAfterCompaction(messages, observedTurn)
    : messages;
  let out = base;
  for (const part of parts) {
    if (!part.text) continue;
    const role = part.kind === "thinking" ? "thinking" : "assistant";
    // A sibling can finish, call tools or take a snapshot between two chunks
    // of the same document. Only a request boundary or our own segment ends it.
    let target = -1;
    for (let i = out.length - 1; i >= 0; i--) {
      const row = out[i];
      if (row.role === "user") break;
      if (row.runId && row.runId !== part.runId) continue;
      if (row.runId !== part.runId || (row.runPhase ?? 0) !== (part.runPhase ?? 0) ||
          row.observedTurn !== observedTurn || !row.live) break;
      if (row.role === role) {
        target = i;
        break;
      }
      if (row.role !== "thinking" && row.role !== "assistant") break;
    }
    if (target >= 0) {
      if (out === messages) out = messages.slice();
      const last = out[target];
      out[target] = { ...last, text: last.text + part.text };
      continue;
    }
    const seq = out.length ? out[out.length - 1].seq + 1 : 1;
    if (out === messages) out = messages.slice();
    // Explicit null on a buffered owner means it supplied no selection. A
    // fallback from a tool/terminal flush might belong to a different run.
    const rowModel = part.model === undefined ? model : part.model;
    const rowEffort = part.effort === undefined ? effort : part.effort;
    out.push({
      seq,
      role,
      text: part.text,
      ts: new Date().toISOString(),
      live: true,
      ...(part.runId ? { runId: part.runId } : {}),
      ...(part.runPhase != null && { runPhase: part.runPhase }),
      ...(observedTurn != null && { observedTurn }),
      ...(role === "assistant" && rowModel && { model: rowModel }),
      ...(role === "assistant" && rowEffort && { effort: rowEffort }),
    });
  }
  if (out !== base) {
    const prefix = toolPrefixes.get(base);
    if (prefix) toolPrefixes.set(out, prefix);
  }
  return out;
}

/** Preserve turn ownership whether a frame, tool, card, history read or
 * terminal event drains the buffered text first. */
export function applyPendingStream(
  session: SessionState,
  pending: PendingStream | null,
  fallbackModel: string | null = null,
  fallbackEffort: string | null = null,
): Message[] {
  if (!pending) return session.messages;
  return applyStreamParts(
    session.messages, pending.parts, fallbackModel, fallbackEffort, session.observedTurn,
  );
}

/** Clear the live flag on every row; identity-preserving when nothing is
 * live. Rows stop growing once their segment is over (tool start, turn end). */
export function settleLiveRows(messages: Message[]): Message[] {
  if (!messages.some((m) => m.live)) return messages;
  return messages.map((m) => (m.live ? { ...m, live: false } : m));
}

/** Settle only the live rows owned by one run, preserving concurrent/history rows. */
export function settleLiveRowsForRun(messages: Message[], runId: string, runPhase = 0): Message[] {
  const owned = (m: Message) => m.live && m.runId === runId && (m.runPhase ?? 0) === runPhase;
  if (!messages.some(owned)) return messages;
  return messages.map(message => owned(message) ? { ...message, live: false } : message);
}

export function bufferStreamPart(
  key: string,
  kind: StreamPart["kind"],
  text: string,
  model: string | null,
  effort: string | null = null,
  runId?: string,
  runPhase?: number,
) {
  const pending: PendingStream = pendingStreams.get(key) ?? { parts: [] };
  const last = pending.parts[pending.parts.length - 1];
  if (last?.kind === kind && last.runId === runId && (last.runPhase ?? 0) === (runPhase ?? 0)) {
    last.text += text;
    if (model) last.model = model;
    if (effort) last.effort = effort;
  } else {
    pending.parts.push({
      kind, text,
      ...(runId && { runId }),
      ...(runPhase != null && { runPhase }),
      ...((runId || model) && { model }),
      ...((runId || effort) && { effort }),
    });
  }
  pendingStreams.set(key, pending);
}

export function updatePendingStreamDisplay(
  key: string, runId: string, runPhase: number, model?: string | null, effort?: string | null,
) {
  const pending = pendingStreams.get(key);
  if (!pending) return;
  for (const part of pending.parts) {
    if (part.runId !== runId || (part.runPhase ?? 0) !== runPhase) continue;
    if (model) part.model = model;
    if (effort) part.effort = effort;
  }
}

/** Pull one session's unflushed stream chunks out of the pending map. Any
 * structural path (tool row, done, error, interrupt) must fold these in —
 * otherwise chunks between the last flush and the structural event land
 * after it, out of order. */
export function drainPending(key: string): PendingStream | null {
  const pending = pendingStreams.get(key) ?? null;
  pendingStreams.delete(key);
  return pending;
}

/** Flush one run's buffered text while leaving concurrent runs queued. */
export function drainPendingRun(session: SessionState, key: string, runId: string, runPhase = 0): Message[] {
  const pending = pendingStreams.get(key);
  if (!pending) return session.messages;
  const owned: StreamPart[] = [];
  const remaining: StreamPart[] = [];
  for (const part of pending.parts) {
    if (part.runId === runId && (part.runPhase ?? 0) === runPhase) owned.push(part);
    else remaining.push(part);
  }
  if (remaining.length) pendingStreams.set(key, { parts: remaining });
  else pendingStreams.delete(key);
  return owned.length
    ? applyPendingStream(session, { parts: owned })
    : session.messages;
}

/** Move unflushed stream chunks when a session's key changes (pending tab
 * adopts its native id), or the next flush resurrects the old key with
 * orphaned content. */
export function migratePendingStream(fromKey: string, toKey: string) {
  if (retryingKeys.delete(fromKey)) retryingKeys.add(toKey);
  const pending = pendingStreams.get(fromKey);
  if (!pending) return;
  pendingStreams.delete(fromKey);
  const existing = pendingStreams.get(toKey);
  pendingStreams.set(
    toKey,
    existing
      ? { parts: [...existing.parts, ...pending.parts] }
      : pending,
  );
}

/** The native per-file join knows call ids and runs. Give it only parents
 * from the same phase, preserving the most recent prompt boundary. */
function joinPhasePatches(rows: Message[], tools: ToolMessageInput[], runId?: string, runPhase = 0) {
  if (!tools.some(tool => tool.text === "apply_patch" && tool.toolCallId?.startsWith("codex:file:"))) return null;
  const indices: number[] = [];
  for (let i = rows.length - 1; i >= 0 && rows[i].role !== "user"; i--) {
    if (rows[i].role === "tool" && matchesToolOwner(rows[i], runId, runPhase)) indices.push(i);
  }
  const candidates = indices.reverse().map(i => rows[i]);
  const joined = joinCodexPatches(candidates, tools, undefined, runId);
  if (!joined) return null;
  const messages = rows.slice();
  indices.forEach((index, i) => { messages[index] = joined.messages[i]; });
  return { messages, remaining: joined.remaining };
}

export function applyHistoryReceipts(rows: Message[], receipts: SessionState["historyReceipts"]): Message[] {
  if (!receipts?.size) return rows;
  const calls = new Map<string, ToolMessageInput[]>();
  const filesByPhase = new Map<number, ToolMessageInput[]>();
  for (const receipt of receipts.values()) {
    if (!receipt.toolCallId) continue;
    const candidates = calls.get(receipt.toolCallId) ?? [];
    candidates.push(receipt);
    calls.set(receipt.toolCallId, candidates);
    if (receipt.text !== "apply_patch") continue;
    const phase = receipt.runPhase ?? 0;
    const group = filesByPhase.get(phase) ?? [];
    group.push(receipt);
    filesByPhase.set(phase, group);
  }
  for (const [phase, tools] of filesByPhase) {
    rows = joinPhasePatches(rows, tools, undefined, phase)?.messages ?? rows;
  }
  return rows.map(row => {
    if (row.role !== "tool" || !row.toolCallId) return row;
    const matches = calls.get(row.toolCallId)?.filter(r => matchesToolOwner(row, r.runId, r.runPhase));
    // An unowned transcript row cannot disambiguate a reused id across runs.
    if (matches?.length !== 1) return row;
    const receipt = matches[0];
    return { ...row, result: receipt.result, ...(receipt.todos && { todos: receipt.todos }) };
  });
}

/** Carry the cached interaction rows only when publishing a finished
 * snapshot. Compaction recovery can restore saved rows under the live tail. */
function publishInteractions(prev: SessionState, messages: Message[]) {
  const tail = prev.messages.at(-1);
  if (prev.observedTurn == null || !tail || (!tail.planReview && !tentativeReplies.has(tail))) {
    carryPendingInteractions(prev.messages, messages);
  }
}

/** Flush and settle preceding stream chunks first, so even a single tool
 * between two deltas keeps its own chronological position. */
export function appendToolMessages<T extends BySessionSlice>(
  set: SetFn<T>,
  key: string,
  batch: ToolMessageInput[],
  model: string | null,
  runId?: string,
  runPhase?: number,
) {
  if (batch.length === 0) return;
  const pending = drainPending(key);
  set((s) => {
    const prev = s.bySession[key] ?? EMPTY_SESSION;
    let messages = applyPendingStream(prev, pending, model);
    const joined = joinPhasePatches(messages, batch, runId, runPhase);
    if (joined) messages = joined.messages;
    const tools = joined?.remaining ?? batch;
    let interactionsIntact = !joined;
    let receipts: Map<string, ToolMessageInput> | undefined;
    const writable = () => {
      if (messages === prev.messages) messages = messages.slice();
    };
    const prefix = toolPrefixes.get(messages);
    const settled = prefix?.settled ?? 0;
    let firstLive: number | undefined;
    // An identified receipt can arrive while the post-tool answer is already
    // growing. Legacy anonymous tool events still mark a segment boundary.
    const toolBoundary = tools.some(tool => !tool.patch || !tool.toolCallId);
    const patches = tools.some((tool) => tool.patch)
      ? new ToolPatchIndex(tools, messages, prefix?.ordered ?? 0, runId, runPhase) : undefined;
    // Settle and index in one pass, reusing the private copy made when a
    // pending stream was drained. Starts alone need no lookup tables.
    for (let i = patches?.start ?? settled; i < messages.length; i++) {
      const message = messages[i];
      if (i >= settled && message.live && (
        (runId && message.runId !== runId) || (message.runPhase ?? 0) !== (runPhase ?? 0) ||
        (!toolBoundary && (message.role === "assistant" || message.role === "thinking"))
      )) {
        firstLive ??= i;
      } else if (i >= settled && message.live) {
        if (message.role === "question" || message.role === "grant") interactionsIntact = false;
        writable();
        messages[i] = { ...message, live: false };
      }
      patches?.add(messages, message, i);
    }
    for (const tool of tools) {
      const { text, path, todos, args, patch, result, partialResult, toolCallId } = tool;
      if (!patch) {
        const message: Message = {
          role: "tool",
          ...(prev.observedTurn != null && { observedTurn: prev.observedTurn }),
          text,
          path: path ?? null,
          ts: new Date().toISOString(),
          seq: messages.length ? messages[messages.length - 1].seq + 1 : 1,
          ...(runId ? { runId } : {}),
          ...(runPhase != null && { runPhase }),
          ...(toolCallId ? { toolCallId } : {}),
          ...(todos ? { todos } : {}),
          ...(args !== undefined ? { args } : {}),
          ...(result !== undefined ? { result } : {}),
        };
        writable();
        patches?.add(messages, message, messages.length);
        messages.push(message);
        continue;
      }
      const targets = patches?.targets(messages, tool);
      if (!targets) {
        // A late final receipt can belong to a row outside loaded history.
        if (toolCallId && prev.loading && prev.historyReadId != null && !partialResult && result !== undefined) {
          receipts ??= new Map(prev.historyReceipts);
          const receiptKey = JSON.stringify([runId, runPhase ?? 0, toolCallId]);
          receipts.set(receiptKey, runId ? { ...tool, runId, runPhase } : tool);
          // A normal history read fetches at most 100 rows.
          if (receipts.size > 100) receipts.delete(receipts.keys().next().value!);
        }
        continue;
      }
      for (const index of targets) {
        const message = messages[index];
        // Only legacy equal-seq expansion can add rows outside the index.
        if (targets.length > 1 && !matchesToolOwner(message, runId, runPhase)) continue;
        const updated = applyToolPatch(message, tool);
        if (updated === messages[index]) continue;
        writable();
        messages[index] = updated;
      }
    }
    // The verified sequence prefix never extends beyond the settled rows.
    toolPrefixes.set(messages, {
      settled: firstLive ?? messages.length,
      ordered: patches ? (patches.ordered ? firstLive ?? messages.length : 0) : prefix?.ordered ?? 0,
    });
    if (messages === prev.messages && !receipts) return s;
    // A legacy tied seq can patch more than the matching tool row.
    if (interactionsIntact && patches?.ordered !== false) publishInteractions(prev, messages);
    const next = { ...prev, messages, ...(receipts && { historyReceipts: receipts }) };
    return { bySession: { ...s.bySession, [key]: next } } as Partial<T>;
  });
}

export function patchSession<T extends BySessionSlice>(
  set: SetFn<T>,
  key: string,
  patch: Partial<SessionState>,
) {
  set((s) => ({
    bySession: {
      ...s.bySession,
      [key]: { ...(s.bySession[key] ?? EMPTY_SESSION), ...patch },
    },
  }) as Partial<T>);
}

export function flushPendingStreams<T extends BySessionSlice>(set: SetFn<T>) {
  if (pendingStreams.size === 0) return;
  set((s) => {
    const bySession = { ...s.bySession };
    for (const [key, pending] of pendingStreams) {
      const prev = bySession[key] ?? EMPTY_SESSION;
      const messages = applyPendingStream(prev, pending);
      publishInteractions(prev, messages);
      bySession[key] = { ...prev, messages };
    }
    return { bySession } as Partial<T>;
  });
  pendingStreams.clear();
}

export function scheduleDeltaFlush<T extends BySessionSlice>(set: SetFn<T>) {
  // rAF stalls while the webview is occluded or the tab is backgrounded;
  // the timer guarantees buffered deltas still land within ~100ms. The
  // structural paths (tool row / done / error) drain the map directly, so a
  // late fallback flush is a harmless no-op.
  if (!fallbackScheduled) {
    fallbackScheduled = true;
    setTimeout(() => {
      fallbackScheduled = false;
      flushPendingStreams(set);
    }, 100);
  }
  if (rafScheduled) return;
  rafScheduled = true;
  requestAnimationFrame(() => {
    rafScheduled = false;
    flushPendingStreams(set);
  });
}

/** Both the streaming and retrying maps drive sidebar selectors. Keep
 * the original reference when a repeat event leaves the flag unchanged. */
export function setSessionFlag(
  rec: Record<string, true>,
  key: string,
  on: boolean,
): Record<string, true> {
  const has = rec[key] === true;
  if (has === on) return rec;
  const next = { ...rec };
  if (on) next[key] = true;
  else delete next[key];
  return next;
}

/** Carry a flag across a pending-to-native session key migration. */
export function moveSessionFlag(
  rec: Record<string, true>,
  fromKey: string,
  toKey: string,
): Record<string, true> {
  if (rec[fromKey] !== true || fromKey === toKey) return rec;
  const next = { ...rec };
  delete next[fromKey];
  next[toKey] = true;
  return next;
}
