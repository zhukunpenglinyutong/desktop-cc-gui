import { sessionKey } from "./persistence";
import type { Message } from "@/lib/ipc";
import {
  EMPTY_SESSION,
  applyPendingStream,
  bufferStreamPart,
  drainPending,
  patchSession,
  retryingKeys,
  resolveSessionEffort,
  resolveSessionModel,
  routedRunsFor,
  scheduleDeltaFlush,
  setSessionFlag,
  settleLiveRowsForRun,
  updatePendingStreamDisplay,
} from "./stream";
import type { ChatEngineEvent, EngineEventDeps } from "./engine-events";
import { filterInternalFrameDelta, flushInternalFrameDelta } from "./engine-lifecycle";

export type RunDisplay = {
  phase: number;
  startedAt: number;
  model: string | null;
  effort: string | null;
  responseCheck: Message["responseCheck"];
};

const streamDisplayContexts = new Map<string, { key: string; display: RunDisplay; started?: boolean }>();
// A fresh local phase id distinguishes even repeated reopens after the prior
// display has been released, without retaining a map of completed runs.
let nextResumePhase = 0;

export function beginRunPhase(runId: string, key: string, resumed: boolean): number {
  const current = streamDisplayContexts.get(runId);
  if (current) {
    current.key = key;
    return current.display.phase;
  }
  const phase = resumed ? ++nextResumePhase : 0;
  streamDisplayContexts.set(runId, {
    key, display: { phase, startedAt: Date.now(), model: null, effort: null, responseCheck: null },
  });
  return phase;
}

export function readRunDisplay(runId: string): Readonly<RunDisplay> | undefined {
  return streamDisplayContexts.get(runId)?.display;
}

function streamDisplayContext(runId: string, key: string) {
  let context = streamDisplayContexts.get(runId);
  if (context?.key !== key) {
    beginRunPhase(runId, key, false);
    context = streamDisplayContexts.get(runId)!;
  }
  return context;
}

/** An observed run can start with content alone. Don't keep showing a
 * sibling's badge on its tail. Check once per phase, never per token. */
function contentDisplay(
  runId: string,
  key: string,
  engine: string,
  deps: EngineEventDeps,
): RunDisplay {
  const context = streamDisplayContext(runId, key);
  if (!context.started) {
    context.started = true;
    // Observed legacy events may have no launch/served metadata. Resolve the
    // session selection once for a sole owner, while leaving concurrent runs
    // without borrowed sibling evidence.
    // A resumed phase can outlive every sibling, including the one that
    // last set the session selection. Only its own events can identify it.
    if (context.display.phase === 0) {
      context.display.model ??= stampedModel(deps, engine, key);
      context.display.effort ??= stampedEffort(deps, engine, key);
    }
    if (!context.display.responseCheck && deps.get().bySession[key]?.responseCheck &&
        routedRunsFor(key).at(-1) === runId) {
      patchSession(deps.set, key, { responseCheck: null });
    }
  }
  return context.display;
}

export function migrateStreamDisplayContext(from: string, to: string): void {
  const display = streamDisplayContexts.get(from);
  if (display) {
    streamDisplayContexts.delete(from);
    streamDisplayContexts.set(to, display);
  }
}

export function dropStreamDisplayContext(runId: string): void {
  streamDisplayContexts.delete(runId);
}

/** A session selection can resolve a legacy single-run stamp. Under
 * concurrency only the individual run's display can identify its model. */
export function stampedModel(
  deps: EngineEventDeps,
  engine: string,
  key: string,
): string | null {
  if (routedRunsFor(key).length > 1) return null;
  const s = deps.get();
  const session = s.bySession[key];
  if (session?.activeModel) return session.activeModel;
  const tab = s.openTabs.find(
    (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
  );
  return resolveSessionModel(tab, session, s.models[engine]) || null;
}

/** Effective reasoning effort for event-stamped rows. Native-session state
 * wins; a tab override is only valid before that session receives its id. */
export function stampedEffort(
  deps: EngineEventDeps,
  engine: string,
  key: string,
): string | null {
  if (routedRunsFor(key).length > 1) return null;
  const s = deps.get();
  const tab = s.openTabs.find(
    (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
  );
  return resolveSessionEffort(tab, s.bySession[key], s.efforts[engine]) || null;
}

/** Keep the session controls up to date, but stamp only rows belonging to
 * the reporting phase. A sibling may still have text queued in this frame. */
function applyDisplay(
  key: string,
  deps: EngineEventDeps,
  runId: string,
  change: Partial<Omit<RunDisplay, "phase" | "startedAt">>,
) {
  const { display } = streamDisplayContext(runId, key);
  const { model, effort, responseCheck } = change;
  Object.assign(display, change);
  if (model || effort) updatePendingStreamDisplay(key, runId, display.phase, model, effort);
  // The newest routed launch owns the session controls. A late report for
  // an older run still belongs on its own rows and in its own check.
  const current = routedRunsFor(key).at(-1);
  const controls = !current || current === runId;
  deps.set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    let messages = cur.messages;
    if (model || effort) {
      for (let i = 0; i < messages.length; i++) {
        const row = messages[i];
        if (!row.live || row.role !== "assistant" || row.runId !== runId ||
            (row.runPhase ?? 0) !== display.phase) continue;
        if ((!model || row.model === model) && (!effort || row.effort === effort)) continue;
        if (messages === cur.messages) messages = messages.slice();
        messages[i] = { ...row, ...(model && { model }), ...(effort && { effort }) };
      }
    }
    // Keep a provider-qualified selection on the session control if the
    // engine echoed its bare id. It isn't evidence for a sibling's rows.
    const sessionModel = model && cur.activeModel?.endsWith(`/${model}`) ? cur.activeModel : model;
    if (messages === cur.messages && (!controls || (
      !responseCheck && (!effort || effort === cur.activeEffort) &&
      (!sessionModel || (sessionModel === cur.activeModel && sessionModel === cur.reportedModel))
    ))) return s;
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          // Response-side evidence must never seed a later launch (#1554).
          ...(controls && sessionModel && { activeModel: sessionModel, reportedModel: sessionModel }),
          ...(controls && effort && { activeEffort: effort }),
          ...(controls && responseCheck && { responseCheck }),
          messages,
        },
      },
    };
  });
}

/** Keep a qualified launch model when this same run echoes the bare id. */
export function applyModelDisplay(
  reported: string,
  key: string,
  deps: EngineEventDeps,
  runId: string,
) {
  const current = readRunDisplay(runId)?.model;
  const model = current?.endsWith(`/${reported}`) ? current : reported;
  applyDisplay(key, deps, runId, { model });
}

/** Apply an engine-reported effort to the display. */
export function applyEffortDisplay(
  reported: string,
  key: string,
  deps: EngineEventDeps,
  runId: string,
) {
  applyDisplay(key, deps, runId, { effort: reported });
}

/** `{model?, effort?}` payload of a launch/served selection event. */
function selectionFields(event: ChatEngineEvent): {
  model: string | null;
  effort: string | null;
} {
  const data = (event.data ?? {}) as { model?: unknown; effort?: unknown };
  const model =
    typeof data.model === "string" && data.model.trim() ? data.model.trim() : null;
  const effort =
    typeof data.effort === "string" && data.effort.trim()
      ? data.effort.trim()
      : null;
  return { model, effort };
}

/** The run's launch selection: seed the display exactly as the old
 *  model/effort echo did, and open a fresh request side for the check. */
export function onLaunch(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const { model, effort } = selectionFields(event);
  if (!model && !effort) return;
  const data = event.data as {
    comparisonModel?: string | null;
    reportsServed?: unknown;
  };
  const comparison =
    data.comparisonModel === undefined
      ? {}
      : { comparisonModel: data.comparisonModel };
  // Only an explicit true: older hosts never send the flag, and their
  // request-only check stays hidden as it always was.
  const reportsServed = data.reportsServed === true ? { reportsServed: true } : {};
  applyDisplay(key, deps, event.runId, {
    ...(model && { model }),
    ...(effort && { effort }),
    responseCheck: {
      requested: { model, effort, ...comparison },
      served: { model: null, effort: null },
      ...reportsServed,
    },
  });
}

/** What the response reported as served: evidence for the check only — the
 *  tail's model/effort display keeps coming from the model/effort reports. */
export function onServed(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const { model, effort } = selectionFields(event);
  if (!model && !effort) return;
  const prev = readRunDisplay(event.runId)?.responseCheck;
  applyDisplay(key, deps, event.runId, {
    responseCheck: {
      requested: prev?.requested ?? { model: null, effort: null },
      ...(prev?.reportsServed && { reportsServed: true }),
      served: {
        model: model ?? prev?.served.model ?? null,
        effort: effort ?? prev?.served.effort ?? null,
      },
    },
  });
}

export function onDelta(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  // Content resumed: a re-issued request succeeded, so the retry chip goes.
  // Before the frame filter: a delta that is nothing but an internal frame
  // still proves the retried request is streaming again.
  if (retryingKeys.has(key)) clearRetry(key, deps);
  const text = filterInternalFrameDelta(event.runId, event.data as string);
  if (!text) return;
  const display = contentDisplay(event.runId, key, event.engine, deps);
  bufferStreamPart(
    key,
    "delta",
    text,
    display.model,
    display.effort,
    event.runId,
    display.phase,
  );
  scheduleDeltaFlush(deps.set);
}

export function onThinking(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  // Content resumed: a re-issued request succeeded, so the retry chip goes.
  if (retryingKeys.has(key)) clearRetry(key, deps);
  const display = contentDisplay(event.runId, key, event.engine, deps);
  bufferStreamPart(
    key,
    "thinking",
    event.data as string,
    display.model,
    display.effort,
    event.runId,
    display.phase,
  );
  scheduleDeltaFlush(deps.set);
}

export function onMessage(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  // Content resumed: a re-issued request succeeded, so the retry chip goes.
  if (retryingKeys.has(key)) clearRetry(key, deps);
  const data = event.data as {
    role: string;
    text: string;
  };
  if (data.role !== "assistant") return;
  // Snapshots are a stream boundary: feed them through the same run-scoped
  // capture parser as deltas, then flush any unmatched/incomplete text so it
  // remains visible instead of leaking into a later event.
  const text =
    filterInternalFrameDelta(event.runId, data.text) +
    flushInternalFrameDelta(event.runId);
  // Full-snapshot assistant lines (kimi/codex non-delta) append as settled
  // messages; any live row above is finished growing even when the snapshot
  // contained only an accepted internal frame.
  const pending = drainPending(key);
  const display = contentDisplay(event.runId, key, event.engine, deps);
  deps.set((s) => {
    const prev = s.bySession[key] ?? EMPTY_SESSION;
    const settled = settleLiveRowsForRun(applyPendingStream(prev, pending), event.runId, display.phase);
    if (!text) {
      return {
        bySession: {
          ...s.bySession,
          [key]: { ...prev, messages: settled },
        },
      };
    }
    const seq = settled.length ? settled[settled.length - 1].seq + 1 : 1;
    const durationMs = Math.max(0, Date.now() - display.startedAt);
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...prev,
          messages: [
            ...settled,
            {
              role: "assistant",
              runId: event.runId,
              runPhase: display.phase,
              ...(prev.observedTurn != null && { observedTurn: prev.observedTurn }),
              text,
              ts: new Date().toISOString(),
              ...(display.model && { model: display.model }),
              ...(display.effort && { effort: display.effort }),
              durationMs,
              seq,
            },
          ],
        },
      },
    };
  });
}

/**
 * Live provider-retry progress (claude `system/api_retry`, codex
 * `Reconnecting... n/m`, omp `auto_retry_start`). Shown in the run status
 * line as "重试中 x/y" — deliberately NOT the error banner: the CLI is
 * backing off and will re-issue the request, so this is progress. An attempt
 * of 0 (or a retry-end event) clears it; so does the next content event.
 */
export function onRetry(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const data = (event.data ?? {}) as {
    attempt?: unknown;
    max?: unknown;
    message?: unknown;
  };
  const attempt = typeof data.attempt === "number" ? data.attempt : 0;
  if (attempt <= 0) {
    clearRetry(key, deps);
    return;
  }
  retryingKeys.add(key);
  if (!deps.get().retryingByKey[key]) {
    deps.set((s) => ({ retryingByKey: setSessionFlag(s.retryingByKey, key, true) }));
  }
  patchSession(deps.set, key, {
    retry: {
      attempt,
      max: typeof data.max === "number" ? data.max : 0,
      message: typeof data.message === "string" ? data.message : "",
    },
  });
}

/** Drop the indicator once the re-issued request produces content. A
 *  recovered retry ends with output, so this lands before any explicit end
 *  event and the chip never lingers over a healthy stream. */
export function clearRetry(key: string, deps: EngineEventDeps) {
  retryingKeys.delete(key);
  const state = deps.get();
  if (state.bySession[key]?.retry) patchSession(deps.set, key, { retry: null });
  if (state.retryingByKey[key]) {
    deps.set((s) => ({ retryingByKey: setSessionFlag(s.retryingByKey, key, false) }));
  }
}

/** Engine-reported compaction progress (omp rpc-ui `auto_compaction_*`):
 *  automatic mid-turn summarization, surfaced as the tail indicator's label
 *  swap. `active: false` clears only an automatic flag — a manual compact
 *  turn owns its flag until the turn settles. */
export function onCompaction(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const data = (event.data ?? {}) as { active?: unknown };
  if (data.active === true) {
    if (deps.get().bySession[key]?.compaction) return;
    patchSession(deps.set, key, {
      compaction: { automatic: true, startedAt: Date.now() },
    });
  } else if (deps.get().bySession[key]?.compaction?.automatic) {
    patchSession(deps.set, key, { compaction: null });
  }
}
