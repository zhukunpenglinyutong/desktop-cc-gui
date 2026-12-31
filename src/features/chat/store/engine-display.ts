import { patchReply, separateReply } from "./observed-reply";
import type { AssistantItem } from "./stream";
import type { CodexMemoryCitation } from "@/lib/ipc";
import { displayMessageText } from "../codex-memory-citation";
import { captureBuffers, filterAssistantChunks, flushCapturedText } from "./engine-lifecycle";
import { sessionKey } from "./persistence";
import { codexMessageFields } from "./codex-message-fields";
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
        m.role === "assistant" && m.live ? patchReply(m, { model }) : m,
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

function assistantMetadata(event: ChatEngineEvent): AssistantItem | undefined {
  const fields = codexMessageFields(event);
  return fields && { itemKey: fields.assistantItemKey, phase: fields.assistantPhase };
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
  for (const chunk of filterAssistantChunks(event.runId, event.data as string, assistantMetadata(event))) {
    appendAssistantDelta(event, key, deps, chunk.text, chunk.assistant);
  }
}

function appendAssistantDelta(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
  text: string,
  assistant?: AssistantItem,
) {
  if (!text && !assistant?.memoryCitation) return;
  const display = streamDisplayContext(event.runId, key, event.engine, deps);
  bufferStreamPart(
    key,
    "delta",
    text,
    display.model,
    display.effort,
    assistant,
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
  const display = streamDisplayContext(event.runId, key, event.engine, deps);
  flushCapturedText(event.runId, key, display.model, display.effort);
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
  const fields = codexMessageFields(event);
  const data = event.data as {
    role: string;
    text: string;
  };
  if (data.role !== "assistant") return;
  // A capture can span complete snapshots. Release unaccepted bytes to
  // their original items, including adjacent snapshots without item IDs.
  const citation = fields?.memoryCitation;
  const assistant: AssistantItem = {
    itemKey: fields?.assistantItemKey, phase: fields?.assistantPhase, snapshot: true, memoryCitation: citation,
  };
  const chunks = filterAssistantChunks(event.runId, data.text, assistant);
  const buffered = captureBuffers.get(event.runId)?.sources.at(-1)?.assistant === assistant;
  if (buffered && !chunks.length) return;
  let snapshotStart = chunks.length;
  while (snapshotStart && chunks[snapshotStart - 1].assistant === assistant) snapshotStart--;
  if (snapshotStart) {
    const display = streamDisplayContext(event.runId, key, event.engine, deps);
    for (const chunk of chunks.slice(0, snapshotStart)) {
      bufferStreamPart(key, "delta", chunk.text, display.model, display.effort, chunk.assistant);
    }
  }
  const text = chunks.slice(snapshotStart).map(chunk => chunk.text).join("");
  const hasBody = event.engine !== "codex" || displayMessageText({ role: "assistant", text }, "codex").trim().length > 0;
  // Keep the visible prefix open only while its own candidate is pending.
  if (buffered && (text || citation)) assistant.displayed = true;
  const pending = drainPending(key);
  deps.set((s) => {
    const prev = s.bySession[key] ?? EMPTY_SESSION;
    const settled = settleLiveRows(applyPendingStream(prev, pending));
    if (!text && !citation) {
      return {
        bySession: {
          ...s.bySession,
          [key]: { ...prev, messages: settled },
        },
      };
    }
    const seq = settled.length ? settled[settled.length - 1].seq + 1 : 1;
    const durationMs = prev.turnStartedAt
      ? Math.max(0, Date.now() - prev.turnStartedAt)
      : null;
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...prev,
          messages: [
            ...settled,
            {
              role: "assistant",
              ...fields,
              ...(prev.observedTurn != null && { observedTurn: prev.observedTurn }),
              text,
              ts: new Date().toISOString(),
              model: stampedModel(deps, event.engine, key),
              effort: stampedEffort(deps, event.engine, key),
              ...(hasBody ? { durationMs } : {}),
              ...(buffered ? { live: true } : {}),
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

export function onAssistantMetadata(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  if (event.engine !== "codex") return;
  const data = event.data as { itemId?: unknown; phase?: unknown; memoryCitation?: CodexMemoryCitation } | null;
  if (typeof data?.itemId !== "string" || !data.itemId) return;
  const itemKey = JSON.stringify([event.runId, data.itemId]);
  const phase = typeof data.phase === "string" ? data.phase : undefined;
  const citation = data.memoryCitation;
  if (!phase && !citation) return;
  let buffered = false;
  for (const source of captureBuffers.get(event.runId)?.sources ?? []) {
    if (source.assistant?.itemKey !== itemKey) continue;
    buffered = true;
    if (phase) source.assistant.phase = phase;
    if (citation) source.assistant.memoryCitation = citation;
  }
  const pending = drainPending(key);
  deps.set((s) => {
    const prev = s.bySession[key] ?? EMPTY_SESSION;
    const messages = separateReply(applyPendingStream(prev, pending), itemKey, phase, citation);
    let updated = messages;
    let lastFragment = true;
    for (let index = messages.length - 1; index >= 0; index--) {
      const message = messages[index];
      if (message.role !== "assistant" || message.assistantItemKey !== itemKey) continue;
      const attachCitation = lastFragment && citation;
      lastFragment = false;
      if ((!phase || message.assistantPhase === phase) && !attachCitation) continue;
      if (updated === messages) updated = messages.slice();
      updated[index] = patchReply(message, {
        ...(phase ? { assistantPhase: phase } : {}),
        ...(attachCitation ? { memoryCitation: citation } : {}),
      });
    }
    // A fully captured item can still own a source even with no visible body.
    if (lastFragment && citation && !buffered) {
      updated = [...updated, {
        seq: (updated.at(-1)?.seq ?? 0) + 1, role: "assistant", text: "",
        ts: new Date().toISOString(), live: true, assistantItemKey: itemKey,
        ...(prev.observedTurn != null && { observedTurn: prev.observedTurn }),
        ...(phase ? { assistantPhase: phase } : {}), memoryCitation: citation,
      }];
    }
    if (updated === prev.messages) return s;
    return { bySession: { ...s.bySession, [key]: { ...prev, messages: updated } } };
  });
}
