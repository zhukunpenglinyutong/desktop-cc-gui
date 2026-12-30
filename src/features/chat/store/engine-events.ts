import { type SessionMeta } from "@/lib/ipc";
import type { EngineEventPayload } from "@/lib/events";
import { ownsComputerUse, releaseComputerUseIfIdle } from "./computer-use";
import { sessionKey } from "./persistence";
import { ambiguousEventSource } from "./session-utils";
import {
  appendToolMessages,
  drainPendingRun,
  EMPTY_SESSION,
  retireRunRoute,
  stoppingRuns,
  noteSessionActivity,
  patchSession,
  routeRun,
  runRouting,
  settledRuns,
  recordTerminal,
  retryingKeys,
  setSessionFlag,
  touchRun,
  type ToolMessageInput,
} from "./stream";
import type { ChatStore } from "../store";
import {
  pendingRuns,
  bufferedEarlyEvents,
  scheduleIncompleteHistoryReload,
  bufferEarlyEvent,
  awaitingOwner,
  dispatchNormalized,
  filterInternalFrameDelta,
  flushInternalFrameDelta,
  registerPendingRunLifecycle,
  bindRunLifecycle,
  finishRunLifecycle,
  unregisterRunLifecycle,
} from "./engine-lifecycle";
import {
  readRunDisplay,
  applyModelDisplay,
  applyEffortDisplay,
  onLaunch,
  onServed,
  onDelta,
  onThinking,
  onMessage,
  onRetry,
  clearRetry,
  onCompaction,
} from "./engine-display";
import {
  onPermissionDenied,
  onQuestion,
  onQuestionSettled,
  onPlanDraft,
  onPlanReview,
  onPlanReviewSettled,
  patchGrantBySeq,
  patchQuestionByRequestId,
  patchQuestionBySeq,
} from "./engine-cards";
import {
  interruptingRunTerminals,
  onUsage,
  onDone,
  onWarn,
  onError,
  uncertainOpenCodeResult,
  beginRunIdentity,
  hasOtherActiveRun,
  runDisplayPhase,
  reapOrphanedRuns,
  settleOrphanedRuns,
  dropRunUsage,
} from "./engine-terminal";
import {
  firstLineTitle,
  optimisticMeta,
  upsertSessionMetaInto,
  onSession,
} from "./engine-session";
import * as notices from "@/lib/notifications";

/**
 * Engine-event handling: the main loop resolves each event's session key and
 * dispatches to one handler per event kind. Store-agnostic apart from the
 * ChatStore type (type-only import, so no runtime cycle with store.ts);
 * everything the handlers need arrives through EngineEventDeps.
 */

/** Plan-review events ride the same run envelope, but the kind union in
 *  src/lib/events.ts is transport-owned (integration lead edits it), so the
 *  chat side widens the payload type locally. Unknown kinds are ignored. */
export type ChatEngineEvent = Omit<EngineEventPayload, "kind"> & {
  kind:
    | EngineEventPayload["kind"]
    | "plan_draft"
    | "plan_review"
    | "plan_review_settled";
};

export interface EngineEventDeps {
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void;
  get: () => ChatStore;
  /** After a turn ends, send the oldest queued message for that session. */
  drainQueue: (key: string) => void;
  /** Flag a finished background session for the sidebar's unseen dot. */
  markUnseenIfBackground: (key: string) => void;
  /** Insert/bump a freshly created session in the sidebar list cache. */
  upsertSessionMeta: (meta: SessionMeta) => void;
  /** Re-fetch the latest token usage from session history for the given session key. */
  refreshSessionUsage?: (key: string) => Promise<void>;
  /** Re-read recent status deliveries after a turn settles. */
  refreshSubagentStatus?: (key: string) => void;
  /** Stop a pending status retry as soon as another run starts. */
  cancelSubagentStatusRefresh?: (key: string) => void;
  /** After a turn settles: feeds the background memory review's turn counter
   *  (features/bots/memory-review.ts). Optional so tests can drive the router
   *  without the memory feature. */
  turnSettled?: (key: string) => void;
}

// Keep notifications at the store boundary. Importing the notifier in
// each handler would introduce dependencies back into the chat store.
export type EventNotifications = Pick<
  typeof notices,
  "notifyTurnComplete" | "notifyInterrupted" | "notifyTurnError" |
  "notifyQuestion" | "notifyPlanReview" | "notifyPermissionRequest"
>;

export {
  filterInternalFrameDelta, flushInternalFrameDelta, registerPendingRunLifecycle,
  bindRunLifecycle, finishRunLifecycle, unregisterRunLifecycle,
  firstLineTitle, optimisticMeta, upsertSessionMetaInto,
  dropRunUsage, reapOrphanedRuns, settleOrphanedRuns, interruptingRunTerminals,
  patchGrantBySeq, patchQuestionByRequestId, patchQuestionBySeq,
  beginRunIdentity, runDisplayPhase, hasOtherActiveRun, onWarn, uncertainOpenCodeResult,
};

// Retain terminal run identities after routing is removed. A delayed retry
// can otherwise fall back to sessionId and masquerade as a new observed run.
// Bound this history; real new turns always carry a fresh runId.
// Exported like runRouting so tests can reset it — reusing one runId across
// tests would otherwise leak the previous test's terminal state.
export { settledRuns };

export function replayUnclaimedEvents(deps: EngineEventDeps): void {
  for (const [id, { events }] of [...bufferedEarlyEvents]) {
    if (events.some(e => e.sessionId) && !events.some(awaitingOwner)) {
      replayBufferedEngineEvents(id, deps);
    }
  }
}

/** Replay in arrival order once the ACK identifies the owner or rules out a local send. */
export function replayBufferedEngineEvents(runId: string, deps: EngineEventDeps): void {
  const batch = bufferedEarlyEvents.get(runId);
  if (!batch) return;
  bufferedEarlyEvents.delete(runId);
  const originalKey = runRouting.get(runId);
  const native = batch.events.find(e => e.sessionId);
  // A foreign launch can precede its session id. Resolve that prefix before
  // replay so an unrelated pending send cannot buffer the same prefix again.
  if (!originalKey && native) {
    for (let i = 0; i < batch.events.length && !batch.events[i].sessionId; i++) {
      batch.events[i] = { ...batch.events[i], sessionId: native.sessionId };
    }
  }
  // A provisional done and a resumption may both be in this one replay.
  // Let the last event decide whether the session is ready for more input.
  const drains = new Set<string>();
  handleEngineEvents(batch.events, { ...deps, drainQueue: key => { drains.add(key); } });
  for (const key of drains) {
    const session = deps.get().bySession[key];
    if (session && !session.streaming && !session.interrupted && !session.deliveryUncertain &&
        !session.codexProviderConflict && !hasOtherActiveRun(key, "")) {
      deps.drainQueue(key);
    }
  }
  if (!batch.incomplete) return;
  const key = runRouting.get(runId) ?? (native ? sessionKey(native.engine, native.sessionId, "") : originalKey);
  if (key && deps.get().bySession[key]) {
    patchSession(deps.set, key, { historyEvicted: true, recoverEarlyHistory: true });
    scheduleIncompleteHistoryReload(key, deps);
  }
}

/** A CLI that kept running after `done` (a background task was pending) opened
 *  a follow-up turn on its own. The run was settled at `done`, so reopen it:
 *  forget the terminal fact and re-adopt it as running — the follow-up's
 *  events then flow like any live turn and its own `done` settles it again. */
function reopenSettledRun(event: ChatEngineEvent, deps: EngineEventDeps): void {
  // The first resume installs live routing. Replayed resume notifications for
  // that same run must not clear rows or metrics produced since then.
  if (runRouting.has(event.runId)) return;
  const state = deps.get();
  const terminal = settledRuns.get(event.runId);
  const evictedKey = terminal?.evictedKey;
  const key =
    Object.keys(state.bySession).find((candidate) =>
      state.bySession[candidate]?.settledRunIds?.includes(event.runId) ||
      state.bySession[candidate]?.messages.some((message) => message.runId === event.runId),
    ) ?? evictedKey ?? (event.sessionId ? sessionKey(event.engine, event.sessionId, "") : undefined);
  if (!key || state.archivedSessionKeys?.[key]) return;
  // A closed session retains its route on eviction. Deleting it explicitly
  // forgets that route. Only an unseen run may create a new observer here.
  if (terminal && !evictedKey && !state.bySession[key]) return;
  noteSessionActivity(key);
  dropRunUsage(event.runId);
  beginRunIdentity(event.runId, key, true);
  settledRuns.delete(event.runId);
  deps.set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    // Only the follow-up will be in memory. A later tab selection must
    // still read the missing transcript, even after new messages arrive.
    const partial = key === evictedKey && cur.loading;
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          ...(partial && { historyEvicted: true, loading: false, historyReadId: undefined, historyReceipts: undefined }),
          resumedRunId: event.runId,
          settledRunIds: (cur.settledRunIds ?? []).filter((id) => id !== event.runId),
        },
      },
    };
  });
  adoptObservedRun(event, key, deps);
}

// A background follow-up can reuse a run id, so each adoption gets its own turn.
let nextObservedTurn = 0;

/** Mark a session running off an event of a turn this client never sent: the
 *  phone watching the desktop's run, or the desktop watching the phone's.
 *  Routes the run first so Stop and the orphan sweep reach it, then lifts the
 *  two flags the composer / sidebar / tab dots read. */
function adoptObservedRun(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  deps.cancelSubagentStatusRefresh?.(key);
  const newOwner = !runRouting.has(event.runId);
  beginRunIdentity(event.runId, key);
  if (newOwner) {
    void reapOrphanedRuns(deps.set, routeRun(event.runId, key));
  }
  const cur = deps.get().bySession[key];
  if (newOwner && cur?.streaming) {
    patchSession(deps.set, key, { responseCheck: null, turnUsage: null });
  }
  if (!cur?.streaming) {
    patchSession(deps.set, key, {
      ...(cur ? {} : { historyEvicted: true }),
      ...(event.kind === "turn_resumed" && { resumedRunId: event.runId }),
      streaming: true,
      interrupted: false,
      observedTurn: ++nextObservedTurn,
      responseCheck: null,
      turnUsage: null,
      turnStartedAt: cur?.turnStartedAt ?? Date.now(),
    });
  }
  if (!deps.get().streamingByKey[key]) {
    deps.set((s) => ({
      streamingByKey: setSessionFlag(s.streamingByKey, key, true),
    }));
  }
}

function deferEvent(
  event: ChatEngineEvent,
  deps: EngineEventDeps,
  isPlanEvent: boolean,
  isCardSettlement: boolean,
) {
  // Stop owns settlement while the host replies. Its late terminal must
  // never finish or drain a newer send on the same key.
  if (stoppingRuns.has(event.runId) && !isPlanEvent && !isCardSettlement) {
    const captured = interruptingRunTerminals.get(event.runId);
    if (captured && !captured.length && (event.kind === "done" || event.kind === "error")) captured.push(event);
    // The local stop may finish before the server confirms interruption.
    // Keep that diagnostic without settling a replacement turn on the key.
    const key = runRouting.get(event.runId);
    const session = key && deps.get().bySession[key];
    if (key && session && session.interrupted && !session.streaming && uncertainOpenCodeResult(event)) {
      onWarn(event, key, deps);
    }
    return true;
  }
  const stopping = interruptingRunTerminals.get(event.runId);
  if (stopping && (event.kind === "done" || event.kind === "error")) {
    stopping.push(event);
    return true;
  }
  // A resumption or card settlement must never overtake its buffered
  // done/question. Replay removes the buffer before dispatching the batch.
  const early = bufferedEarlyEvents.get(event.runId);
  if (early) {
    bufferEarlyEvent(event);
    if (event.sessionId && !awaitingOwner(event) && !early.events.some(awaitingOwner)) {
      replayBufferedEngineEvents(event.runId, deps);
    }
    return true;
  }
  if (event.kind === "turn_resumed") {
    reopenSettledRun(event, deps);
    return true;
  }
  return false;
}

function acceptAfterTerminal(
  event: ChatEngineEvent,
  settled: "done" | "error",
  isCardSettlement: boolean,
): boolean {
  // EOF stderr/failure can follow Done, and the turn's final usage report
  // can trail either terminal event. Keep those, but never adopt the run
  // again or drain its queue a second time.
  return event.kind === "usage" || isCardSettlement || (settled === "done" && (
    event.kind === "warn" || event.kind === "error" ||
    // A next-turn review can arrive after its plan turn's done.
    event.kind === "plan_draft" || event.kind === "plan_review"
  ));
}

function handleTrailingEvent(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
  state: ChatStore,
) {
  // A usage report trailing the terminal event carries the turn's final
  // occupancy. Re-read it from the transcript instead of patching the
  // settled state — the file can lag the event, and refreshSessionUsage
  // retries briefly for exactly that.
  if (!state.bySession[key]) return;
  if (event.kind === "usage") {
    if (!state.bySession[key].streaming) {
      void deps.refreshSessionUsage?.(key)?.catch(() => {});
    }
  } else if (
    (event.kind === "warn" || event.kind === "error") &&
    !state.bySession[key]?.streaming
  ) {
    // Shutdown diagnostics remain visible, but cannot restart a turn or
    // overwrite a newer turn's state.
    onWarn(event, key, deps);
  }
}

// Keep a fixed-size, no-false-negative history after the detailed terminal
// registries evict old runs. A Bloom filter bounds memory for the process
// lifetime; its rare false positives can only suppress an event whose opaque
// run id collides, while an explicit turn_resumed installs live routing and
// takes precedence over the tombstone.
const SETTLED_TOMBSTONE_BITS = 1 << 23;
const SETTLED_TOMBSTONE_MASK = SETTLED_TOMBSTONE_BITS - 1;
const settledRunTombstones = new WeakMap<EngineEventDeps["set"], Uint8Array>();
const SETTLED_TOMBSTONE_HASHES = 7;

function settledTombstoneIndexes(runId: string): number[] {
  let first = 0x811c9dc5;
  let second = 0x9e3779b9;
  for (let index = 0; index < runId.length; index++) {
    const code = runId.charCodeAt(index);
    first = Math.imul(first ^ code, 0x01000193);
    second = Math.imul(second ^ (code + index), 0x85ebca6b);
  }
  first ^= first >>> 16;
  second ^= second >>> 13;
  return Array.from({ length: SETTLED_TOMBSTONE_HASHES }, (_, index) =>
    (first + Math.imul(index, second | 1)) & SETTLED_TOMBSTONE_MASK,
  );
}

export function rememberSettledRunTombstone(runId: string, deps: EngineEventDeps): void {
  let tombstones = settledRunTombstones.get(deps.set);
  if (!tombstones) {
    tombstones = new Uint8Array(SETTLED_TOMBSTONE_BITS >>> 3);
    settledRunTombstones.set(deps.set, tombstones);
  }
  for (const bit of settledTombstoneIndexes(runId)) {
    tombstones[bit >>> 3] |= 1 << (bit & 7);
  }
}

function hasSettledRunTombstone(runId: string, deps: EngineEventDeps): boolean {
  const tombstones = settledRunTombstones.get(deps.set);
  if (!tombstones) return false;
  return settledTombstoneIndexes(runId).every((bit) =>
    (tombstones[bit >>> 3] & (1 << (bit & 7))) !== 0,
  );
}

/** Shared by event dispatch and late send ACKs. An explicit resume clears
 * the terminal and installs a live route over the retained tombstone. */
export function isRunSettled(runId: string, deps: EngineEventDeps): boolean {
  if (settledRuns.has(runId)) return true;
  if (runRouting.has(runId)) return false;
  return hasSettledRunTombstone(runId, deps) ||
    Object.values(deps.get().bySession).some(session => session.settledRunIds?.includes(runId));
}
function recordFirstTerminal(event: ChatEngineEvent, key: string, state: ChatStore, deps: EngineEventDeps) {
  if (event.kind !== "done" && event.kind !== "error") return;
  rememberSettledRunTombstone(event.runId, deps);
  recordTerminal(event.runId, event.kind);
  const recorded = settledRuns.get(event.runId)!;
  if (event.sessionId) recorded.sessionId = event.sessionId;
  if (event.kind === "error" && typeof event.data === "string") recorded.error = event.data;
  if (runRouting.has(event.runId) && ownsComputerUse(state.bySession[key], event.runId)) {
    releaseComputerUseIfIdle(state, event.runId);
  }
}

function resolveEventKey(event: ChatEngineEvent, deps: EngineEventDeps): string | undefined {
  // Plans outlive their run's terminal event: settle_pending_cards expires
  // parked approvals after done/error at teardown (either order for a
  // kill), so plan events must reach the switch even then.
  const isPlanEvent =
    event.kind === "plan_draft" ||
    event.kind === "plan_review" ||
    event.kind === "plan_review_settled";
  const isCardSettlement =
    event.kind === "question_settled" || event.kind === "plan_review_settled";
  if (deferEvent(event, deps, isPlanEvent, isCardSettlement)) return;
  const terminal = settledRuns.get(event.runId);
  const settled = isRunSettled(event.runId, deps) ? terminal?.kind ?? "done" : undefined;
  if (settled && !acceptAfterTerminal(event, settled, isCardSettlement)) return;
  // A usage event may refresh the session's persisted context occupancy
  // after settlement, but it must not re-enter onUsage and recreate the
  // run's in-memory billing/generation tracking.
  if (!settled && !isCardSettlement && awaitingOwner(event) &&
      !(event.sessionId && deps.get().bySession[
        sessionKey(event.engine, event.sessionId, "")
      ]?.settledRunIds?.includes(event.runId))) {
    bufferEarlyEvent(event);
    return;
  }
  const state = deps.get();
  let key = runRouting.get(event.runId) ?? terminal?.evictedKey ?? Object.keys(state.bySession).find(
    (candidate) => state.bySession[candidate]?.settledRunIds?.includes(event.runId) ||
      Boolean(settled && state.bySession[candidate]?.messages.some((message) => message.runId === event.runId)),
  );
  if (key) touchRun(event.runId);
  if (!key && event.sessionId) {
    key = sessionKey(event.engine, event.sessionId, "");
    if (ambiguousEventSource(state, key)) return;
  }
  if (!key) {
    if ([...pendingRuns.values()].some((lifecycle) => lifecycle.engine === event.engine)) {
      bufferEarlyEvent(event);
    }
    return;
  }
  // An open refresh check for this session must not trust its answer now.
  noteSessionActivity(key);
  if (state.archivedSessionKeys?.[key] && !state.bySession[key]) {
    // Archiving removes the transcript, not a running lifecycle or Esc.
    // Retire on the real terminal without reconstructing the closed tab.
    if (!settled && runRouting.has(event.runId) && (event.kind === "done" || event.kind === "error")) {
      recordFirstTerminal(event, key, state, deps);
      drainPendingRun(EMPTY_SESSION, key, event.runId, runDisplayPhase(event.runId));
      retireRunRoute(event.runId);
      dropRunUsage(event.runId);
      dispatchNormalized(event);
      finishRunLifecycle(event.runId, event.kind === "done" ? "completed" : "failed",
        typeof event.data === "string" ? event.data : undefined, event.sessionId);
    }
    return;
  }
  if (isPlanEvent && state.archivedSessionKeys?.[key]) return;
  if (!settled && (event.kind === "done" || event.kind === "error")) {
    beginRunIdentity(event.runId, key);
    recordFirstTerminal(event, key, state, deps);
  }
  if (!isPlanEvent && !isCardSettlement &&
    (settled || state.bySession[key]?.settledRunIds?.includes(event.runId))) {
    handleTrailingEvent(event, key, deps, state);
    return;
  }

  if (event.kind !== "done" && event.kind !== "error" && !(settled && event.kind === "usage")) {
    dispatchNormalized(event);
  }
  // Engine events reach every attached client, but the running flag is set
  // by the sender's own send path — so an observer (a phone watching the
  // desktop's turn) would never see one. The events are the shared truth:
  // adopt any run still talking, let done/error settle it below. A denial
  // is excluded on purpose: the CLI has stopped to ask, and the grant
  // card's resend has to stay available while it waits.
  if (!settled && !isCardSettlement && event.kind !== "done" && event.kind !== "error" && event.kind !== "permission_denied") {
    adoptObservedRun(event, key, deps);
  }

  return key;
}

function dispatchCard(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  switch (event.kind) {
    case "permission_denied":
      onPermissionDenied(notices, event, key, deps);
      break;
    case "question":
      onQuestion(notices, event, key, deps);
      break;
    case "question_settled":
      onQuestionSettled(event, key, deps);
      break;
    case "plan_draft":
      onPlanDraft(event, key, deps);
      break;
    case "plan_review":
      onPlanReview(notices, event, key, deps);
      break;
    case "plan_review_settled":
      onPlanReviewSettled(event, key, deps);
      break;
  }
}

function dispatchEvent(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  switch (event.kind) {
    case "delta":
      onDelta(event, key, deps);
      break;
    case "thinking":
      onThinking(event, key, deps);
      break;
    case "message":
      onMessage(event, key, deps);
      break;
    case "session":
      onSession(event, key, deps);
      beginRunIdentity(event.runId, runRouting.get(event.runId) ?? key);
      break;
    case "usage":
      onUsage(event, key, deps);
      break;
    case "error":
      onError(notices, event, key, deps);
      break;
    case "warn":
      onWarn(event, key, deps);
      break;
    case "retry":
      onRetry(event, key, deps);
      break;
    case "compaction":
      onCompaction(event, key, deps);
      break;
    case "done":
      onDone(notices, event, key, deps);
      break;
    case "model":
    case "effort": {
      const reported = typeof event.data === "string" ? event.data.trim() : "";
      if (!reported) break;
      const apply = event.kind === "model" ? applyModelDisplay : applyEffortDisplay;
      apply(reported, key, deps, event.runId);
      break;
    }
    case "launch":
      onLaunch(event, key, deps);
      break;
    case "served":
      onServed(event, key, deps);
      break;
    default:
      dispatchCard(event, key, deps);
  }
}

/** Resolve an event's session key (run routing, then session-id match) and
 * dispatch to the per-kind handler. */
export function handleEngineEvents(
  events: ChatEngineEvent[],
  deps: EngineEventDeps,
) {
  let toolBatch: { event: ChatEngineEvent; key: string; phase: number; tools: ToolMessageInput[] } | undefined;
  const flushTools = () => {
    if (!toolBatch) return;
    const { event, key, phase, tools } = toolBatch;
    toolBatch = undefined;
    appendToolMessages(
      deps.set,
      key,
      tools,
      readRunDisplay(event.runId)?.model ?? null,
      event.runId,
      phase,
    );
  };
  for (const event of events) {
    const data = event.kind === "message"
      ? event.data as ToolMessageInput & { role: string }
      : undefined;
    const isTool = data?.role === "tool" || data?.role === "tool_result";
    const key = resolveEventKey(event, deps);
    if (!key) continue;
    const phase = runDisplayPhase(event.runId);
    if (toolBatch && (
      !isTool ||
      event.runId !== toolBatch.event.runId ||
      event.engine !== toolBatch.event.engine ||
      event.sessionId !== toolBatch.event.sessionId ||
      phase !== toolBatch.phase
    )) {
      flushTools();
    }
    if (isTool && data) {
      if (retryingKeys.has(key)) clearRetry(key, deps);
      toolBatch ??= { event, key, phase, tools: [] };
      toolBatch.tools.push({ ...data, patch: data.patch === true });
    } else {
      dispatchEvent(event, key, deps);
    }
  }
  flushTools();
}

export { hasRunGenerationMetrics, migrateRunOutput } from "./engine-terminal";
