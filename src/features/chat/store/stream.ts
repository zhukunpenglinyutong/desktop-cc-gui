import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { joinCodexPatches } from "../codex-patches";
import { claudeTaskReports, taskControl } from "../components/agent-task-steps/subagent-protocol";
import type { Message, TodosPayload } from "@/lib/ipc";
import type { ResponseCheckState } from "../response-check";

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

export type SendOwner = Readonly<{ turnId: string; requestedRunId: string }>;

export interface SessionState {
  /** Follows the optimistic turn across native session adoption and late ACKs. */
  sendOwner?: SendOwner;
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
  /** User intent survives automatic follow-ups, including after a rejected Stop. */
  queuePaused?: boolean;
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
export const settledRuns = new Map<string, { kind: "done" | "error"; owner?: SendOwner; recovered?: boolean; evictedKey?: string; error?: string; sessionId?: string }>();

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
const routeOwners = new Map<string, SendOwner>();
let observedGeneration = 0;

/** A route can change keys without changing owners. A reused id cannot. */
export function runOwner(runId: string): SendOwner | undefined {
  if (!runRouting.has(runId)) return;
  let owner = routeOwners.get(runId);
  if (!owner) {
    owner = { turnId: `observed-${++observedGeneration}`, requestedRunId: runId };
    routeOwners.set(runId, owner);
  }
  return owner;
}
const RUN_ORPHAN_TTL_MS = 30 * 60_000;

/** Route a run to its session key and stamp its activity. Returns the
 * `[runId, sessionKey]` pairs silent past the TTL: orphan candidates, still
 * routed until the caller confirms with the host (reapOrphanedRuns) and
 * drops them via settleOrphanedRuns. */
export function routeRun(runId: string, key: string, owner = runOwner(runId)): Array<[string, string]> {
  if (owner) routeOwners.set(runId, owner);
  else routeOwners.delete(runId);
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
  routeOwners.delete(runId);
}

/** Runs silent past the TTL. One whose routing is already gone has nothing
 * left to settle and is forgotten here. */
function staleRuns(): Array<[string, string]> {
  const now = Date.now();
  const stale: Array<[string, string]> = [];
  for (const [runId, seenAt] of runActivity) {
    if (now - seenAt < RUN_ORPHAN_TTL_MS) continue;
    const key = runRouting.get(runId);
    if (key === undefined) untrackRun(runId);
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
}
interface PendingStream {
  model: string | null;
  effort?: string | null;
  parts: StreamPart[];
}
/** sessionKey -> ordered stream chunks not yet flushed into rows */
const pendingStreams = new Map<string, PendingStream>();
let rafScheduled = false;
let fallbackScheduled = false;

// Text-only flushes share one structural snapshot as long as the growing
// reply keeps its summary/visibility state. Never retain a chain of copies.
const textGrowthBase = new WeakMap<Message[], Message[]>();
const replyFacts = new WeakMap<Message, number>();
const NON_BLANK = 1;
const HAS_CONTENT = 2;

function textFacts(text: string): number {
  return (/\S/.test(text) ? NON_BLANK : 0) |
    (/[\p{L}\p{N}\p{Extended_Pictographic}]/u.test(text) ? HAS_CONTENT : 0);
}

function replyFactsOf(message: Message): number {
  let facts = replyFacts.get(message);
  if (facts === undefined) {
    facts = textFacts(message.text);
    replyFacts.set(message, facts);
  }
  return facts;
}

export function assistantHasContent(message: Message): boolean {
  // Placeholder segments such as "·" should not break up a tool group.
  return Boolean(replyFactsOf(message) & HAS_CONTENT);
}

export function historyBeforeTextGrowth(messages: Message[]): Message[] {
  return textGrowthBase.get(messages) ?? messages;
}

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

/** Fold stream parts into the message list in place. omp interleaves the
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
  let out = observedTurn != null && parts.some(part => part.text)
    ? resumeAfterCompaction(messages, observedTurn)
    : messages;
  let sameStructure = out === messages;
  for (const part of parts) {
    if (!part.text) continue;
    const role = part.kind === "thinking" ? "thinking" : "assistant";
    // Scan back over live rows (the other channel) to this channel's row;
    // stop at the first settled row — everything before it is history.
    let target = -1;
    for (let i = out.length - 1; i >= 0; i--) {
      if (out[i].role === AGENT_STATUS_ROLE) continue;
      if (out[i].live && out[i].observedTurn === observedTurn) {
        if (out[i].role === role) {
          target = i;
          break;
        }
      } else {
        break;
      }
    }
    if (target >= 0) {
      if (out === messages) out = messages.slice();
      const last = out[target];
      const grown = { ...last, text: last.text + part.text };
      if (role === "assistant") {
        const before = replyFactsOf(last);
        const after = before === (NON_BLANK | HAS_CONTENT) ? before : before | textFacts(last.text.slice(-1) + part.text);
        if (before !== after) sameStructure = false;
        replyFacts.set(grown, after);
      }
      out[target] = grown;
      continue;
    }
    const seq = out.length ? out[out.length - 1].seq + 1 : 1;
    sameStructure = false;
    if (out === messages) out = messages.slice();
    out.push({
      seq,
      role,
      text: part.text,
      ts: new Date().toISOString(),
      live: true,
      ...(observedTurn != null && { observedTurn }),
      ...(role === "assistant" ? { model, effort } : {}),
    });
  }
  if (sameStructure && out !== messages) textGrowthBase.set(out, historyBeforeTextGrowth(messages));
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
    session.messages, pending.parts, pending.model ?? fallbackModel,
    pending.effort ?? fallbackEffort, session.observedTurn,
  );
}

/** Clear the live flag on every row; identity-preserving when nothing is
 * live. Rows stop growing once their segment is over (tool start, turn end). */
export function settleLiveRows(messages: Message[]): Message[] {
  if (!messages.some((m) => m.live)) return messages;
  return messages.map((m) => (m.live ? { ...m, live: false } : m));
}

export function bufferStreamPart(
  key: string,
  kind: StreamPart["kind"],
  text: string,
  model: string | null,
  effort: string | null = null,
) {
  const pending = pendingStreams.get(key) ?? { model, effort, parts: [] };
  if (!pending.model && model) pending.model = model;
  if (!pending.effort && effort) pending.effort = effort;
  const last = pending.parts[pending.parts.length - 1];
  if (last?.kind === kind) last.text += text;
  else pending.parts.push({ kind, text });
  pendingStreams.set(key, pending);
}

export function updatePendingStreamModel(key: string, model: string) {
  const pending = pendingStreams.get(key);
  if (pending) {
    pending.model = model;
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

/** Move unflushed stream chunks when a session's key changes (pending tab
 * adopts its native id), or the next flush resurrects the old key with
 * orphaned content. */
export function migratePendingStream(fromKey: string, toKey: string) {
  const pending = pendingStreams.get(fromKey);
  if (!pending) return;
  pendingStreams.delete(fromKey);
  const existing = pendingStreams.get(toKey);
  pendingStreams.set(
    toKey,
    existing
      ? { model: existing.model ?? pending.model, parts: [...existing.parts, ...pending.parts] }
      : pending,
  );
}

export interface ToolMessageInput {
  receiptOrder?: number;
  text: string;
  path?: string | null;
  todos?: TodosPayload | null;
  args?: unknown;
  patch?: boolean;
  result?: unknown;
  partialResult?: boolean;
  /** The engine's id for the call. A result patch pairs to its call on this
   *  rather than on the tool name, which collides across parallel calls of
   *  the same tool (four `TaskCreate` in one batch all share a name). */
  toolCallId?: string | null;
}

export function applyHistoryReceipts(rows: Message[], receipts: SessionState["historyReceipts"]): Message[] {
  if (!receipts?.size) return rows;
  rows = joinCodexPatches(rows, [...receipts.values()])?.messages ?? rows;
  return rows.map(row => {
    const receipt = row.role === "tool" && row.toolCallId && receipts.get(row.toolCallId);
    if (!receipt) return row;
    return { ...row, result: receipt.result, receiptOrder: receipt.receiptOrder, ...(receipt.todos && { todos: receipt.todos }) };
  });
}

export function sameToolValue(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  const pending: Array<[unknown, unknown]> = [[left, right]];
  const seen = new WeakMap<object, object>();
  while (pending.length) {
    const [current, incoming] = pending.pop()!;
    if (Object.is(current, incoming)) continue;
    if (!current || !incoming || typeof current !== "object" || typeof incoming !== "object") return false;
    const prototype = Object.getPrototypeOf(current);
    if (prototype !== Object.getPrototypeOf(incoming)) return false;
    if (Array.isArray(current)) {
      if (current.length !== (incoming as unknown[]).length) return false;
    } else if (prototype !== Object.prototype && prototype !== null) {
      return false;
    }
    const previous = seen.get(current);
    if (previous) {
      if (previous !== incoming) return false;
      continue;
    }
    seen.set(current, incoming);
    const keys = Object.keys(current);
    if (keys.length !== Object.keys(incoming).length) return false;
    for (const key of keys) {
      if (!Object.hasOwn(incoming, key)) return false;
      pending.push([(current as Record<string, unknown>)[key], (incoming as Record<string, unknown>)[key]]);
    }
  }
  return true;
}

// Historical receipt orders are transcript row numbers. Start live events
// above that range so the first patch after opening a long transcript sorts
// after its history, even though the engine seq restarts on every run.
let liveReceiptOrder = 2 ** 32;
export function nextReceiptOrder(): number {
  return ++liveReceiptOrder;
}

function captureTaskTarget(row: Message, history: Message[], messages: Message[]) {
  const control = taskControl(row);
  if (!control?.id || row.claudeStopTarget || row.result != null) return;
  // The batch is mutable. Give the graph's identity cache a stable snapshot.
  const reports = claudeTaskReports([...history, ...messages]);
  const matches = reports.byTaskId.get(control.id)?.filter(report =>
    report.state === "active" && (!control.runId || report.runId === control.runId));
  if (matches?.length !== 1) return;
  const { id, runId, toolCallId, generation } = matches[0];
  if (!toolCallId || reports.ambiguousCalls.has(toolCallId)) return;
  row.claudeStopTarget = { taskId: id, runId, toolCallId, generation };
}

/** Flush and settle preceding stream chunks first, so even a single tool
 * between two deltas keeps its own chronological position. */
export function appendToolMessages<T extends BySessionSlice>(
  set: SetFn<T>,
  key: string,
  batch: ToolMessageInput[],
  model: string | null,
) {
  if (batch.length === 0) return;
  const pending = drainPending(key);
  set((s) => {
    const prev = s.bySession[key] ?? EMPTY_SESSION;
    let messages = applyPendingStream(prev, pending, model);
    const joined = joinCodexPatches(messages, batch);
    if (joined) messages = joined.messages;
    const tools = joined?.remaining ?? batch;
    let receipts: Map<string, ToolMessageInput> | undefined;
    const writable = () => {
      if (messages === prev.messages) messages = messages.slice();
    };
    let liveRowsSettled = false;
    const hasResults = tools.some((tool) => tool.patch && tool.result !== undefined);
    const emptyTools = new Map<string, { indices: number[]; cursor: number }>();
    const indicesBySeq = new Map<number, number[]>();
    let lastSeq = -Infinity;
    const toolIndices: number[] = [];
    const resultTargets = new Map<string, { scanned: number; index: number }>();
    /** tool call id -> row index. An engine that reports ids lets a result
     *  patch land on its own call; the name+watermark scan below is the
     *  fallback for engines that do not. */
    const callRows = new Map<string, number>();
    for (const tool of tools) {
      if (tool.patch && tool.toolCallId) callRows.set(tool.toolCallId, -1);
      if (tool.patch && tool.result === undefined) emptyTools.set(tool.text, { indices: [], cursor: 0 });
    }
    const hasPatches = hasResults || emptyTools.size > 0;
    const indexSeq = (seq: number, index: number) => {
      const indices = indicesBySeq.get(seq);
      if (indices) indices.push(index);
      else indicesBySeq.set(seq, [index]);
    };
    const indexMessage = (message: Message, index: number) => {
      // Strictly increasing seqs make the target unique. Only pay for a
      // full seq index if we must support legacy patches across equal seqs.
      const seq = message.seq;
      if (indicesBySeq.size || !(seq > lastSeq)) {
        if (!indicesBySeq.size) {
          for (let i = 0; i < index; i++) indexSeq(messages[i].seq, i);
        }
        indexSeq(seq, index);
      }
      lastSeq = seq;
      if (message.role !== "tool") return;
      if (hasResults) toolIndices.push(index);
      if (message.toolCallId && callRows.has(message.toolCallId)) callRows.set(message.toolCallId, index);
      if (message.args == null) emptyTools.get(message.text)?.indices.push(index);
    };
    // Index patches without settling live text. A new tool call below ends the
    // conversational segment; a receipt for an existing call does not.
    for (let i = 0; i < messages.length; i++) {
      const message = messages[i];
      if (hasPatches) indexMessage(message, i);
    }
    for (const tool of tools) {
      const { text, path, todos, args, patch, result, partialResult, toolCallId } = tool;
      const receiptOrder = tool.receiptOrder ?? nextReceiptOrder();
      if (!patch) {
        if (!liveRowsSettled) {
          messages = settleLiveRows(messages);
          liveRowsSettled = true;
        }
        const message: Message = {
          role: "tool",
          receiptOrder,
          ...(prev.observedTurn != null && { observedTurn: prev.observedTurn }),
          text,
          path: path ?? null,
          ts: new Date().toISOString(),
          seq: messages.length ? messages[messages.length - 1].seq + 1 : 1,
          ...(toolCallId ? { toolCallId } : {}),
          ...(todos ? { todos } : {}),
          ...(args !== undefined ? { args } : {}),
          ...(result !== undefined ? { result: partialResult && result && typeof result === "object"
            ? { ...(result as Record<string, unknown>), partialResult: true } : result } : {}),
        };
        captureTaskTarget(message, prev.subagentHistory ?? [], messages);
        writable();
        if (hasPatches) indexMessage(message, messages.length);
        messages.push(message);
        continue;
      }
      let target = -1;
      if (toolCallId) {
        target = callRows.get(toolCallId) ?? -1;
        // An explicit but unknown id is not permission to patch a same-name
        // call. This can be a late receipt for a row outside loaded history.
        if (target < 0) {
          if (prev.loading && prev.historyReadId != null && !partialResult && result !== undefined) {
            receipts ??= new Map(prev.historyReceipts);
            receipts.set(toolCallId, { ...tool, receiptOrder });
            // A normal history read fetches at most 100 rows.
            if (receipts.size > 100) receipts.delete(receipts.keys().next().value!);
          }
          continue;
        }
      }
      // Command output can only update its original call, even if that row
      // is missing from the loaded history.
      if (target < 0 && partialResult) continue;
      if (target < 0 && result !== undefined) {
        const cached = resultTargets.get(text);
        target = cached?.index ?? -1;
        for (let offset = toolIndices.length - 1; offset >= (cached?.scanned ?? 0); offset--) {
          const index = toolIndices[offset];
          if (!text || messages[index].text.includes(text)) {
            target = index;
            break;
          }
        }
        resultTargets.set(text, { scanned: toolIndices.length, index: target });
      } else if (target < 0) {
        const queue = emptyTools.get(text);
        if (queue) {
          while (queue.cursor < queue.indices.length && messages[queue.indices[queue.cursor]].args != null) {
            queue.cursor++;
          }
          target = queue.indices[queue.cursor] ?? -1;
        }
      }
      if (target < 0) continue;
      for (const index of indicesBySeq.get(messages[target].seq) ?? [target]) {
        const message = messages[index];
        // Legacy histories with duplicate sequence numbers share argument
        // patches and plain text that fills an empty row. Never copy a
        // structured receipt across ids or overwrite another call's result.
        if (toolCallId && message.toolCallId !== toolCallId && result !== undefined &&
            (partialResult || typeof result !== "string" || message.result !== undefined)) continue;
        const patchFields = result !== undefined
          ? { result: partialResult && result && typeof result === "object"
              ? { ...(result as Record<string, unknown>), partialResult: true } : result, ...(todos ? { todos } : {}) }
          : {
              path: path ?? message.path,
              ...(todos ? { todos } : {}),
              ...(args !== undefined ? { args } : {}),
            };
        if (Object.entries(patchFields).every(([field, value]) => sameToolValue(message[field as keyof Message], value))) continue;
        writable();
        const updated = { ...message, ...patchFields };
        if (result !== undefined) updated.receiptOrder = receiptOrder;
        else if (args !== undefined && !taskControl(message)?.id) {
          captureTaskTarget(updated, prev.subagentHistory ?? [], messages);
        }
        messages[index] = updated;
      }
    }
    if (messages === prev.messages && !receipts) return s;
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
      bySession[key] = {
        ...prev,
        messages: applyPendingStream(prev, pending),
      };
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
