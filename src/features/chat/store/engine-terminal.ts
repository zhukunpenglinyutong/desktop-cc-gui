import { ipc, type Message } from "@/lib/ipc";
import { invalidateSlashCommandCatalog } from "@/components/application/ai-chat/slash-commands";
import { computerUseRuns, ownsComputerUse, setComputerUseShortcut } from "./computer-use";
import { codexProviderError, errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { turnAwaitsUser, turnReplyText } from "./turn-notice";
import { turnStartIndex } from "../internal-rows";
import { isVisibleAssistantReply } from "../visible-reply";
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
import {
  hasCacheReadField, hasConsistentCacheRead, mergeUsage,
  occupancyUsageOf, parseUsage, reportedContextWindow, usageReport, type UsageReport,
} from "../usage";
import type { ChatEngineEvent, EngineEventDeps, EventNotifications } from "./engine-events";
import {
  runLifecycles,
  scheduleIncompleteHistoryReload,
  dispatchNormalized,
  flushInternalFrameDelta,
  finishRunLifecycle,
} from "./engine-lifecycle";
import {
  beginRunPhase,
  clearRetry,
  dropStreamDisplayContext,
  migrateStreamDisplayContext,
  readRunDisplay,
} from "./engine-display";

// 精确停止等待 IPC 回执时暂存终态，避免终态提前清理共享会话键。
export const interruptingRunTerminals = new Map<string, ChatEngineEvent[]>();

/** A revision replaces its step's counters and evidence. The reader consumes
 * disjoint generation windows, so their durations belong to the whole run. */
interface UsageStep {
  billing: UsageReport | null;
  timed: boolean;
  untimedOutput: boolean;
  outputReported: boolean;
  cacheComplete: boolean;
}

interface TurnMetrics {
  steps: Map<string, UsageStep>;
  latestStepId?: string;
  pendingMs: number;
  totals: UsageReport;
  reportedSteps: number;
  generationMs: number;
  untimedSteps: number;
  missingOutputs: number;
  incompleteCaches: number;
  published?: { snapshot: Record<string, number>; get: EngineEventDeps["get"]; set: EngineEventDeps["set"] };
}

const turnMetrics = new Map<string, TurnMetrics>();

// Orders compare only within a routed session. Keep one high-water mark
// while an earlier writer remains, never a record per completed turn.
interface PublicationRun {
  key: string;
  order: number;
}
const publicationRuns = new Map<string, PublicationRun>();
const publicationWinners = new Map<string, number>();
let nextPublicationOrder = 0;

function pruneWinner(key: string) {
  const winner = publicationWinners.get(key);
  if (winner === undefined) return;
  for (const run of publicationRuns.values()) {
    if (run.key === key && run.order <= winner) return;
  }
  publicationWinners.delete(key);
}

export function beginRunIdentity(runId: string, key: string, resumed = false): number {
  const current = publicationRuns.get(runId);
  if (!current) {
    publicationRuns.set(runId, { key, order: ++nextPublicationOrder });
  } else if (current.key !== key) {
    const oldKey = current.key;
    current.key = key;
    if (publicationWinners.get(oldKey) === current.order) {
      publicationWinners.set(key, Math.max(current.order, publicationWinners.get(key) ?? 0));
    }
    pruneWinner(oldKey);
  }
  return beginRunPhase(runId, key, resumed);
}

export function runDisplayPhase(runId: string): number {
  return readRunDisplay(runId)?.phase ?? 0;
}

function canPublish(key: string, runId: string, publish: boolean): boolean {
  if (!publicationRuns.has(runId)) beginRunIdentity(runId, key);
  const { order } = publicationRuns.get(runId)!;
  if (order < (publicationWinners.get(key) ?? 0)) return false;
  if (publish) publicationWinners.set(key, order);
  return true;
}

function finishPublication(runId: string): void {
  const current = publicationRuns.get(runId);
  if (!current) return;
  publicationRuns.delete(runId);
  pruneWinner(current.key);
}

export function hasOtherActiveRun(key: string, exceptRunId: string): boolean {
  for (const [runId, routedKey] of runRouting) {
    if (runId !== exceptRunId && routedKey === key && !stoppingRuns.has(runId)) return true;
  }
  return false;
}

function migratePublication(from: string, to: string): void {
  const current = publicationRuns.get(from);
  if (!current) return;
  publicationRuns.delete(from);
  publicationRuns.set(to, current);
}

export function hasRunGenerationMetrics(runId: string): boolean {
  return turnMetrics.has(runId);
}

function assistantRowIndexForRun(
  messages: Message[],
  runId: string,
  runPhase = 0,
): number {
  return messages.findLastIndex(row =>
    row.runId === runId && (row.runPhase ?? 0) === runPhase && isVisibleAssistantReply(row),
  );
}

function releaseRunMetrics(runId: string) {
  const published = turnMetrics.get(runId)?.published;
  turnMetrics.delete(runId);
  finishPublication(runId);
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
  migratePublication(from, to);
  migrateStreamDisplayContext(from, to);
  const session = deps.get().bySession[key];
  if (!session) return;
  const phase = runDisplayPhase(to);
  const owned = (row: Message) => row.runId === from && (row.runPhase ?? 0) === phase;
  const rows = applyPendingStream(session, drainPending(key));
  if (rows.some(owned)) {
    patchSession(deps.set, key, {
      messages: rows.map(row => owned(row) ? { ...row, runId: to } : row),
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
  const phases = new Map<string, number>();
  for (const [runId, key] of orphaned) {
    phases.set(runId, runDisplayPhase(runId));
    flushLastFrame(runId, key);
    dropRunUsage(runId);
    finishRunLifecycle(runId, "failed");
  }
  set((s) => {
    let streamingByKey = s.streamingByKey;
    let retryingByKey = s.retryingByKey;
    let bySession = s.bySession;
    for (const [key, ids] of byKey) {
      if (hasOtherActiveRun(key, "")) {
        const cur = bySession[key];
        if (!cur) {
          for (const runId of ids) drainPendingRun(EMPTY_SESSION, key, runId, phases.get(runId));
          continue;
        }
        let messages = cur.messages;
        for (const runId of ids) {
          messages = settleLiveRowsForRun(
            drainPendingRun({ ...cur, messages }, key, runId, phases.get(runId)),
            runId,
            phases.get(runId),
          );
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
  const billing = usageReport(event.data);
  const previous = deps.get().bySession[key]?.usage;
  const occupancy = occupancyUsageOf(event.data);
  const stepId = usageStepIdOf(event);
  const newBoundary = stepId && !turnMetrics.get(event.runId)?.steps.has(stepId);
  if (!billing && (occupancy !== event.data || (!newBoundary && reportedContextWindow(occupancy)))) {
    // A context update can close a generation interval before the bill.
    // Only the next output reading can consume that interval.
    const turn = metricsForRun(event.runId);
    turn.pendingMs += generationSpan(event);
    turn.totals.counts.contextWindow = reportedContextWindow(occupancy) ?? turn.totals.counts.contextWindow;
    if (!canPublish(key, event.runId, true)) return;
    patchSession(deps.set, key, { usage: mergeUsage(occupancy, previous) });
    return;
  }
  const turn = recordUsageStep(event, event.data, billing, generationSpan(event));
  const usage = stepOccupancy(turn, event, event.data, previous);
  if (!canPublish(key, event.runId, billing !== null)) return;
  // Keep the latest occupancy for the meter and whole-turn billing for the strip.
  const turnUsage = turn.reportedSteps ? usageSnapshot(turn.totals) : null;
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
  return typeof ms === "number" && Number.isSafeInteger(ms) && ms > 0 ? ms : 0;
}

/** Keep the running sum and completeness counts in sync without rescanning
 * all earlier steps. Unkeyed reports contribute once and need no retention. */
function applyUsageStep(turn: TurnMetrics, step: UsageStep, sign: 1 | -1) {
  const { billing } = step;
  if (billing) {
    turn.reportedSteps += sign;
    const { counts, reported } = turn.totals;
    for (const key of ["input", "output", "cacheRead", "cacheWrite", "reasoning", "total"] as const) {
      counts[key] = (counts[key] ?? 0) + sign * (billing.counts[key] ?? 0);
      reported[key] += sign * billing.reported[key];
    }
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
      totals: {
        counts: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0, contextWindow: undefined },
        reported: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, reasoning: 0, total: 0 },
      },
      reportedSteps: 0,
      generationMs: 0,
      pendingMs: 0,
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
  billing: UsageReport | null,
  span: number,
): TurnMetrics {
  const turn = metricsForRun(event.runId);
  const id = usageStepIdOf(event);
  const previous = id ? turn.steps.get(id) : undefined;
  const outputReported = !!billing?.reported.output;
  // A keyed echo confirms an already measured step. A context span
  // arriving after that step still needs a new bill of its own.
  const sameOutput = previous?.outputReported && previous.billing?.counts.output === billing?.counts.output;
  if (outputReported && !sameOutput) {
    span += turn.pendingMs;
    turn.pendingMs = 0;
  }
  // A cache-only correction can retain the same output's timing. A later
  // disjoint span cannot account for output already produced without timing.
  // A keyed boundary can precede its counters (Codex rollout tail across
  // polls). Its existing span belongs to this response alone.
  const measuredBefore = previous?.timed && (sameOutput || !previous.outputReported);
  const untimedOutput = !!previous?.untimedOutput || (!span && !measuredBefore && !!billing?.counts.output);
  const step: UsageStep = {
    billing,
    timed: !untimedOutput && (span > 0 || !!measuredBefore),
    untimedOutput,
    outputReported,
    cacheComplete: hasConsistentCacheRead(data),
  };
  if (previous) applyUsageStep(turn, previous, -1);
  else turn.latestStepId = id;
  if (id) turn.steps.set(id, step);
  applyUsageStep(turn, step, 1);
  turn.generationMs += span;
  if (turn.latestStepId === id) {
    turn.totals.counts.contextWindow = reportedContextWindow(data) ?? turn.totals.counts.contextWindow;
  }
  return turn;
}

/** Settle billing independently of session occupancy. Only the window size
 * may carry over from a previous turn to the reply. */
function settleTurnMetrics(event: ChatEngineEvent, previousUsage: unknown) {
  const usage = (event.data as { usage?: unknown } | null)?.usage;
  const doneBilling = usageReport(usage);
  const turn = turnMetrics.get(event.runId);
  let doneMs = generationSpan(event);
  // These adapters can supply an authoritative whole-turn output count.
  // Codex app-server and OpenCode instead repeat the last response at done.
  const hasTurnTotal = ["claude", "codebuddy", "omp", "qoder", "qoder-cn", "minimax", "grok", "agy", "kimi"]
    .includes(event.engine) && doneBilling != null && doneBilling.reported.output > 0;
  const stepId = usageStepIdOf(event);
  if (turn && !hasTurnTotal && doneBilling && stepId) {
    // A keyed terminal can finish a step. An untimed echo of an existing
    // snapshot contributes neither new counters nor a missing timing window.
    const prior = turn.steps.get(stepId);
    const echo = prior?.timed && prior.outputReported && doneBilling.reported.output &&
      prior.billing?.counts.output === doneBilling.counts.output;
    recordUsageStep(event, usage, doneBilling, echo ? 0 : doneMs);
    if (!echo) doneMs = 0;
  }
  const totals = turn?.reportedSteps ? turn.totals : null;
  const billing = hasTurnTotal ? doneBilling : totals ?? doneBilling;
  // An unkeyed done after step reports only confirms those readings. A
  // terminal-only bill can itself be the first eligible output reading.
  const terminalBill = hasTurnTotal || (!totals && !!doneBilling?.reported.output);
  const pendingMs = turn?.pendingMs ?? 0;
  const elapsed = (turn?.generationMs ?? 0) + doneMs + (terminalBill ? pendingMs : 0);
  // Without an authoritative total, every timed span needs its own output
  // counter. A trailing unassigned span makes the response sum incomplete.
  const timingComplete = !turn || (turn.untimedSteps === 0 &&
    (terminalBill || (turn.missingOutputs === 0 && doneMs === 0 && pendingMs === 0)));
  const measured = billing && billing.counts.output > 0 && Number.isSafeInteger(billing.counts.output)
    && elapsed > 0 && Number.isSafeInteger(elapsed) && timingComplete;

  // Only reuse a missing terminal cache read if it covers exactly the same
  // billing scope. An explicit zero always wins over an earlier cache hit.
  const reuseCache = hasTurnTotal && doneBilling.reported.input && !hasCacheReadField(usage)
    && turn?.incompleteCaches === 0 && totals && doneMs === 0 && pendingMs === 0
    && totals.counts.input === doneBilling.counts.input && totals.counts.output === doneBilling.counts.output
    && totals.counts.cacheWrite === doneBilling.counts.cacheWrite;
  const cacheReadReported = !!billing && (hasTurnTotal || !totals
    ? !!reuseCache || hasConsistentCacheRead(usage)
    : turn?.incompleteCaches === 0);

  // A dedicated context_usage can update the meter even after step reports.
  // Otherwise keep the latest step's occupancy, never the multi-step sum.
  const occupancy = occupancyUsageOf(usage);
  const localWindow = turn?.totals.counts.contextWindow;
  let settledUsage = turn && stepId && !hasTurnTotal && doneBilling
    ? stepOccupancy(turn, event, usage, previousUsage)
    : mergeUsage(totals && occupancy === usage ? null : occupancy, previousUsage);
  const window = turn && stepId && stepId !== turn.latestStepId && !hasTurnTotal
    ? localWindow ?? reportedContextWindow(settledUsage)
    : reportedContextWindow(usage) ?? localWindow ?? reportedContextWindow(settledUsage);
  if (window && settledUsage && typeof settledUsage === "object" &&
      reportedContextWindow(settledUsage) !== window) {
    settledUsage = { ...settledUsage, model_context_window: window };
  }
  const finalUsage = billing ? usageSnapshot(billing) : null;
  if (finalUsage && reuseCache) finalUsage.cache_read_input_tokens = totals.counts.cacheRead;
  if (finalUsage && window) finalUsage.model_context_window = window;

  return {
    settledUsage,
    finalUsage,
    cacheReadReported,
    generationMs: measured ? elapsed : undefined,
    generationOutputTokens: measured ? billing.counts.output : undefined,
  };
}

/** Engine-shaped snapshot of a running total: parseUsage reads it back, and
 *  every consumer downstream (strip, row, breakdown) stays engine-agnostic. */
function usageSnapshot({ counts, reported }: UsageReport): Record<string, number> {
  return {
    ...(reported.input && { input_tokens: counts.input }),
    ...(reported.output && { output_tokens: counts.output }),
    ...(reported.total && { total_tokens: counts.total }),
    ...(reported.cacheRead && { cache_read_input_tokens: counts.cacheRead }),
    ...(reported.cacheWrite && { cache_creation_input_tokens: counts.cacheWrite }),
    ...(reported.reasoning && { reasoning_tokens: counts.reasoning! }),
    ...(counts.contextWindow && { model_context_window: counts.contextWindow }),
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

function flushLastFrame(runId: string, key: string) {
  const buffered = flushInternalFrameDelta(runId);
  if (!buffered) return;
  const display = readRunDisplay(runId);
  bufferStreamPart(key, "delta", buffered, display?.model ?? null, display?.effort ?? null,
    runId, display?.phase ?? 0);
}

/** Take a single snapshot before releasing the phase. Errors may also have
 * a partial reply with measured usage. A stopped turn forfeits its timing. */
function terminalReply(event: ChatEngineEvent, key: string, prev: Session) {
  const { runId } = event;
  flushLastFrame(runId, key);
  const display = readRunDisplay(runId);
  const phase = display?.phase ?? 0;
  const { settledUsage, finalUsage, cacheReadReported, generationMs, generationOutputTokens } =
    settleTurnMetrics(event, prev.usage);
  const current = canPublish(key, runId, !!finalUsage || settledUsage !== prev.usage);
  const startedAt = display?.startedAt ?? prev.turnStartedAt;
  const published = releaseRunMetrics(runId);
  const pending = drainPending(key);
  return {
    current,
    usage: current ? settledUsage : prev.usage,
    published,
    messages(cur: Session) {
      const rows = settleLiveRowsForRun(applyPendingStream(cur, pending), runId, phase);
      const index = assistantRowIndexForRun(rows, runId, phase);
      if (index < 0) return rows;
      const reply = {
        ...rows[index],
        ...(finalUsage && { usage: finalUsage, cacheReadReported }),
        ...(startedAt != null && { durationMs: Math.max(0, Date.now() - startedAt) }),
        ...(!cur.interrupted && generationMs != null && { generationMs, generationOutputTokens }),
        ...(display?.model && { model: display.model }),
        ...(display?.effort && { effort: display.effort }),
        ...(display?.responseCheck && { responseCheck: display.responseCheck }),
      };
      return [...rows.slice(0, index), reply, ...rows.slice(index + 1)];
    },
  };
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
  clearRetry(key, deps);
  // A round cannot outlive its turn: the CLI's question died with it.
  if (askLoops.get(key)?.runId === event.runId) askLoops.delete(key);
  if (deps.get().bySession[key]?.compaction) patchSession(deps.set, key, { compaction: null });
  // Fold unflushed chunks into rows and settle them: the turn stops here,
  // and the scheduled flush must not write them in after the fact.
  const prev = deps.get().bySession[key] ?? EMPTY_SESSION;
  const anotherRunIsActive = hasOtherActiveRun(key, event.runId);
  const continuing = prev.resumedRunId === event.runId && hasLocalSuccessor(event, key);
  const liveContinuation = anotherRunIsActive || continuing;
  const reply = terminalReply(event, key, prev);
  const owner = providerError && !liveContinuation && !prev.interrupted
    ? runLifecycles.get(event.runId) : undefined;
  const input = owner?.sessionId && sessionKey(owner.engine, owner.sessionId, owner.workspace.path) === key
    ? owner.codexInput : undefined;
  deps.set((s) => {
    const cur = s.bySession[key] ?? EMPTY_SESSION;
    let messages = reply.messages(cur);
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
          usage: reply.usage,
          error: cur.deliveryUncertain ? cur.error : errorMessage,
          codexProviderConflict: providerError?.channel && !liveContinuation && !cur.interrupted
            ? { message: errorMessage, channel: providerError.channel, restored } : undefined,
          deliveryUncertain: cur.deliveryUncertain || uncertain,
          resumedRunId: cur.resumedRunId === event.runId ? undefined : cur.resumedRunId,
          streaming: liveContinuation,
          turnStartedAt: liveContinuation ? cur.turnStartedAt : null,
          turnUsage: liveContinuation && cur.turnUsage !== reply.published?.snapshot ? cur.turnUsage : null,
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
  if (reply.current && !liveContinuation) void deps.refreshSessionUsage?.(key).catch(() => {});
  // An error settles the turn exactly like done does — the messages typed
  // behind it are the user's next step, and parking them here left the queue
  // stuck until it was sent or cleared by hand. A stop is still the user's
  // own call: that queue stays parked.
  // A provider mismatch blocks the entire thread. Keep queued input here
  // until the user restores the old channel or chooses what to send next.
  if (!providerError && !prev.codexProviderConflict && !prev.interrupted && !liveContinuation && !prev.deliveryUncertain && !uncertain &&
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
  const reply = terminalReply(event, key, prev);
  deps.set((s) => {
    const cur = s.bySession[key] ?? EMPTY_SESSION;
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          messages: reply.messages(cur),
          error: cur.deliveryUncertain ? cur.error : null,
          resumedRunId: cur.resumedRunId === event.runId ? undefined : cur.resumedRunId,
          streaming: liveContinuation,
          turnStartedAt: liveContinuation ? cur.turnStartedAt : null,
          usage: reply.usage,
          turnUsage: liveContinuation && cur.turnUsage !== reply.published?.snapshot ? cur.turnUsage : null,
          interrupted: false,
          settledRunIds: rememberSettledRun(cur, event.runId),
        },
      },
      streamingByKey: setSessionFlag(s.streamingByKey, key, liveContinuation),
      retryingByKey: setSessionFlag(s.retryingByKey, key, false),
    };
  });
  return reply;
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
  const anotherRunIsActive = hasOtherActiveRun(key, event.runId);
  const reply = settleReply(event, key, deps, prev, anotherRunIsActive || continuing);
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
    if (!continuing && !prev.deliveryUncertain && !prev.codexProviderConflict) deps.drainQueue(key);
    // Claude's result line and OMP ACP's prompt result report the turn's
    // summed usage (every request of the turn added up), and OMP's ACP
    // `usage_update` only carries total `used`/`size` without the per-bucket
    // breakdown — so re-read the latest per-message snapshot from the session
    // file once the engine has settled it (preserving `model_context_window`
    // via `mergeUsage`). /compact turns need the same re-read on every engine.
    const lastUser = prev.messages.findLast((m) => m.role === "user");
    const compactTurn = Boolean(lastUser?.text.trim().startsWith("/compact"));
    if (reply.current && (event.engine === "claude" || event.engine === "omp" || compactTurn)) {
      const settled = deps.get().bySession[key];
      const reading = reply.usage;
      setTimeout(() => {
        const current = deps.get().bySession[key];
        if (!current || current.streaming || current !== settled || current.usage !== reading) return;
        deps.refreshSessionUsage?.(key)?.catch(() => {});
      }, 400);
    }
  }
  deps.refreshSubagentStatus?.(key);
}
