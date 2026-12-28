import type { CodexMemoryCitation } from "@/lib/ipc";
import { consumeNativeContent, insertReplayRow } from "./remote-history";
import { runLifecycles } from "./engine-lifecycle";
import type { ToolMessageInput } from "./stream";
import { sessionKey } from "./persistence";
import {
  EMPTY_SESSION,
  applyPendingStream,
  bufferStreamPart,
  drainPending,
  patchSession,
  retryingKeys,
  resolveSessionEffort,
  resolveSessionModel,
  scheduleDeltaFlush,
  setSessionFlag,
  settleLiveRows,
  updatePendingStreamModel,
} from "./stream";
import type { ChatEngineEvent, EngineEventDeps } from "./engine-events";
import { filterInternalFrameDelta, flushInternalFrameDelta } from "./engine-lifecycle";

/** Rows and the ledger describe this turn, not the next picker selection.
 * activeModel is seeded on send and updated by engine reports; it may be a
 * concrete custom model while the tab deliberately keeps a family alias. */
export function stampedModel(
  deps: EngineEventDeps,
  engine: string,
  key: string,
): string | null {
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
  const s = deps.get();
  const tab = s.openTabs.find(
    (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
  );
  return resolveSessionEffort(tab, s.bySession[key], s.efforts[engine]) || null;
}

/** Apply an engine-reported model to the display (activeModel + live row). */
export function applyModelDisplay(
  reported: string,
  key: string,
  deps: EngineEventDeps,
) {
  // The engine reports the bare model name; our own record spells it
  // "provider/model" (see ipc.rememberSessionModel). Same model, more
  // context — keep the qualified one instead of dropping the provider.
  const current = deps.get().bySession[key]?.activeModel ?? "";
  const model =
    current === reported || current.endsWith(`/${reported}`) ? current : reported;
  updateStreamDisplayModel(key, model);
  updatePendingStreamModel(key, model);
  deps.set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    let messages = cur.messages;
    if (messages.some((m) => m.role === "assistant" && m.live)) {
      messages = messages.map((m) =>
        m.role === "assistant" && m.live ? { ...m, model } : m,
      );
    }
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          activeModel: model,
          // What the engine says it runs is response-side evidence; the launch
          // resolver must never start a turn with the name recorded here
          // (#1554). `model` is the value the rows were just stamped with.
          reportedModel: model,
          messages,
        },
      },
    };
  });
}

/** Apply an engine-reported effort to the display. */
export function applyEffortDisplay(
  reported: string,
  key: string,
  deps: EngineEventDeps,
) {
  updateStreamDisplayEffort(key, reported);
  deps.set((s) => {
    const cur = s.bySession[key];
    if (!cur || cur.activeEffort === reported) return {};
    return {
      bySession: {
        ...s.bySession,
        [key]: { ...cur, activeEffort: reported },
      },
    };
  });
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
  if (model) applyModelDisplay(model, key, deps);
  if (effort) applyEffortDisplay(effort, key, deps);
  deps.set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          responseCheck: {
            requested: { model, effort, ...comparison },
            served: { model: null, effort: null },
            ...reportsServed,
          },
        },
      },
    };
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
  deps.set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    const prev = cur.responseCheck ?? {
      requested: { model: null, effort: null },
      served: { model: null, effort: null },
    };
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          responseCheck: {
            ...prev,
            served: {
              model: model ?? prev.served.model,
              effort: effort ?? prev.served.effort,
            },
          },
        },
      },
    };
  });
}

/** Values needed by every streamed chunk. Resolve them once per run instead
 * of reading the store and scanning open tabs for every delta. The cache is
 * updated when display metadata changes and dropped when the run settles. */
interface StreamDisplayContext {
  key: string;
  model: string | null;
  effort: string | null;
}

const streamDisplayContexts = new Map<string, StreamDisplayContext>();

function streamDisplayContext(
  runId: string,
  key: string,
  engine: string,
  deps: EngineEventDeps,
): StreamDisplayContext {
  const cached = streamDisplayContexts.get(runId);
  if (cached?.key === key) return cached;
  const context = {
    key,
    model: stampedModel(deps, engine, key),
    effort: stampedEffort(deps, engine, key),
  };
  streamDisplayContexts.set(runId, context);
  return context;
}

function updateStreamDisplayModel(key: string, model: string) {
  for (const context of streamDisplayContexts.values()) {
    if (context.key === key) context.model = model;
  }
}

function updateStreamDisplayEffort(key: string, effort: string) {
  for (const context of streamDisplayContexts.values()) {
    if (context.key === key) context.effort = effort;
  }
}

export function dropStreamDisplayContext(runId: string) {
  streamDisplayContexts.delete(runId);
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
  if (!text || applyNativeReplay(event, key, deps, "assistant", text, true)) return;
  const display = streamDisplayContext(event.runId, key, event.engine, deps);
  bufferStreamPart(
    key,
    "delta",
    text,
    display.model,
    display.effort,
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
  if (applyNativeReplay(event, key, deps, "thinking", event.data as string, true)) return;
  const display = streamDisplayContext(event.runId, key, event.engine, deps);
  bufferStreamPart(
    key,
    "thinking",
    event.data as string,
    display.model,
    display.effort,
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
  if (text && applyNativeReplay(event, key, deps, "assistant", text, false)) return;
  // Full-snapshot assistant lines (kimi/codex non-delta) append as settled
  // messages; any live row above is finished growing even when the snapshot
  // contained only an accepted internal frame.
  const pending = drainPending(key);
  deps.set((s) => {
    const prev = s.bySession[key] ?? EMPTY_SESSION;
    const settled = settleLiveRows(applyPendingStream(prev, pending));
    if (!text) {
      return {
        bySession: {
          ...s.bySession,
          [key]: { ...prev, messages: settled },
        },
      };
    }
    const seq = settled.length ? settled[settled.length - 1].seq + 1 : 1;
    const durationMs = elapsedTurnMs(event, prev.turnStartedAt);
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...prev,
          messages: [
            ...settled,
            {
              role: "assistant",
              ...(prev.observedTurn != null && { observedTurn: prev.observedTurn }),
              text,
              ts: new Date().toISOString(),
              model: stampedModel(deps, event.engine, key),
              effort: stampedEffort(deps, event.engine, key),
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

// A remote Codex host may supply the item identity before the citation.
// Keep it on the historical row so later metadata can find that answer.
function replayAssistant(event: ChatEngineEvent) {
  const citation = event.kind === "message"
    ? (event.data as { memoryCitation?: CodexMemoryCitation }).memoryCitation : undefined;
  return {
    ...(event.assistantItemId && { assistantItemKey: JSON.stringify([event.runId, event.assistantItemId]) }),
    ...(event.assistantPhase && { assistantPhase: event.assistantPhase }),
    ...(citation && { memoryCitation: citation }),
  };
}

export function applyNativeReplay(
  event: ChatEngineEvent, key: string, deps: EngineEventDeps,
  role: string, text: string, delta: boolean, tool?: ToolMessageInput,
): boolean {
  const request = event.remoteRequestId ?? runLifecycles.get(event.runId)?.turnId;
  const match = consumeNativeContent(request, role, text, delta, event.ts, tool);
  if (!match) return false;
  const rows = deps.get().bySession[key]?.messages;
  const index = rows?.findIndex((row) => row.seq === match.seq) ?? -1;
  if (!rows || index < 0) return false;
  const native = rows[index];
  const observedTurn = deps.get().bySession[key]?.observedTurn;
  const fields = role === "assistant" && event.engine === "codex" ? replayAssistant(event) : undefined;
  if (match.insertBefore && request) {
    const updated = rows.slice();
    const previous = rows[index - 1];
    if (delta && previous?.role === role && previous.live && previous.observedTurn === observedTurn &&
        previous.assistantItemKey === fields?.assistantItemKey) {
      updated[index - 1] = { ...previous, ...fields, text: previous.text + text };
    } else {
      insertReplayRow(updated, index, {
        role, text, seq: native.seq, ts: new Date(event.ts ?? Date.now()).toISOString(), observedTurn,
        live: delta, ...fields,
        ...(tool && {
          path: tool.path, args: tool.args, result: tool.result,
          toolCallId: tool.toolCallId ?? undefined, todos: tool.todos ?? undefined,
        }),
      }, request);
    }
    patchSession(deps.set, key, { messages: updated });
    return true;
  }
  // A delta may end exactly at the last character present on disk. Mark
  // that row live so the next delta extends the same paragraph.
  const live = delta && index === rows.length - 1;
  // A reply already present in history still belongs to this observed turn:
  // adopting the turn number is what lets done stamp usage/duration on it.
  if (match.remainder || live !== Boolean(native.live) || tool || fields ||
      (observedTurn != null && native.observedTurn !== observedTurn)) {
    const updated = rows.slice();
    updated[index] = {
      ...native, ...fields, text: native.text + match.remainder, live,
      ...(observedTurn != null && { observedTurn }),
      ...(tool?.toolCallId ? { toolCallId: tool.toolCallId } : {}),
      ...(tool?.args != null && native.args == null ? { args: tool.args } : {}),
      ...(tool?.result != null && native.result == null ? { result: tool.result } : {}),
      ...(tool?.todos && !native.todos ? { todos: tool.todos } : {}),
      ...(tool?.path && !native.path ? { path: tool.path } : {}),
    };
    patchSession(deps.set, key, { messages: updated });
  }
  return true;
}

export function elapsedTurnMs(event: ChatEngineEvent, localStart: number | null): number | null {
  if (event.remoteTurnStartedAt != null && event.ts != null) {
    return Math.max(0, event.ts - event.remoteTurnStartedAt);
  }
  return localStart == null ? null : Math.max(0, Date.now() - localStart);
}
