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
  drainPendingRun,
  stoppingRuns,
  hasUnackedSend,
  staleRunKey,
  patchSession,
  rememberSettledRun,
  runRouting,
  recordTerminal,
  setSessionFlag,
  settleLiveRows,
  settleLiveRowsForRun,
  touchRun,
  untrackRun,
  retryingKeys,
} from "./stream";
import type { ChatStore } from "../store";
import { askLoops } from "./ask-loop";
import { EMPTY_ATTACHMENTS, isEmptyAttachments } from "./attachments";
import { sessionKey } from "./persistence";
import { hasReportedCacheRead, hasReportedInput, hasReportedOutput, mergeUsage, occupancyUsageOf, parseUsage, reportedContextWindow, type ParsedUsage } from "../usage";
import type { ChatEngineEvent, EngineEventDeps, EventNotifications } from "./engine-events";
import {
  runLifecycles,
  scheduleIncompleteHistoryReload,
  dispatchNormalized,
  flushInternalFrameDelta,
  finishRunLifecycle,
} from "./engine-lifecycle";
import { migrateStreamDisplayContext, stampedModel, stampedEffort, dropStreamDisplayContext, clearRetry } from "./engine-display";

// 精确停止等待 IPC 回执时暂存终态，避免终态提前清理共享会话键。
export const interruptingRunTerminals = new Map<string, ChatEngineEvent[]>();

/** A revision replaces its step's counters and evidence. The reader consumes
 * disjoint generation windows, so their durations belong to the whole run. */
interface UsageStep {
  billing: ParsedUsage | null;
  timed: boolean;
  untimedOutput: boolean;
  outputReported: boolean;
  cacheComplete: boolean;
}

interface TurnMetrics {
  steps: Map<string, UsageStep>;
  latestStepId?: string;
  occupancy?: unknown;
  totals: ParsedUsage;
  reportedSteps: number;
  generationMs: number;
  untimedSteps: number;
  missingOutputs: number;
  incompleteCaches: number;
  published?: { snapshot: Record<string, number>; get: EngineEventDeps["get"]; set: EngineEventDeps["set"] };
}

const turnMetrics = new Map<string, TurnMetrics>();
export function hasRunGenerationMetrics(runId: string): boolean {
  return turnMetrics.has(runId);
}

function assistantRowIndexForRun(
  messages: Message[],
  runId: string,
): number {
  for (let index = messages.length - 1; index >= 0; index--) {
    const message = messages[index];
    if (message.role === "assistant" && message.runId === runId) {
      return index;
    }
  }
  return -1;
}

function releaseRunMetrics(runId: string) {
  const published = turnMetrics.get(runId)?.published;
  turnMetrics.delete(runId);
  dropStreamDisplayContext(runId);
  return published;
}

/** A legacy ACK can change the id after the first chunks and usage already
 * arrived under the requested id. Drain before relabeling to keep frame order. */
export function migrateRunOutput(from: string, to: string, key: string, deps: EngineEventDeps) {
  const metrics = turnMetrics.get(from);
  if (metrics) {
    turnMetrics.delete(from);
    turnMetrics.set(to, metrics);
  }
  migrateStreamDisplayContext(from, to);
  const session = deps.get().bySession[key];
  if (!session) return;
  const rows = applyPendingStream(session, drainPending(key));
  if (rows.some(row => row.runId === from)) {
    patchSession(deps.set, key, {
      messages: rows.map(row => row.runId === from ? { ...row, runId: to } : row),
    });
  } else if (rows !== session.messages) {
    patchSession(deps.set, key, { messages: rows });
  }
}

/** Stop may have retired the route already, and session adoption may have
 * moved the strip. Only clear the exact snapshot this run last published. */
export function dropRunUsage(runId: string) {
  const published = releaseRunMetrics(runId);
  if (!published) return;
  const { bySession } = published.get();
  const key = Object.keys(bySession).find(key => bySession[key].turnUsage === published.snapshot);
  if (key) patchSession(published.set, key, { turnUsage: null });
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
    if (buffered) bufferStreamPart(key, "delta", buffered, null, null, runId);
    finishRunLifecycle(runId, "failed");
  }
  set((s) => {
    let streamingByKey = s.streamingByKey;
    let retryingByKey = s.retryingByKey;
    let bySession = s.bySession;
    for (const [key, ids] of byKey) {
      if (runningKeys.has(key)) {
        const cur = bySession[key];
        if (!cur) {
          for (const runId of ids) drainPendingRun(EMPTY_SESSION, key, runId);
          continue;
        }
        let messages = cur.messages;
        for (const runId of ids) {
          messages = settleLiveRowsForRun(drainPendingRun({ ...cur, messages }, key, runId), runId);
        }
        messages = cancelPendingQuestions(messages, ids);
        const nextSettled = rememberSettledRun(cur, ...ids);
        if (messages !== cur.messages || nextSettled !== cur.settledRunIds) {
          if (bySession === s.bySession) bySession = { ...s.bySession };
          bySession[key] = {
            ...cur,
            messages,
            settledRunIds: nextSettled,
          };
        }
        if (ids.some(id => ownsComputerUse(cur, id))) releaseComputerUse = true;
        continue;
      }
      const cur = bySession[key];
      const idle = !hasUnackedSend(key);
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

function usageStepIdOf(event: ChatEngineEvent): string | undefined {
  const top = event as unknown as { usage_step_id?: unknown; usageStepId?: unknown };
  if (typeof top.usage_step_id === "string" && top.usage_step_id) return top.usage_step_id;
  if (typeof top.usageStepId === "string" && top.usageStepId) return top.usageStepId;
  const data = event.data as {
    usage_step_id?: unknown;
    usageStepId?: unknown;
    usage?: { usage_step_id?: unknown; usageStepId?: unknown } | null;
  } | null | undefined;
  if (typeof data?.usage_step_id === "string" && data.usage_step_id) return data.usage_step_id;
  if (typeof data?.usageStepId === "string" && data.usageStepId) return data.usageStepId;
  if (typeof data?.usage?.usage_step_id === "string" && data.usage.usage_step_id) {
    return data.usage.usage_step_id;
  }
  if (typeof data?.usage?.usageStepId === "string" && data.usage.usageStepId) {
    return data.usage.usageStepId;
  }
  return undefined;
}

export function onUsage(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const billing = parseUsage(event.data);
  const previous = deps.get().bySession[key]?.usage;
  const occupancy = occupancyUsageOf(event.data);
  if (!billing && occupancy !== event.data) {
    // A context update is not a response boundary. The host may have
    // closed a real generation span on this event before sending the bill.
    const turn = metricsForRun(event.runId);
    turn.generationMs += generationSpan(event);
    turn.occupancy = mergeUsage(occupancy, previous);
    patchSession(deps.set, key, { usage: turn.occupancy });
    return;
  }
  const turn = recordUsageStep(event, event.data, billing, generationSpan(event));
  const usage = stepOccupancy(turn, event, event.data, previous);
  if (usage !== previous || !("occupancy" in turn)) turn.occupancy = usage;
  // Keep the latest occupancy for the meter and whole-turn billing for the strip.
  const turnUsage = turn.reportedSteps ? usageSnapshot(turn.totals, turn.incompleteCaches === 0) : null;
  turn.published = turnUsage ? { snapshot: turnUsage, get: deps.get, set: deps.set } : undefined;
  patchSession(deps.set, key, {
    usage,
    turnUsage,
  });
}

/** A tokenless boundary affects completeness, not the last known occupancy.
 * An update for an earlier id may revise billing without moving the gauge. */
function stepOccupancy(turn: TurnMetrics, event: ChatEngineEvent, data: unknown, previous: unknown) {
  const occupancy = occupancyUsageOf(data);
  if (usageStepIdOf(event) !== turn.latestStepId) return previous;
  if (!parseUsage(occupancy)) {
    const window = reportedContextWindow(occupancy);
    return window ? mergeUsage({ model_context_window: window }, previous) : previous;
  }
  return mergeUsage(occupancy, previous);
}

function generationSpan(event: ChatEngineEvent): number {
  const ms = event.genMs;
  return typeof ms === "number" && Number.isFinite(ms) && ms > 0 ? ms : 0;
}

/** Keep the running sum and completeness counts in sync without rescanning
 * all earlier steps. Unkeyed reports contribute once and need no retention. */
function applyUsageStep(turn: TurnMetrics, step: UsageStep, sign: 1 | -1) {
  const { billing } = step;
  if (billing) {
    turn.reportedSteps += sign;
    turn.totals.input += sign * billing.input;
    turn.totals.output += sign * billing.output;
    turn.totals.cacheRead += sign * billing.cacheRead;
    turn.totals.cacheWrite += sign * billing.cacheWrite;
    turn.totals.total += sign * billing.total;
  }
  if (!step.timed) turn.untimedSteps += sign;
  if (!step.outputReported) turn.missingOutputs += sign;
  if (!step.cacheComplete) turn.incompleteCaches += sign;
}

function metricsForRun(runId: string): TurnMetrics {
  let turn = turnMetrics.get(runId);
  if (!turn) {
    turn = {
      steps: new Map(),
      totals: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
      reportedSteps: 0,
      generationMs: 0,
      untimedSteps: 0,
      missingOutputs: 0,
      incompleteCaches: 0,
    };
    turnMetrics.set(runId, turn);
  }
  return turn;
}

function recordUsageStep(
  event: ChatEngineEvent,
  data: unknown,
  billing: ParsedUsage | null,
  span: number,
): TurnMetrics {
  const turn = metricsForRun(event.runId);
  const id = usageStepIdOf(event);
  const previous = id ? turn.steps.get(id) : undefined;
  // A cache-only correction can retain the same output's timing. A later
  // disjoint span cannot account for output already produced without timing.
  const sameOutput = previous?.timed && previous.billing?.output === billing?.output;
  const untimedOutput = !!previous?.untimedOutput || (!span && !sameOutput && !!billing?.output);
  const step: UsageStep = {
    billing,
    timed: !untimedOutput && (span > 0 || !!sameOutput),
    untimedOutput,
    outputReported: hasReportedOutput(data),
    cacheComplete: hasReportedCacheRead(data) && hasReportedInput(data),
  };
  if (previous) applyUsageStep(turn, previous, -1);
  else turn.latestStepId = id;
  if (id) turn.steps.set(id, step);
  applyUsageStep(turn, step, 1);
  turn.generationMs += span;
  if (turn.latestStepId === id) {
    turn.totals.contextWindow = reportedContextWindow(data) ?? turn.totals.contextWindow;
  }
  return turn;
}

/** Settle billing independently of session occupancy. Only the window size
 * may carry over from a previous turn to the reply. */
function settleTurnMetrics(event: ChatEngineEvent, previousUsage: unknown) {
  const usage = (event.data as { usage?: unknown } | null)?.usage;
  const doneBilling = parseUsage(usage);
  const turn = turnMetrics.get(event.runId);
  let doneMs = generationSpan(event);
  // These adapters can supply an authoritative whole-turn output count.
  // Codex app-server and OpenCode instead repeat the last response at done.
  const hasTurnTotal = ["claude", "omp", "qoder", "qoder-cn", "minimax", "grok", "agy", "kimi"]
    .includes(event.engine) && doneBilling != null && hasReportedOutput(usage);
  const stepId = usageStepIdOf(event);
  if (turn && !hasTurnTotal && doneBilling && stepId) {
    // A keyed terminal can finish a step. An untimed echo of an existing
    // snapshot contributes neither new counters nor a missing timing window.
    recordUsageStep(event, usage, doneBilling, doneMs);
    doneMs = 0;
  }
  const totals = turn?.reportedSteps ? turn.totals : null;
  const billing = hasTurnTotal ? doneBilling : totals ?? doneBilling;
  const elapsed = (turn?.generationMs ?? 0) + doneMs;
  // Without an authoritative total, every timed span needs its own output
  // counter. A trailing unassigned span makes the response sum incomplete.
  const timingComplete = !turn || (turn.untimedSteps === 0 &&
    (hasTurnTotal || (turn.missingOutputs === 0 && doneMs === 0)));
  const measured = billing && billing.output > 0 && elapsed > 0 && timingComplete;

  // Only reuse a missing terminal cache read if it covers exactly the same
  // billing scope. An explicit zero always wins over an earlier cache hit.
  const reuseCache = hasTurnTotal && !hasReportedCacheRead(usage) && hasReportedInput(usage)
    && turn?.incompleteCaches === 0 && totals && doneMs === 0
    && totals.input === doneBilling.input && totals.output === doneBilling.output
    && totals.cacheWrite === doneBilling.cacheWrite;
  const cacheReadReported = !!billing && (hasTurnTotal || !turn
    ? !!reuseCache || (hasReportedCacheRead(usage) && hasReportedInput(usage))
    : turn.incompleteCaches === 0);

  // A dedicated context_usage can update the meter even after step reports.
  // Otherwise keep the latest step's occupancy, never the multi-step sum.
  const occupancy = occupancyUsageOf(usage);
  // An older run can finish after another run has published its occupancy,
  // even after that other run has already settled. Keep the bill run-local.
  const superseded = turn && "occupancy" in turn && turn.occupancy !== previousUsage;
  let settledUsage = superseded ? previousUsage : turn && stepId && !hasTurnTotal
    ? stepOccupancy(turn, event, usage, previousUsage)
    : mergeUsage(totals && occupancy === usage ? null : occupancy, previousUsage);
  const window = turn && stepId && stepId !== turn.latestStepId && !hasTurnTotal
    ? reportedContextWindow(settledUsage)
    : reportedContextWindow(usage) ?? reportedContextWindow(settledUsage);
  if (!superseded && window && settledUsage && typeof settledUsage === "object") {
    settledUsage = { ...settledUsage, model_context_window: window };
  }
  const finalUsage = billing ? usageSnapshot(billing, cacheReadReported) : null;
  if (finalUsage && reuseCache) finalUsage.cache_read_input_tokens = totals.cacheRead;
  if (finalUsage && window) finalUsage.model_context_window = window;

  return {
    settledUsage,
    finalUsage,
    cacheReadReported,
    generationMs: measured ? elapsed : undefined,
    generationOutputTokens: measured ? billing.output : undefined,
  };
}

/** Engine-shaped snapshot of a running total: parseUsage reads it back, and
 *  every consumer downstream (strip, row, breakdown) stays engine-agnostic. */
function usageSnapshot(totals: ParsedUsage, cacheReadReported: boolean): Record<string, number> {
  return {
    input_tokens: totals.input,
    output_tokens: totals.output,
    ...(totals.total !== totals.input + totals.output + totals.cacheRead + totals.cacheWrite
      ? { total_tokens: totals.total } : {}),
    ...(cacheReadReported || totals.cacheRead > 0 ? { cache_read_input_tokens: totals.cacheRead } : {}),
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
      event.runId,
    );
  }
}

export function uncertainOpenCodeResult(event: ChatEngineEvent): boolean {
  return event.engine === "opencode" && event.kind === "error" && typeof event.data === "string" &&
    (event.data === "CCGUI_OPENCODE_STOP_UNCONFIRMED" || event.data.startsWith("CCGUI_OPENCODE_RECEIPT_LOST: "));
}

export function onError(
  notices: EventNotifications,
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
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
  const anotherRunIsActive = [...runRouting.entries()].some(
    ([runId, routedKey]) => runId !== event.runId && routedKey === key,
  );
  const continuing = prev.resumedRunId === event.runId && hasLocalSuccessor(event, key);
  const liveContinuation = anotherRunIsActive || continuing;
  const published = releaseRunMetrics(event.runId);
  const owner = providerError && !liveContinuation && !prev.interrupted
    ? runLifecycles.get(event.runId) : undefined;
  const input = owner?.sessionId && sessionKey(owner.engine, owner.sessionId, owner.workspace.path) === key
    ? owner.codexInput : undefined;
  const pending = drainPending(key);
  deps.set((s) => {
    const cur = s.bySession[key] ?? EMPTY_SESSION;
    let messages = applyPendingStream(
      cur, pending, deps.get().models[event.engine] || null,
      stampedEffort(deps, event.engine, key),
    );
    messages = settleLiveRowsForRun(messages, event.runId);
    const durationMs = cur.turnStartedAt
      ? Math.max(0, Date.now() - cur.turnStartedAt)
      : null;
    const assistantIndex = assistantRowIndexForRun(messages, event.runId);
    if (durationMs != null && assistantIndex >= 0) {
      messages = [
        ...messages.slice(0, assistantIndex),
        { ...messages[assistantIndex], durationMs },
        ...messages.slice(assistantIndex + 1),
      ];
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
          codexProviderConflict: providerError?.channel && !liveContinuation && !cur.interrupted
            ? { message: errorMessage, channel: providerError.channel, restored } : undefined,
          deliveryUncertain: cur.deliveryUncertain || uncertain,
          resumedRunId: undefined,
          streaming: liveContinuation,
          turnStartedAt: liveContinuation ? cur.turnStartedAt : null,
          turnUsage: liveContinuation && cur.turnUsage !== published?.snapshot ? cur.turnUsage : null,
          settledRunIds: rememberSettledRun(cur, event.runId),
        },
      },
      streamingByKey: setSessionFlag(s.streamingByKey, key, liveContinuation),
      retryingByKey: setSessionFlag(s.retryingByKey, key, false),
    };
  });
  // The run is over: drop its routing entry and usage bookkeeping so the
  // maps cannot grow forever.
  runRouting.delete(event.runId);
  untrackRun(event.runId);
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
  if (!providerError && !prev.interrupted && !liveContinuation && !prev.deliveryUncertain && !uncertain &&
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

type Session = ChatStore["bySession"][string];

function settleReply(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
  prev: Session,
  liveContinuation: boolean,
) {
  const { settledUsage, finalUsage, cacheReadReported, generationMs, generationOutputTokens } =
    settleTurnMetrics(event, prev.usage);
  const published = releaseRunMetrics(event.runId);
  // Fold the turn's last unflushed chunks (the final sink batch can arrive
  // in the same frame as done), then settle this run's live rows: the streamed
  // text the user watched arrive *is* the final message.
  const pending = drainPending(key);
  deps.set((s) => {
    const cur = s.bySession[key] ?? EMPTY_SESSION;
    let messages = applyPendingStream(
      cur, pending, deps.get().models[event.engine] || null,
      stampedEffort(deps, event.engine, key),
    );
    messages = settleLiveRowsForRun(messages, event.runId);
    const turnStart = cur.turnStartedAt ?? prev.turnStartedAt;
    const durationMs = turnStart ? Math.max(0, Date.now() - turnStart) : null;
    const model = stampedModel(deps, event.engine, key);
    const effort = stampedEffort(deps, event.engine, key);
    // A tool-only turn must not rewrite the assistant reply from an earlier turn.
    // The response check rides along so the settled row keeps the record
    // after the tail indicator (and its badge) unmounts.
    const settledCheck = cur.responseCheck ?? null;
    const assistantIndex = assistantRowIndexForRun(messages, event.runId);
    if (assistantIndex >= 0) {
      messages = [
        ...messages.slice(0, assistantIndex),
        {
          ...messages[assistantIndex],
          ...(finalUsage ? { usage: finalUsage } : {}),
          ...(durationMs != null ? { durationMs } : {}),
          ...(generationMs != null ? { generationMs } : {}),
          ...(generationOutputTokens != null ? { generationOutputTokens } : {}),
          cacheReadReported,
          ...(effort ? { effort } : {}),
          ...(model ? { model } : {}),
          ...(settledCheck ? { responseCheck: settledCheck } : {}),
        },
        ...messages.slice(assistantIndex + 1),
      ];
    }
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          messages,
          error: cur.deliveryUncertain ? cur.error : null,
          resumedRunId: undefined,
          streaming: liveContinuation,
          turnStartedAt: liveContinuation ? cur.turnStartedAt : null,
          usage: settledUsage,
          turnUsage: liveContinuation && cur.turnUsage !== published?.snapshot ? cur.turnUsage : null,
          interrupted: false,
          settledRunIds: rememberSettledRun(cur, event.runId),
        },
      },
      streamingByKey: setSessionFlag(s.streamingByKey, key, liveContinuation),
      retryingByKey: setSessionFlag(s.retryingByKey, key, false),
    };
  });
  return settledUsage;
}

export function onDone(
  notices: EventNotifications,
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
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
  const anotherRunIsActive = [...runRouting.entries()].some(
    ([runId, routedKey]) => runId !== event.runId && routedKey === key,
  );
  const settledUsage = settleReply(event, key, deps, prev, anotherRunIsActive || continuing);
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
  if (!prev.interrupted && !anotherRunIsActive) {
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
      const settledIds = deps.get().bySession[key]?.settledRunIds;
      setTimeout(() => {
        const current = deps.get().bySession[key];
        if (!current || current.streaming || current.usage !== settledUsage ||
            current.settledRunIds !== settledIds) return;
        deps.refreshSessionUsage?.(key)?.catch(() => {});
      }, 400);
    }
  }
  deps.refreshSubagentStatus?.(key);
}
