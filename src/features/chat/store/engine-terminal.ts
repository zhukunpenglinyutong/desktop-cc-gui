import { ipc, type Message } from "@/lib/ipc";
import { invalidateSlashCommandCatalog } from "@/components/application/ai-chat/slash-commands";
import { computerUseRuns, ownsComputerUse, setComputerUseShortcut } from "./computer-use";
import { codexProviderError, errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { turnAwaitsUser, turnReplyText } from "./turn-notice";
import { turnStartIndex } from "../internal-rows";
import {
  EMPTY_SESSION,
  applyPendingStream,
  bufferStreamPart,
  cancelPendingQuestions,
  drainPending,
  stoppingRuns,
  hasUnackedSend,
  staleRunKey,
  patchSession,
  rememberSettledRun,
  runRouting,
  recordTerminal,
  routedRunsFor,
  settledRuns,
  setSessionFlag,
  settleLiveRows,
  touchRun,
  untrackRun,
  retryingKeys,
} from "./stream";
import type { ChatStore } from "../store";
import { askLoops } from "./ask-loop";
import { EMPTY_ATTACHMENTS, isEmptyAttachments } from "./attachments";
import { sessionKey } from "./persistence";
import { mergeUsage, occupancyUsageOf, parseUsage, reportedContextWindow, type ParsedUsage } from "../usage";
import type { ChatEngineEvent, EngineEventDeps, EventNotifications } from "./engine-events";
import {
  runLifecycles,
  scheduleIncompleteHistoryReload,
  dispatchNormalized,
  flushInternalFrameDelta,
  finishRunLifecycle,
} from "./engine-lifecycle";
import { stampedModel, stampedEffort, dropStreamDisplayContext, clearRetry } from "./engine-display";

// 精确停止等待 IPC 回执时暂存终态，避免终态提前清理共享会话键。
export const interruptingRunTerminals = new Map<string, ChatEngineEvent[]>();

/** Running token totals for the reply in flight, keyed by run. `usage` keeps
 *  the newest report (the context meter needs occupancy, not a sum), while
 *  the tail indicator and the settled row show this total: what the reply has
 *  spent so far. Claude reports nothing until the end, so it never appears. */
const turnUsageTotals = new Map<string, ParsedUsage>();
/** Drop a run's usage bookkeeping (settled, interrupted, or swept). */
export function dropRunUsage(runId: string) {
  turnUsageTotals.delete(runId);
  failedObservedStops.delete(runId);
  dropStreamDisplayContext(runId);
}

/** Settle the stale runs routeRun reported, but only those the host no
 * longer runs. Silence is not death: a long command or a question left
 * waiting emits nothing, and settling it would stop the spinner (and fire a
 * failed afterTurn) under a live turn. A live run is re-stamped, so it is
 * asked about again only after another silent TTL; a failed check keeps
 * every candidate routed for the next sweep to retry. */
export async function reapOrphanedRuns(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  candidates: Array<[string, string]>,
) {
  if (candidates.length === 0) return;
  let live: string[];
  try {
    live = await ipc.liveRuns(candidates.map(([runId]) => runId));
  } catch (error) {
    console.warn("Orphan sweep could not check live runs:", errorText(error));
    return;
  }
  const alive = new Set(live);
  const orphaned: Array<[string, string]> = [];
  for (const [runId] of candidates) {
    if (alive.has(runId)) {
      touchRun(runId);
      continue;
    }
    const key = staleRunKey(runId);
    if (key !== undefined && !stoppingRuns.has(runId) && !interruptingRunTerminals.has(runId) && !hasUnackedSend(key)) {
      orphaned.push([runId, key]);
    }
  }
  settleOrphanedRuns(set, orphaned);
}

/** Drop every trace of runs the orphan sweep reaped: their usage maps here
 * and the session's stuck streaming state in the store — a dead run's
 * done/error never arrives to clear them. */
export function settleOrphanedRuns(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  orphaned: Array<[string, string]>,
) {
  if (orphaned.length === 0) return;
  // Capture this before finishing the lifecycles. A remote archive may
  // already have dropped the entire session, including its shortcut flag.
  let releaseComputerUse = orphaned.some(([id]) => runLifecycles.get(id)?.computerUse);
  const byKey = new Map<string, string[]>();
  for (const [runId, key] of orphaned) {
    runRouting.delete(runId);
    untrackRun(runId);
    recordTerminal(runId, "error", true);
    if (askLoops.get(key)?.runId === runId) askLoops.delete(key);
    const ids = byKey.get(key);
    if (ids) ids.push(runId);
    else byKey.set(key, [runId]);
  }
  // Drain a session only once, and never consume a replacement's buffer.
  const runningKeys = new Set(runRouting.values());
  for (const [runId, key] of orphaned) {
    dropRunUsage(runId);
    const buffered = flushInternalFrameDelta(runId);
    if (buffered && !runningKeys.has(key)) bufferStreamPart(key, "delta", buffered, null);
    finishRunLifecycle(runId, "failed");
  }
  set((s) => {
    let streamingByKey = s.streamingByKey;
    let retryingByKey = s.retryingByKey;
    let bySession = s.bySession;
    for (const [key, ids] of byKey) {
      const cur = bySession[key];
      const idle = !runningKeys.has(key) && !hasUnackedSend(key);
      if (idle) {
        retryingKeys.delete(key);
        streamingByKey = setSessionFlag(streamingByKey, key, false);
        retryingByKey = setSessionFlag(retryingByKey, key, false);
      }
      const pending = idle ? drainPending(key) : null;
      if (!cur) continue;
      const messages = idle
        ? settleLiveRows(applyPendingStream(cur, pending, cur.activeModel, cur.activeEffort))
        : cur.messages;
      if (bySession === s.bySession) bySession = { ...s.bySession };
      bySession[key] = {
        ...cur,
        messages: cancelPendingQuestions(messages, ids),
        settledRunIds: rememberSettledRun(cur, ...ids),
        ...(idle && { streaming: false, turnStartedAt: null, turnUsage: null, retry: null, compaction: null }),
      };
      if (ids.some(id => ownsComputerUse(cur, id))) releaseComputerUse = true;
    }
    if (releaseComputerUse && computerUseRuns(s).length) releaseComputerUse = false;
    return { bySession, streamingByKey, retryingByKey };
  });
  if (releaseComputerUse) setComputerUseShortcut(false);
}

export function onUsage(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const parsed = parseUsage(event.data);
  const totals = parsed ? addTurnUsage(event.runId, parsed) : null;
  // Context meter reads occupancy, not a multi-step billing sum: when an
  // engine carries both (OMP ACP's `context_usage`), feed only occupancy to
  // `session.usage` while `turnUsage` keeps the billed total for the message
  // row. A compaction report carries only the new occupancy, so the window is
  // taken from the last snapshot that had one (see mergeUsage).
  const prev = deps.get().bySession[key]?.usage;
  const occupancy = occupancyUsageOf(event.data);
  patchSession(deps.set, key, {
    usage: mergeUsage(occupancy, prev),
    ...(totals ? { turnUsage: usageSnapshot(totals) } : {}),
  });
}

/** Fold one report into its run's running total. */
function addTurnUsage(runId: string, parsed: ParsedUsage): ParsedUsage {
  const prev = turnUsageTotals.get(runId);
  const totals: ParsedUsage = {
    input: (prev?.input ?? 0) + parsed.input,
    output: (prev?.output ?? 0) + parsed.output,
    cacheRead: (prev?.cacheRead ?? 0) + parsed.cacheRead,
    cacheWrite: (prev?.cacheWrite ?? 0) + parsed.cacheWrite,
    total: 0,
    // A later report may omit the window; the last one that reported it wins.
    contextWindow: parsed.contextWindow ?? prev?.contextWindow,
  };
  totals.total = totals.input + totals.output + totals.cacheRead + totals.cacheWrite;
  turnUsageTotals.set(runId, totals);
  return totals;
}

/** Engine-shaped snapshot of a running total: parseUsage reads it back, and
 *  every consumer downstream (strip, row, breakdown) stays engine-agnostic. */
function usageSnapshot(totals: ParsedUsage): Record<string, number> {
  return {
    input_tokens: totals.input,
    output_tokens: totals.output,
    cache_read_input_tokens: totals.cacheRead,
    cache_creation_input_tokens: totals.cacheWrite,
    ...(totals.contextWindow ? { model_context_window: totals.contextWindow } : {}),
  };
}

// A resumed turn can end between a local send and its ACK (or just after
// the ACK). Settle the old rows, but leave the composer and queue to the
// registered send. Remember the overlap even after the old route is gone.
function hasLocalSuccessor(event: ChatEngineEvent, key: string): boolean {
  if (event.engine !== "claude") return false;
  for (const [id, lifecycle] of runLifecycles) {
    if (id !== event.runId && runRouting.get(id) === key && !stoppingRuns.has(id)) {
      lifecycle.priorTurnSettled = true;
      return true;
    }
  }
  return false;
}

function flushLastFrame(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const buffered = flushInternalFrameDelta(event.runId);
  if (buffered) {
    bufferStreamPart(
      key,
      "delta",
      buffered,
      stampedModel(deps, event.engine, key),
      stampedEffort(deps, event.engine, key),
    );
  }
}

export function uncertainOpenCodeResult(event: ChatEngineEvent): boolean {
  return event.engine === "opencode" && event.kind === "error" && typeof event.data === "string" &&
    (event.data === "CCGUI_OPENCODE_STOP_UNCONFIRMED" || event.data.startsWith("CCGUI_OPENCODE_RECEIPT_LOST: "));
}

// The launch object survives a legacy run-id change on acknowledgement.
// A weak key lets teardown release the intent even when no terminal arrives.
const failedStops = new WeakMap<object, string>();
// An observing client has no launch object. Bind its intent to the specific
// adoption, and release it with the run on settlement or orphan cleanup.
const failedObservedStops = new Map<string, { turn: number; error: string }>();

export function rememberFailedStop(runId: string, observedTurn?: number) {
  const launch = runLifecycles.get(runId);
  const error = i18n.t("chat.stopFailed");
  if (launch) failedStops.set(launch, error);
  else if (observedTurn !== undefined) failedObservedStops.set(runId, { turn: observedTurn, error });
}

export function settleInterruptedRun(
  { get, set }: Pick<EngineEventDeps, "get" | "set">, key: string, runId: string,
) {
  finishRunLifecycle(runId, "cancelled");
  if (!settledRuns.has(runId)) recordTerminal(runId, "error");
  runRouting.delete(runId);
  untrackRun(runId);
  dropRunUsage(runId);
  if (askLoops.get(key)?.runId === runId) askLoops.delete(key);
  const session = get().bySession[key];
  if (session) patchSession(set, key, {
    settledRunIds: rememberSettledRun(session, runId),
    messages: cancelPendingQuestions(session.messages, [runId]),
  });
}

export function settleInterruptedSession(
  set: EngineEventDeps["set"], key: string, stopError = i18n.t("chat.stopFailed"),
) {
  retryingKeys.delete(key);
  const pending = drainPending(key);
  set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    const messages = settleLiveRows(applyPendingStream(cur, pending));
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          messages: cancelPendingQuestions(messages),
          streaming: false,
          interrupted: true,
          error: cur.error === stopError ? null : cur.error,
          compaction: null,
          turnUsage: null,
          resumedRunId: undefined,
          turnStartedAt: null,
          retry: null,
        },
      },
      streamingByKey: setSessionFlag(s.streamingByKey, key, false),
      retryingByKey: setSessionFlag(s.retryingByKey, key, false),
    };
  });
}

/** A matching terminal can confirm Stop after the IPC failed. The session
 * buffer, warnings and queue may already belong to a later launch. */
function settleAfterFailedStop(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const launch = runLifecycles.get(event.runId);
  const observed = failedObservedStops.get(event.runId);
  const stopError = launch ? failedStops.get(launch) : observed?.error;
  if (!stopError) return false;
  const session = deps.get().bySession[key];
  const latest = session?.messages.findLast(row => row.role === "user")?.liveTurnId;
  const newer = launch ? latest && latest !== launch.turnId : session?.observedTurn !== observed?.turn;
  dispatchNormalized(event, { status: "cancelled" });
  settleInterruptedRun(deps, key, event.runId);
  if (session && !newer && !routedRunsFor(key).length) {
    settleInterruptedSession(deps.set, key, stopError);
    if (uncertainOpenCodeResult(event)) onWarn(event, key, deps);
    void deps.refreshSessionUsage?.(key).catch(() => {});
  }
  return true;
}

export function onError(
  notices: EventNotifications,
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  if (settleAfterFailedStop(event, key, deps)) return;
  const rawError = typeof event.data === "string" ? event.data : "";
  const providerError = event.engine === "codex" ? codexProviderError(rawError) : null;
  const errorMessage = providerError?.message ?? localizedEngineError(rawError);
  const uncertain = uncertainOpenCodeResult(event);
  flushLastFrame(event, key, deps);
  clearRetry(key, deps);
  // A round cannot outlive its turn: the CLI's question died with it.
  if (askLoops.get(key)?.runId === event.runId) askLoops.delete(key);
  if (deps.get().bySession[key]?.compaction) patchSession(deps.set, key, { compaction: null });
  // Fold unflushed chunks into rows and settle them: the turn stops here,
  // and the scheduled flush must not write them in after the fact.
  const prev = deps.get().bySession[key] ?? EMPTY_SESSION;
  const continuing = prev.resumedRunId === event.runId && hasLocalSuccessor(event, key);
  const owner = providerError && !continuing && !prev.interrupted
    ? runLifecycles.get(event.runId) : undefined;
  const input = owner?.sessionId && sessionKey(owner.engine, owner.sessionId, owner.workspace.path) === key
    ? owner.codexInput : undefined;
  const pending = drainPending(key);
  deps.set((s) => {
    const cur = s.bySession[key] ?? EMPTY_SESSION;
    let messages = settleLiveRows(applyPendingStream(
      cur, pending, s.models[event.engine],
      pending && !pending.effort ? stampedEffort(deps, event.engine, key) : null,
    ));
    const durationMs = cur.turnStartedAt
      ? Math.max(0, Date.now() - cur.turnStartedAt)
      : null;
    if (durationMs != null && cur.streaming) {
      messages = stampReply(messages, turnStartIndex(messages, cur.observedTurn), { durationMs });
    }
    // A late history page can renumber the row. The local run still owns
    // its input, but only remove a bubble if its identity is unambiguous.
    const restored = input && s.bySession[key] && !s.archivedSessionKeys[key] &&
      !s.drafts[key] && isEmptyAttachments(s.composerAttachments[key])
      ? { text: input.text, images: input.images } : undefined;
    if (restored && input) messages = messages.filter(row => row !== input.row);
    return {
      ...(restored && { drafts: { ...s.drafts, [key]: restored.text } }),
      ...(restored?.images.length && {
        composerAttachments: { ...s.composerAttachments, [key]: { ...EMPTY_ATTACHMENTS, images: restored.images } },
      }),
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          messages,
          error: cur.deliveryUncertain ? cur.error : errorMessage,
          codexProviderConflict: providerError?.channel && !continuing && !cur.interrupted
            ? { message: errorMessage, channel: providerError.channel, restored } : undefined,
          deliveryUncertain: cur.deliveryUncertain || uncertain,
          resumedRunId: undefined,
          streaming: continuing,
          turnStartedAt: continuing ? cur.turnStartedAt : null,
          turnUsage: null,
          settledRunIds: rememberSettledRun(cur, event.runId),
        },
      },
      streamingByKey: setSessionFlag(s.streamingByKey, key, continuing),
      retryingByKey: setSessionFlag(s.retryingByKey, key, false),
    };
  });
  // The run is over: drop its routing entry and usage bookkeeping so the
  // maps cannot grow forever.
  runRouting.delete(event.runId);
  untrackRun(event.runId);
  dropRunUsage(event.runId);
  // Failed turns can still create a transcript; index it just as onDone does.
  ipc.rescanSessions().catch(() => {});
  deps.markUnseenIfBackground(key);
  dispatchNormalized(event);
  finishRunLifecycle(event.runId, "failed", typeof event.data === "string" ? event.data : undefined, event.sessionId);
  if (!prev.interrupted) {
    if (looksLikeDisconnection(rawError)) {
      void notices.notifyInterrupted(key, errorMessage);
    } else {
      void notices.notifyTurnError(key, errorMessage);
    }
  }
  void deps.refreshSessionUsage?.(key).catch(() => {});
  // An error settles the turn exactly like done does — the messages typed
  // behind it are the user's next step, and parking them here left the queue
  // stuck until it was sent or cleared by hand. A stop is still the user's
  // own call: that queue stays parked.
  // A provider mismatch blocks the entire thread. Keep queued input here
  // until the user restores the old channel or chooses what to send next.
  if (!providerError && !prev.interrupted && !continuing && !prev.deliveryUncertain && !uncertain &&
      rawError !== "CCGUI_OPENCODE_SESSION_BUSY") deps.drainQueue(key);
  scheduleIncompleteHistoryReload(key, deps);
  deps.refreshSubagentStatus?.(key);
}

function localizedEngineError(message: string): string {
  if (message.startsWith("CCGUI_CODEX_CLI_NOT_FOUND:")) return i18n.t("chat.codexCliNotFound");
  const codexSpawn = "failed to spawn codex app-server: ";
  if (message.startsWith(codexSpawn)) {
    return i18n.t("chat.codexLaunchFailed", { detail: message.slice(codexSpawn.length) });
  }
  if (message.startsWith("CCGUI_CODEX_MANUAL_UNAVAILABLE")) return i18n.t("chat.codexManualUnavailable");
  if (message === "CCGUI_FOLLOWUP_TIMEOUT") return i18n.t("chat.followupTimeout");
  if (message === "CCGUI_FOLLOWUP_REPLY_FAILED") return i18n.t("chat.followupReplyFailed");
  if (message === "CCGUI_FOLLOWUP_CHANGED") return i18n.t("chat.followupChanged");
  if (message === "CCGUI_OPENCODE_STOP_UNCONFIRMED") return i18n.t("chat.opencodeStopUnconfirmed");
  if (message === "CCGUI_OPENCODE_SESSION_BUSY") return i18n.t("chat.opencodeSessionBusy");
  const lostReceipt = "CCGUI_OPENCODE_RECEIPT_LOST: ";
  if (message.startsWith(lostReceipt)) {
    return i18n.t("chat.opencodeReceiptLost", { detail: message.slice(lostReceipt.length) });
  }
  const permissionFailure = "CCGUI_OPENCODE_PERMISSION_REPLY_FAILED: ";
  if (message.startsWith(permissionFailure)) {
    return i18n.t("chat.opencodePermissionReplyFailed", { detail: message.slice(permissionFailure.length) });
  }
  if (message === "CCGUI_QODER_MCP_LOGIN_INCOMPLETE") {
    return i18n.t("chat.qoderMcpLoginIncomplete");
  }
  if (message === "CCGUI_QODER_MODEL_ID_UNSUPPORTED") {
    return i18n.t("chat.qoderModelIdUnsupported");
  }
  return message;
}

/**
 * Guess whether a turn error is a connection/stream interruption rather than
 * a request failure, so it can raise the dedicated "interrupted" notice.
 * Heuristic over the error text: the engine event carries no error class.
 * Known false positives: request-level timeouts ("request timeout after 30s",
 * "turn/start timed out") are classified as interruptions; a "session
 * interrupted by user" echo from the CLI never reaches here (gated by
 * `prev.interrupted` upstream).
 */
function looksLikeDisconnection(errText: string): boolean {
  return /中断|disconnect|abort|timeout|timed out/i.test(errText);
}

export function onWarn(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  // Non-terminal notice (e.g. an upstream 429 the CLI is retrying): show the
  // banner, but the turn is still alive — streaming state, unflushed chunks,
  // and run routing all stay untouched. Cleared by onDone when the turn
  // recovers, overwritten by onError if it ends up failing.
  if (deps.get().bySession[key]?.deliveryUncertain) return;
  patchSession(deps.set, key, {
    error: localizedEngineError(event.data as string),
    ...(uncertainOpenCodeResult(event) ? { deliveryUncertain: true } : {}),
  });
}

/** A tool-only or failed turn has no reply to stamp. Never search past its
 * start, even when the prompt is missing on an observing client. */
function stampReply(messages: Message[], start: number, fields: Partial<Message>): Message[] {
  for (let i = messages.length - 1; i >= start; i--) {
    if (messages[i].role !== "assistant") continue;
    const next = messages.slice();
    next[i] = { ...messages[i], ...fields };
    return next;
  }
  return messages;
}

type Session = ChatStore["bySession"][string];

function settleUsage(event: ChatEngineEvent, prev: Session) {
  const data = event.data as { usage: unknown };
  // Occupancy for the context meter: the newest single report (claude's one
  // payload carries the turn's totals; OMP ACP separates `context_usage` from
  // the top-level multi-step billing sum).
  const turnTotals = turnUsageTotals.get(event.runId);
  const doneOccupancy = occupancyUsageOf(data.usage);
  let settledUsage = mergeUsage(turnTotals ? prev.usage : doneOccupancy, prev.usage);
  const finalWindow = reportedContextWindow(data.usage);
  if (finalWindow && settledUsage && typeof settledUsage === "object") {
    settledUsage = { ...settledUsage, model_context_window: finalWindow };
  }
  // The row tells the reader what the reply cost: every report of this run
  // summed (or the top-level billing payload in `done` when no `usage` event
  // preceded it), which for a multi-request reply is more than its last request.
  turnUsageTotals.delete(event.runId);
  dropStreamDisplayContext(event.runId);
  // A missing or window-only report can reuse the session's occupancy for
  // the meter, but cannot tell us what this reply cost.
  const billing = turnTotals ?? parseUsage(data.usage);
  const finalUsage = !billing
    ? null
    : !turnTotals && doneOccupancy === data.usage
      ? settledUsage
      : mergeUsage(usageSnapshot(billing), settledUsage);
  return { settledUsage, finalUsage };
}

function settleReply(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
  prev: Session,
  continuing: boolean,
) {
  const { settledUsage, finalUsage } = settleUsage(event, prev);
  // Fold the turn's last unflushed chunks (the final sink batch can arrive
  // in the same frame as done), then settle every live row: the streamed
  // text the user watched arrive *is* the final message.
  const pending = drainPending(key);
  deps.set((s) => {
    const cur = s.bySession[key] ?? EMPTY_SESSION;
    const turnStart = cur.turnStartedAt ?? prev.turnStartedAt;
    const durationMs = turnStart ? Math.max(0, Date.now() - turnStart) : null;
    const model = stampedModel(deps, event.engine, key);
    const effort = stampedEffort(deps, event.engine, key);
    const settled = settleLiveRows(applyPendingStream(cur, pending, s.models[event.engine], effort));
    // Stamp usage, durationMs, effort, and model onto the turn's last assistant message.
    // The response check rides along so the settled row keeps the record
    // after the tail indicator (and its badge) unmounts.
    const settledCheck = cur.responseCheck ?? null;
    const start = cur.streaming ? turnStartIndex(settled, cur.observedTurn) : settled.length;
    const messages = stampReply(settled, start, {
      ...(finalUsage ? { usage: finalUsage } : {}),
      ...(durationMs != null ? { durationMs } : {}),
      ...(effort ? { effort } : {}),
      ...(model ? { model } : {}),
      ...(settledCheck ? { responseCheck: settledCheck } : {}),
    });
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          messages,
          error: cur.deliveryUncertain ? cur.error : null,
          resumedRunId: undefined,
          streaming: continuing,
          turnStartedAt: continuing ? cur.turnStartedAt : null,
          usage: settledUsage,
          turnUsage: null,
          interrupted: false,
          settledRunIds: rememberSettledRun(cur, event.runId),
        },
      },
      streamingByKey: setSessionFlag(s.streamingByKey, key, continuing),
      retryingByKey: setSessionFlag(s.retryingByKey, key, false),
    };
  });
}

export function onDone(
  notices: EventNotifications,
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  if (settleAfterFailedStop(event, key, deps)) return;
  // `system/init` advertises the `/` picker's CLI commands, but a SessionStart
  // hook can announce the session before init arrives. Refresh once the turn
  // settles so a catalog fetched during the hook window is not cached for its
  // full TTL.
  if (event.engine === "claude") invalidateSlashCommandCatalog();
  clearRetry(key, deps);
  if (askLoops.get(key)?.runId === event.runId) askLoops.delete(key);
  if (deps.get().bySession[key]?.compaction) patchSession(deps.set, key, { compaction: null });
  const prev = deps.get().bySession[key] ?? EMPTY_SESSION;
  const continuing = prev.resumedRunId === event.runId && hasLocalSuccessor(event, key);
  flushLastFrame(event, key, deps);
  settleReply(event, key, deps, prev, continuing);
  // The run is over: drop its routing entry so the map cannot grow forever.
  runRouting.delete(event.runId);
  const cancelled = prev.interrupted;
  dispatchNormalized(event, { status: cancelled ? "cancelled" : "completed" });
  finishRunLifecycle(event.runId, cancelled ? "cancelled" : "completed", undefined, event.sessionId);
  untrackRun(event.runId);
  scheduleIncompleteHistoryReload(key, deps);
  // Native file changed; refresh list cache in background.
  void ipc.rescanSessions().catch(() => {});
  deps.markUnseenIfBackground(key);
  // 一轮对话落定（正常完成或被用户中断）时计数；是否到节奏、用哪个 Bot
  // 复盘由记忆模块判断（features/bots/memory-review.ts）。
  deps.turnSettled?.(key);
  // An interrupted turn settles here too: keep the queue parked — the user
  // stopped the session, the next message is theirs to send.
  if (!prev.interrupted) {
    const finalMessages = deps.get().bySession[key]?.messages ?? [];
    // A card this turn ended on (question, plan review, trailing grant) may
    // have raised its own notice already; notifyTurnComplete skips the second.
    const start = prev.streaming ? turnStartIndex(finalMessages, prev.observedTurn) : finalMessages.length;
    void notices.notifyTurnComplete(key, turnReplyText(finalMessages, start), turnAwaitsUser(finalMessages, start));
    if (!continuing && !prev.deliveryUncertain) deps.drainQueue(key);
    // Claude's result line and OMP ACP's prompt result report the turn's
    // summed usage (every request of the turn added up), and OMP's ACP
    // `usage_update` only carries total `used`/`size` without the per-bucket
    // breakdown — so re-read the latest per-message snapshot from the session
    // file once the engine has settled it (preserving `model_context_window`
    // via `mergeUsage`). /compact turns need the same re-read on every engine.
    const lastUser = prev.messages.findLast((m) => m.role === "user");
    const compactTurn = Boolean(lastUser?.text.trim().startsWith("/compact"));
    if (event.engine === "claude" || event.engine === "omp" || compactTurn) {
      setTimeout(() => {
        deps.refreshSessionUsage?.(key)?.catch(() => {});
      }, 400);
    }
  }
  deps.refreshSubagentStatus?.(key);
}
