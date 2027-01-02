import { knownRunIds, rememberRunId, runLifecycles } from "./engine-lifecycle";
import { applyNativeReplay } from "./engine-display";
import { exchangeRange, linkOverlappingRuns, moveCompletedExchange, withObservedExchange } from "./remote-exchanges";
import { claimNativePrompt, failRemotePrompt, finishHistoryReplay, mergeInitialHistory } from "./remote-history";
import { transcriptRows } from "./message-order";
import { applyPendingStream, drainPending, EMPTY_SESSION, moveSessionFlag, settleLiveRows } from "./stream";
import { type SessionMeta } from "@/lib/ipc";
import type { EngineEventPayload } from "@/lib/events";
import { ownsComputerUse, releaseComputerUseIfIdle } from "./computer-use";
import { sessionKey } from "./persistence";
import { ambiguousEventSource } from "./session-utils";
import {
  appendToolMessages,
  stoppingRuns,
  noteSessionActivity,
  observedRuns,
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
  kind:
    | EngineEventPayload["kind"]
    | "plan_draft"
    | "plan_review"
    | "plan_review_settled";
};

export interface EngineEventDeps {
  /** Controls can outlive a projection or move to a different display row. */
  allRows?: () => import("@/lib/ipc").Message[];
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
    if (session && !session.streaming && !session.interrupted && !session.deliveryUncertain) {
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
    void reapOrphanedRuns(deps.set, routeRun(event.runId, key));
  }
  const cur = deps.get().bySession[key];
  if (!cur?.streaming) {
    patchSession(deps.set, key, {
      ...(cur ? {} : { historyEvicted: true }),
      streaming: true,
      observedTurn: observedRuns.get(event.runId)?.turn ?? ++nextObservedTurn,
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
  // User Stop has already settled the visible turn. In particular, its
  // late done/error must not finish or drain a newer send on this key.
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
    const routed = runRouting.get(event.runId);
    if (routed && deps.get().bySession[routed]?.streaming) {
      patchSession(deps.set, routed, {
        resumedTurn: { runId: event.runId, seq: event.seq, request: event.remoteRequestId },
      });
    }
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
  const owner = observedRuns.get(event.runId);
  if (owner && !owner.localRow) recorded.observed = {
    key, request: owner.request, seq: event.seq, workspacePath: event.workspacePath ?? owner.workspacePath,
  };
  if (event.sessionId) recorded.sessionId = event.sessionId;
  if (event.kind === "error" && typeof event.data === "string") recorded.error = event.data;
  if (runRouting.has(event.runId) && ownsComputerUse(state.bySession[key], event.runId)) {
    releaseComputerUseIfIdle(state, event.runId);
  }
}

function resolveEventKey(event: ChatEngineEvent, deps: EngineEventDeps, remoteKey?: string): string | undefined {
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
  if (!remoteKey && !settled && !isCardSettlement && awaitingOwner(event) &&
      !(event.sessionId && deps.get().bySession[
        sessionKey(event.engine, event.sessionId, "")
      ]?.settledRunIds?.includes(event.runId))) {
    bufferEarlyEvent(event);
    return;
  }
  const state = deps.get();
  let key = remoteKey ?? runRouting.get(event.runId) ?? terminal?.evictedKey ?? Object.keys(state.bySession).find(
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
  if (!settled && remoteKey && (event.kind === "error" || event.kind === "done") &&
      !state.bySession[key]?.streaming && !state.bySession[key]?.settledRunIds?.includes(event.runId)) {
    // An unopened turn can start and end in the same frame. Include it in
    // the same bounded history cache as a turn that produced live output.
    adoptObservedRun(event, key, deps);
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
      apply(reported, key, deps, event);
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

function visibleWorkspace(state: ChatStore, key: string): string | undefined {
  const tab = state.active;
  return state.bySession[key]?.historySource?.workspacePath ??
    (tab && sessionKey(tab.engine, tab.sessionId, tab.workspacePath) === key
      ? tab.workspacePath
      : state.openTabs.find(t => sessionKey(t.engine, t.sessionId, t.workspacePath) === key)?.workspacePath);
}

/** Resolve an event's session key (run routing, then session-id match) and
 * dispatch to the per-kind handler. */
export function handleEngineEvents(
  events: ChatEngineEvent[],
  deps: EngineEventDeps,
) {
  let toolBatch: { event: ChatEngineEvent; key: string; tools: ToolMessageInput[] } | undefined;
  const flushTools = () => {
    if (toolBatch) withObservedExchange(toolBatch.event, toolBatch.key, deps, appendBatch);
  };
  const appendBatch = (deps: EngineEventDeps) => {
    if (!toolBatch) return;
    const { event, key, tools } = toolBatch;
    toolBatch = undefined;
    appendToolMessages(deps.set, key, tools, stampedModel(deps, event.engine, key));
  };
  for (const frame of events) {
    const observer = observedRuns.get(frame.runId);
    const receipt = settledRuns.get(frame.runId)?.observed;
    // The host releases remote input at done, before exit diagnostics.
    if (!frame.remoteRequestId && !observer && !runLifecycles.has(frame.runId)) {
      if (otherWorkspaceRuns.has(frame.runId)) continue;
      if (receipt?.workspacePath) {
        const workspace = visibleWorkspace(deps.get(), receipt.key);
        if (workspace && workspace !== receipt.workspacePath) continue;
      }
    }
    const request = frame.remoteRequestId ?? (!observer?.localRow
      ? observer?.request ?? (frame.kind === "session" ? receipt?.request : undefined) : undefined);
    const event = request && frame.kind === "session" && typeof frame.data === "string" && frame.data
      ? { ...frame, sessionId: frame.data, remoteRequestId: request,
          workspacePath: frame.workspacePath ?? observer?.workspacePath ?? receipt?.workspacePath }
      : request && !frame.remoteRequestId && (frame.kind === "done" || frame.kind === "error")
        ? { ...frame, remoteRequestId: request, workspacePath: frame.workspacePath ?? observer?.workspacePath }
        : frame;
    const data = event.kind === "message"
      ? event.data as ToolMessageInput & { role: string }
      : undefined;
    const isTool = data?.role === "tool" || data?.role === "tool_result";
    if (toolBatch && (
      !isTool ||
      event.remoteRequestId !== toolBatch.event.remoteRequestId ||
      event.runId !== toolBatch.event.runId ||
      event.engine !== toolBatch.event.engine ||
      event.sessionId !== toolBatch.event.sessionId
    )) {
      flushTools();
    }
    if (event.kind === "done" || event.kind === "error") {
      const routed = runRouting.get(event.runId);
      const resumed = routed ? deps.get().bySession[routed]?.resumedTurn : undefined;
      if (resumed?.runId === event.runId && (event.seq < resumed.seq ||
          (resumed.request && event.remoteRequestId && resumed.request !== event.remoteRequestId))) continue;
    }
    const remoteObserver = event.remoteRequestId !== undefined &&
      !runLifecycles.has(event.remoteRequestId) && !runLifecycles.has(event.runId);
    if (remoteObserver && event.engine === "opencode" && event.kind === "error" &&
        event.data === "CCGUI_OPENCODE_SESSION_BUSY" && !observer) {
      remotePrefixes.delete(event.remoteRequestId!);
      continue;
    }
    if (!remoteObserver && event.remotePrompt) acceptLocalPrompt(event, deps);
    let remoteKey = remoteObserver && event.sessionId
      ? sessionKey(event.engine, event.sessionId, event.workspacePath ?? "")
      : undefined;
    if (remoteObserver && !remoteKey) {
      bufferRemotePrefix(event);
      continue;
    }
    if (remoteKey) {
      // The live store is keyed by engine and native ID. An observation from
      // a different workspace must not change the open owner's transcript.
      const state = deps.get();
      const workspace = visibleWorkspace(state, remoteKey);
      const origin = event.workspacePath ?? observer?.workspacePath ?? receipt?.workspacePath;
      if (workspace && origin && workspace !== origin) {
        const routed = runRouting.get(event.runId);
        // A late native ID can be in use by a different workspace. Keep
        // delivering to the original exchange, including its terminal event.
        if (routed && routed !== remoteKey && observer?.request === event.remoteRequestId &&
            observer?.workspacePath === origin && (visibleWorkspace(state, routed) ?? origin) === origin) {
          remoteKey = routed;
        } else {
          otherWorkspaceRuns.add(event.runId);
          if (otherWorkspaceRuns.size > 256) otherWorkspaceRuns.delete(otherWorkspaceRuns.values().next().value!);
          const prefix = remotePrefixes.get(event.remoteRequestId!);
          if (prefix) clearTimeout(prefix.timer);
          remotePrefixes.delete(event.remoteRequestId!);
          continue;
        }
      }
      otherWorkspaceRuns.delete(event.runId);
      if (event.kind === "turn_resumed" && event.remotePrompt && knownRunIds.has(event.remoteRequestId!)) continue;
      if (event.kind === "session" && settledRuns.get(event.runId)?.observed?.request === event.remoteRequestId) {
        const prompt = moveCompletedExchange(event, remoteKey, deps);
        if (prompt !== undefined) ensureRemoteMeta(event, remoteKey, prompt, deps);
        continue;
      }
      if (event.kind === "session" || event.kind === "done") moveObservedTurn(event, remoteKey, deps);
      onRemotePrompt(event, remoteKey, deps);
      const id = event.remoteRequestId!;
      const prefix = takePrefix(id, remoteKey, deps);
      if (prefix) {
        handleEngineEvents(prefix.map((early) => ({
          ...early, sessionId: event.sessionId, workspacePath: event.workspacePath,
        })), deps);
      }
    }
    const key = resolveEventKey(event, deps, remoteKey);
    if (event.kind === "done" || event.kind === "error") {
      finishHistoryReplay(event.remoteRequestId ?? runLifecycles.get(event.runId)?.turnId);
      if (key && event.kind === "error" && event.remoteRequestId) {
        const rows = deps.get().bySession[key]?.messages;
        if (rows) patchSession(deps.set, key, { messages: rows.map(row =>
          row.remoteRequestId === event.remoteRequestId ? failRemotePrompt(row, event.ts) : row) });
      }
    }
    if (remoteKey && event.kind === "session") continue;
    if (!key) continue;
    if (isTool && data) {
      if (retryingKeys.has(key)) clearRetry(key, deps);
      if (!data.patch && applyNativeReplay(event, key, deps, "tool", data.text, false, data)) continue;
      toolBatch ??= { event, key, tools: [] };
      toolBatch.tools.push({ ...data, patch: data.patch === true });
    } else {
      withObservedExchange(event, key, deps, view => dispatchEvent(event, key, view));
    }
  }
  flushTools();
}

function onRemotePrompt(event: ChatEngineEvent, key: string, deps: EngineEventDeps): void {
  const { remoteRequestId, remotePrompt, sessionId, workspacePath } = event;
  if (!remoteRequestId || !remotePrompt || !sessionId || !workspacePath || knownRunIds.has(remoteRequestId)) return;
  if (deps.get().bySession[key]?.messages.some((row) => row.remoteRequestId === remoteRequestId)) return;
  rememberRunId(remoteRequestId);
  if (remoteRequestId !== event.runId && settledRuns.has(event.runId)) {
    reopenSettledRun(event, deps);
  }
  const state = deps.get();
  const previous = state.bySession[key];
  const pending = drainPending(key);
  const existing = previous?.messages ?? [];
  const live = applyPendingStream(previous ?? EMPTY_SESSION, pending);
  const overlapping = linkOverlappingRuns(event.runId, key, previous, live);
  const owner = {
    request: remoteRequestId, prompt: remotePrompt, workspacePath,
    turn: ++nextObservedTurn, startedAt: Date.now(), overlapping,
  };
  observedRuns.set(event.runId, owner);
  const rows = (overlapping ? live : settleLiveRows(live)).slice();
  if (!claimNativePrompt(rows, remoteRequestId, remotePrompt)) {
    rows.push({
      seq: (rows.at(-1)?.seq ?? 0) + 1,
      role: "user",
      text: remotePrompt.text,
      ts: new Date(remotePrompt.ts).toISOString(),
      images: remotePrompt.images?.length ? remotePrompt.images : undefined,
      imagesWithheld: remotePrompt.images == null,
      remoteRequestId,
      remoteAcceptedAt: remotePrompt.ts,
    });
  }
  patchSession(deps.set, key, {
    messages: rows,
    historyLoaded: previous?.historyLoaded ?? (existing.length > 0 && !previous?.loading),
    error: null,
    interrupted: false,
    turnStartedAt: owner.startedAt,
    responseCheck: null,
    observedTurn: owner.turn,
  });
  ensureRemoteMeta(event, key, remotePrompt.text, deps);
}

function ensureRemoteMeta(event: ChatEngineEvent, key: string, text: string, deps: EngineEventDeps) {
  const { workspacePath, sessionId } = event;
  if (!workspacePath || !sessionId) return;
  const state = deps.get();
  if (!state.sessions.some((session) => session.sessionId === sessionId && session.engine === event.engine) &&
      !state.archivedSessionKeys[key]) {
    deps.upsertSessionMeta(optimisticMeta(event.engine, sessionId, workspacePath, firstLineTitle(text)));
  }
}

function moveObservedTurn(event: ChatEngineEvent, key: string, deps: EngineEventDeps): void {
  const from = runRouting.get(event.runId);
  if (!from || from === key || !event.remoteRequestId || !event.sessionId) return;
  const state = deps.get();
  const source = state.bySession[from];
  const destination = state.bySession[key];
  const owner = observedRuns.get(event.runId);
  if (!source?.streaming || owner?.request !== event.remoteRequestId) return;
  const range = exchangeRange(source.messages, owner.request);
  if (!range) return;
  const rows = applyPendingStream(source, drainPending(from));
  const start = range.start;
  const end = range.end === source.messages.length ? rows.length : range.end;
  const turn = rows.slice(start, end);
  const remaining = [...rows.slice(0, start), ...rows.slice(end)];
  const sibling = [...runRouting].find(([id, route]) =>
    id !== event.runId && route === from && !stoppingRuns.has(id));
  const other = sibling && observedRuns.get(sibling[0]);
  const live = applyPendingStream(destination ?? EMPTY_SESSION, drainPending(key));
  if (linkOverlappingRuns(event.runId, key, destination, live)) owner.overlapping = true;
  const messages = mergeInitialHistory(live, turn, true);
  const resumedTurn = source.resumedTurn?.runId === event.runId ? source.resumedTurn : undefined;
  if (!sibling && retryingKeys.delete(from)) retryingKeys.add(key);
  void reapOrphanedRuns(deps.set, routeRun(event.runId, key));
  deps.set(previous => ({
    bySession: {
      ...previous.bySession,
      [from]: sibling ? {
        ...source, messages: remaining, observedTurn: other?.turn,
        turnStartedAt: other?.startedAt ?? source.turnStartedAt,
        resumedTurn: resumedTurn ? undefined : source.resumedTurn,
      } : {
        ...source, messages: remaining, streaming: false, observedTurn: undefined, resumedTurn: undefined,
        turnStartedAt: null, turnUsage: null, retry: null, responseCheck: null, compaction: null,
      },
      [key]: {
        ...(destination ?? EMPTY_SESSION), messages, streaming: true, observedTurn: owner.turn,
        resumedTurn: resumedTurn ?? destination?.resumedTurn,
        historyLoaded: destination?.historyLoaded ?? Boolean(destination?.messages.length),
        turnStartedAt: owner.startedAt, error: null, interrupted: false,
        ...(!sibling && !destination?.streaming && {
          turnUsage: source.turnUsage, retry: source.retry, responseCheck: source.responseCheck,
          compaction: source.compaction, activeModel: source.activeModel, activeEffort: source.activeEffort,
        }),
      },
    },
    streamingByKey: sibling ? setSessionFlag(previous.streamingByKey, key, true)
      : moveSessionFlag(previous.streamingByKey, from, key),
    retryingByKey: sibling ? previous.retryingByKey : moveSessionFlag(previous.retryingByKey, from, key),
  }));
  ensureRemoteMeta(event, key, turn[0].text, deps);
}

function acceptLocalPrompt(event: ChatEngineEvent, deps: EngineEventDeps): void {
  if (!event.remotePrompt || !event.remoteRequestId) return;
  const key = runRouting.get(event.runId) ?? (event.sessionId
    ? sessionKey(event.engine, event.sessionId, event.workspacePath ?? "") : undefined);
  const session = key && deps.get().bySession[key];
  if (!key || !session) return;
  const index = session.messages.findIndex((row) =>
    row.role === "user" && row.remoteRequestId === event.remoteRequestId && !transcriptRows.has(row));
  if (index < 0) return;
  const rows = session.messages.slice();
  rows[index] = { ...rows[index], remoteAcceptedAt: event.remotePrompt.ts };
  // If the read finished before the echo, the optimistic row can already
  // follow its native counterpart. Reconcile now using the host's timestamp.
  const messages = session.historyLoaded
    ? mergeInitialHistory(rows.slice(0, index), rows.slice(index), session.streaming)
    : rows;
  patchSession(deps.set, key, { messages });
}

interface Prefix {
  events: ChatEngineEvent[];
  bytes: number;
  timer: ReturnType<typeof setTimeout>;
}

const remotePrefixes = new Map<string, Prefix>();
const otherWorkspaceRuns = new Set<string>();
const incomplete = new Map<string, ChatEngineEvent | undefined>();

function expirePrefix(id: string) {
  const batch = remotePrefixes.get(id);
  if (!batch) return;
  clearTimeout(batch.timer);
  remotePrefixes.delete(id);
  const last = batch.events.at(-1);
  incomplete.set(id, last && (last.kind === "done" || last.kind === "error")
    ? { ...last, data: last.kind === "done" ? { usage: null } : "" } : undefined);
  if (incomplete.size > 64) incomplete.delete(incomplete.keys().next().value!);
}

function bufferRemotePrefix(event: ChatEngineEvent) {
  const id = event.remoteRequestId!;
  if (incomplete.has(id)) {
    if (event.kind === "done" || event.kind === "error") incomplete.set(id, { ...event, data: event.kind === "done" ? { usage: null } : "" });
    return;
  }
  let batch = remotePrefixes.get(id);
  if (!batch) {
    if (remotePrefixes.size >= 64) expirePrefix(remotePrefixes.keys().next().value!);
    batch = { events: [], bytes: 0, timer: setTimeout(() => expirePrefix(id), 60_000) };
    remotePrefixes.set(id, batch);
  }
  batch.bytes += new TextEncoder().encode(JSON.stringify(event)).length;
  batch.events.push(event);
  if (batch.bytes > 1024 * 1024) expirePrefix(id);
}

function takePrefix(id: string, key: string, deps: EngineEventDeps) {
  const batch = remotePrefixes.get(id);
  if (batch) {
    clearTimeout(batch.timer);
    remotePrefixes.delete(id);
    return batch.events;
  }
  const terminal = incomplete.get(id);
  if (incomplete.delete(id)) {
    patchSession(deps.set, key, { historyEvicted: true, recoverEarlyHistory: true });
    scheduleIncompleteHistoryReload(key, deps);
    return terminal ? [terminal] : undefined;
  }
}
