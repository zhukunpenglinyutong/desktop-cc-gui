import { runLifecycles } from "./engine-lifecycle";
import { untrackRun } from "./stream";
import type { Message } from "@/lib/ipc";
export { rejectedStopRuns };
import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { candidateOwners, waitingForAck } from "./engine-lifecycle";
import { runOwner, nextReceiptOrder } from "./stream";
import { rejectedStopRuns } from "./engine-terminal";
import { type SessionMeta } from "@/lib/ipc";
import type { EngineEventPayload } from "@/lib/events";
import { ownsComputerUse, releaseComputerUseIfIdle } from "./computer-use";
import { sessionKey } from "./persistence";
import { ambiguousEventSource } from "./session-utils";
import {
  appendToolMessages,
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
  stampedModel,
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
  receiptOrder?: number;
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
};

// Retain terminal run identities after routing is removed. A delayed retry
// can otherwise fall back to sessionId and masquerade as a new observed run.
// Bound this history; real new turns always carry a fresh runId.
// Exported like runRouting so tests can reset it — reusing one runId across
// tests would otherwise leak the previous test's terminal state.
export { settledRuns };

export function replayUnclaimedEvents(deps: EngineEventDeps): void {
  for (const [id, batch] of [...bufferedEarlyEvents]) {
    if (waitingForAck(batch)) continue;
    if (batch.events.some(e => e.sessionId) || runRouting.has(id)) {
      replayBufferedEngineEvents(id, deps);
    } else bufferedEarlyEvents.delete(id);
  }
}

/** Replay in arrival order once the ACK identifies the owner or rules out a local send. */
export function replayBufferedEngineEvents(runId: string, deps: EngineEventDeps): void {
  const batch = bufferedEarlyEvents.get(runId);
  if (!batch) return;
  bufferedEarlyEvents.delete(runId);
  const originalKey = runRouting.get(runId);
  const owner = runLifecycles.get(runId)?.owner;
  if ((owner && !batch.candidates.has(owner) && owner !== batch.routedOwner) ||
      (batch.routedOwner && batch.routedOwner !== runOwner(runId))) {
    // Both generations could have produced this prefix. Recover from the
    // transcript when idle instead of applying an ambiguous terminal.
    if (originalKey) {
      patchSession(deps.set, originalKey, { historyEvicted: true, recoverEarlyHistory: true });
      scheduleIncompleteHistoryReload(originalKey, deps);
    }
    return;
  }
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
    if (session && !session.streaming && !session.interrupted && !session.queuePaused && !session.deliveryUncertain) {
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
  const state = deps.get();
  const evictedKey = settledRuns.get(event.runId)?.evictedKey;
  const key =
    runRouting.get(event.runId) ??
    Object.keys(state.bySession).find((candidate) =>
      state.bySession[candidate]?.settledRunIds?.includes(event.runId),
    ) ?? evictedKey;
  if (key) noteSessionActivity(key);
  if (!key || state.archivedSessionKeys?.[key]) return;
  settledRuns.delete(event.runId);
  rejectedStopRuns.delete(event.runId);
  deps.set((s) => {
    const cur = s.bySession[key];
    // Only the follow-up will be in memory. A later tab selection must
    // still read the missing transcript, even after new messages arrive.
    const partial = key === evictedKey && cur?.loading;
    if (!partial && !cur?.settledRunIds?.includes(event.runId)) return {};
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          ...(partial && { historyEvicted: true, loading: false, historyReadId: undefined, historyReceipts: undefined }),
          resumedRunId: event.runId,
          settledRunIds: cur?.settledRunIds?.filter((id) => id !== event.runId),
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
  if (!runRouting.has(event.runId)) {
    rejectedStopRuns.delete(event.runId);
    void reapOrphanedRuns(deps.set, routeRun(event.runId, key));
  }
  const cur = deps.get().bySession[key];
  if (!cur?.streaming) {
    patchSession(deps.set, key, {
      ...(cur ? {} : { historyEvicted: true }),
      streaming: true,
      observedTurn: ++nextObservedTurn,
      ...(event.kind !== "turn_resumed" && !cur?.deliveryUncertain && { error: null, codexProviderConflict: undefined }),
      interrupted: false,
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

function agentReport(event: ChatEngineEvent) {
  return event.kind === "message" && (event.data as { role?: string } | null)?.role === AGENT_STATUS_ROLE;
}
function startsConversation(event: ChatEngineEvent) {
  return event.kind === "launch" || event.kind === "session" || event.kind === "delta" ||
    event.kind === "thinking" || (event.kind === "message" && !agentReport(event));
}

function deferEvent(
  event: ChatEngineEvent,
  deps: EngineEventDeps,
  isPlanEvent: boolean,
  isCardSettlement: boolean,
) {
  // User Stop has already settled the visible turn. In particular, its
  // late done/error must not finish or drain a newer send on this key.
  const startsReply = startsConversation(event);
  const stopping = interruptingRunTerminals.get(event.runId);
    if (stopping && stopping.owner === runOwner(event.runId) && !isPlanEvent &&
        (!isCardSettlement || stopping.events.some(e => e.kind === "question"))) {
      if ([...candidateOwners(event)].some(owner => owner !== stopping.owner)) {
        bufferEarlyEvent(event, startsReply && stopping.events.some(e => e.kind === "done" || e.kind === "error"));
      } else stopping.events.push(event);
    return true;
  }
  // A resumption or card settlement must never overtake its buffered
  // done/question. Replay removes the buffer before dispatching the batch.
  if (stoppingRuns.has(event.runId) && !isPlanEvent && !isCardSettlement) {
    // The local stop may finish before the server confirms interruption.
    // Keep that diagnostic without settling a replacement turn on the key.
    const key = runRouting.get(event.runId);
    const session = key && deps.get().bySession[key];
    if (key && session && session.interrupted && !session.streaming && uncertainOpenCodeResult(event)) {
      onWarn(event, key, deps);
    }
    return true;
  }

  const early = bufferedEarlyEvents.get(event.runId);
  if (early) {
    bufferEarlyEvent(event);
      if (event.sessionId && !waitingForAck(early)) {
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
    // A previously settled legacy id can be offered again. Defer a new
    // prefix until the ACK decides, without reviving a trailing diagnostic.
    if (settled && !runRouting.has(event.runId) && pendingRuns.size && startsConversation(event) &&
        !candidateOwners(event).next().done) {
      bufferEarlyEvent(event);
    return false;
    }
  // EOF stderr/failure can follow Done, and the turn's final usage report
  // can trail either terminal event. Keep those, but never adopt the run
  // again or drain its queue a second time.
  return agentReport(event) || event.kind === "usage" || isCardSettlement || (settled === "done" && (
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
    void deps.refreshSessionUsage?.(key)?.catch(() => {});
  } else if (
    (event.kind === "warn" || event.kind === "error") &&
    !state.bySession[key]?.streaming
  ) {
    // Shutdown diagnostics remain visible, but cannot restart a turn or
    // overwrite a newer turn's state.
    onWarn(event, key, deps);
  }
}

function recordFirstTerminal(event: ChatEngineEvent, key: string, state: ChatStore) {
  if (event.kind !== "done" && event.kind !== "error") return;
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
  const settled = terminal?.kind;
  if (settled && !acceptAfterTerminal(event, settled, isCardSettlement)) return;
  if (!settled && !isCardSettlement && awaitingOwner(event) &&
      !(event.sessionId && deps.get().bySession[
        sessionKey(event.engine, event.sessionId, "")
      ]?.settledRunIds?.includes(event.runId))) {
    bufferEarlyEvent(event);
    return;
  }
  const state = deps.get();
  let key = runRouting.get(event.runId) ?? terminal?.evictedKey ?? Object.keys(state.bySession).find(
    (candidate) => state.bySession[candidate]?.settledRunIds?.includes(event.runId),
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
  if (isPlanEvent && state.archivedSessionKeys?.[key]) return;
    // A rejected Stop may have returned before the old terminal. A later
    // local send owns the visible rows, even if its own ACK is still pending.
    const rejected = rejectedStopRuns.get(event.runId);
    const currentOwner = state.bySession[key]?.sendOwner;
    if (rejected && currentOwner && currentOwner !== rejected &&
        runLifecycles.get(event.runId)?.owner === rejected && !isPlanEvent && !isCardSettlement) {
      if (event.kind === "done" || event.kind === "error") {
        recordTerminal(event.runId, event.kind);
        dispatchNormalized(event, event.kind === "done" ? { status: "completed" } : undefined);
        finishRunLifecycle(event.runId, event.kind === "done" ? "completed" : "failed",
          event.kind === "error" && typeof event.data === "string" ? event.data : undefined, event.sessionId, rejected);
        rejectedStopRuns.delete(event.runId);
        runRouting.delete(event.runId);
        untrackRun(event.runId);
        dropRunUsage(event.runId);
      }
      return;
    }
    if (agentReport(event)) {
      // Telemetry updates the lane without adopting the run or settling
      // the assistant text that may still be streaming.
      deps.set((s) => {
        const session = s.bySession[key];
        if (!session) return {};
        const seq = (session.messages.at(-1)?.seq ?? 0) + 1;
        const report: Message = {
          seq, role: AGENT_STATUS_ROLE, text: "", result: (event.data as { result: unknown }).result, receiptOrder: event.receiptOrder, ts: new Date().toISOString(),
        };
        return {
          bySession: { ...s.bySession, [key]: { ...session, messages: [...session.messages, report] } },
        };
      });
      return;
    }
  if (!settled) recordFirstTerminal(event, key, state);
  if (!isPlanEvent && !isCardSettlement &&
    (settled || state.bySession[key]?.settledRunIds?.includes(event.runId))) {
    handleTrailingEvent(event, key, deps, state);
    return;
  }

  if (event.kind !== "done" && event.kind !== "error") {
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
      apply(reported, key, deps);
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
  let toolBatch: { event: ChatEngineEvent; key: string; tools: ToolMessageInput[] } | undefined;
  const flushTools = () => {
    if (!toolBatch) return;
    const { event, key, tools } = toolBatch;
    toolBatch = undefined;
    appendToolMessages(deps.set, key, tools, stampedModel(deps, event.engine, key));
  };
  for (const incoming of events) {
    const event = incoming.kind === "message" && incoming.receiptOrder == null
      ? { ...incoming, receiptOrder: nextReceiptOrder() } : incoming;
    const data = event.kind === "message"
      ? event.data as ToolMessageInput & { role: string }
      : undefined;
    const isTool = data?.role === "tool" || data?.role === "tool_result";
    if (toolBatch && (
      !isTool ||
      event.runId !== toolBatch.event.runId ||
      event.engine !== toolBatch.event.engine ||
      event.sessionId !== toolBatch.event.sessionId
    )) {
      flushTools();
    }
    const key = resolveEventKey(event, deps);
    if (!key) continue;
    if (isTool && data) {
      if (retryingKeys.has(key)) clearRetry(key, deps);
      toolBatch ??= { event, key, tools: [] };
      toolBatch.tools.push({ ...data, receiptOrder: event.receiptOrder, patch: data.patch === true });
    } else {
      dispatchEvent(event, key, deps);
    }
  }
  flushTools();
}
