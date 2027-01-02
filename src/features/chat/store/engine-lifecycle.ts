import type { LaunchSelection } from "./selection-persistence";
import { ipc, type Message } from "@/lib/ipc";
import type { EngineEventPayload } from "@/lib/events";
import { sessionForHistoryKey } from "./session-utils";
import { runRouting, bufferStreamPart, type AssistantItem } from "./stream";
import type { RegisteredInternalMessageCapture } from "@/features/plugins/runtime/hooks";
import {
  dispatchAfterTurn,
  dispatchInternalMessage,
  dispatchRuntimeEvent,
  isInternalMessageCaptureActive,
} from "@/features/plugins/runtime/hooks";
import { normalizeEngineEvent, type EngineTerminalFact } from "../normalized-runtime-events";
import type { AfterTurnEvent, InternalMessageCapture, WorkspaceMetadata } from "@ccgui/plugin-sdk";
import type { ChatEngineEvent, EngineEventDeps } from "./engine-events";

interface RunLifecycle {
  turnId: string;
  /** Exact local input before bot blocks, scoped to this resume attempt. */
  codexInput?: { row: Message; text: string; images: string[] };
  engine: string;
  /** Esc follows the local launch even after the catalog removes its tab and state. */
  computerUse?: boolean;
  sessionId: string | null;
  workspace: WorkspaceMetadata;
  captures: RegisteredInternalMessageCapture[];
  /** Stored with the run so cancellation or tab reuse cannot leak a choice. */
  initialSelection?: LaunchSelection;
  acceptedFrames?: string[];
  launchSettled?: boolean;
  /** A previous Claude turn settled while this send still owned the composer. */
  priorTurnSettled?: boolean;
  deferredAfterTurn?: AfterTurnEvent;
}

type AssistantChunk = { text: string; assistant?: AssistantItem };

interface CaptureBuffer {
  lifecycle: RunLifecycle;
  text: string;
  /** End offsets of the assistant items contributing to the unconsumed text. */
  sources: { end: number; assistant?: AssistantItem }[];
}

export const runLifecycles = new Map<string, RunLifecycle>();
export const captureBuffers = new Map<string, CaptureBuffer>();
/** Placeholder id -> lifecycle awaiting its real run id. A fast engine can
 * emit session/delta/done before the send resolves, so the lifecycle is
 * registered under the requested id. Only the send result may change that id. */
export const pendingRuns = new Map<string, RunLifecycle>();
/** Run ids already bound to a lifecycle (bounded, oldest first). Keeps a
 * trailing event from a settled run off another run's pending lifecycle. */
const knownRunIds = new Set<string>();
const KNOWN_RUN_ID_LIMIT = 512;
/** Events that outran an ambiguous set of same-engine pending sends. The
 * SendResult later identifies the owner and replays that run in order. */
interface EarlyEvents {
  events: ChatEngineEvent[];
  bytes: number;
  incomplete: boolean;
}
export const bufferedEarlyEvents = new Map<string, EarlyEvents>();
const BUFFERED_EARLY_RUN_LIMIT = 64;
const EARLY_BYTES_PER_RUN = 2 * 1024 * 1024;

export function scheduleIncompleteHistoryReload(key: string, deps: EngineEventDeps): void {
  if (!deps.get().bySession[key]?.recoverEarlyHistory) return;
  queueMicrotask(() => {
    const state = deps.get();
    const session = state.bySession[key];
    if (!session?.recoverEarlyHistory || session.streaming || state.streamingByKey[key]) return;
    const meta = sessionForHistoryKey(state, key);
    if (meta) void state.reloadSession(meta);
  });
}

export function bufferEarlyEvent(event: ChatEngineEvent): void {
  const batch = bufferedEarlyEvents.get(event.runId) ?? { events: [], bytes: 0, incomplete: false };
  bufferedEarlyEvents.delete(event.runId);
  bufferedEarlyEvents.set(event.runId, batch);
  if (bufferedEarlyEvents.size > BUFFERED_EARLY_RUN_LIMIT) {
    const oldest = bufferedEarlyEvents.keys().next().value;
    if (oldest !== undefined) bufferedEarlyEvents.delete(oldest);
  }
  const buffered = batch.events;
  // Bound memory rather than counting deltas. Never delete the unconfirmed
  // prefix or lose the terminal receipt when a legacy send ACK is delayed.
  const size = 192 + 2 * (typeof event.data === "string" ? event.data : JSON.stringify(event.data ?? null)).length;
  if (batch.bytes + size > EARLY_BYTES_PER_RUN && event.kind !== "done" && event.kind !== "error") {
    batch.incomplete = true;
    // Leave a bounded reserve for routing and interactive cards.
    const interactive = event.kind === "question" || event.kind === "plan_review" || event.kind === "session" ||
      event.kind === "turn_resumed" || event.kind === "question_settled" || event.kind === "plan_review_settled";
    if (!interactive || batch.bytes + size > 2 * EARLY_BYTES_PER_RUN) return;
  }
  batch.bytes += size;
  const last = buffered.at(-1);
  if (last?.kind === event.kind && last.assistantItemId === event.assistantItemId &&
      last.assistantPhase === event.assistantPhase &&
      (event.kind === "delta" || event.kind === "thinking") &&
      typeof last.data === "string" && typeof event.data === "string" && last.data.length < 64 * 1024) {
    buffered[buffered.length - 1] = { ...event, data: last.data + event.data };
  } else {
    buffered.push(event);
  }
}

function rememberRunId(runId: string): void {
  knownRunIds.add(runId);
  if (knownRunIds.size > KNOWN_RUN_ID_LIMIT) {
    const oldest = knownRunIds.values().next().value;
    if (oldest !== undefined) knownRunIds.delete(oldest);
  }
}

/** A frame identity the host failed to store would silently unhide that frame
 * in reloaded history, so a failed record is retried. Attempts are bounded: a
 * permanently failing backend must not spin. */
const FRAME_RECORD_RETRY_MS = 500;
const FRAME_RECORD_MAX_ATTEMPTS = 5;
const FRAME_RECORD_BATCH_SIZE = 32;

function recordAcceptedFrames(
  engine: string,
  sessionId: string,
  frames: string[],
  workspacePath: string,
  attempt: number,
): void {
  void ipc.recordAcceptedInternalFrames(engine, sessionId, frames, workspacePath).catch(() => {
    if (attempt >= FRAME_RECORD_MAX_ATTEMPTS) return;
    setTimeout(
      () => recordAcceptedFrames(engine, sessionId, frames, workspacePath, attempt + 1),
      FRAME_RECORD_RETRY_MS,
    );
  });
}

export function persistAcceptedFrames(lifecycle: RunLifecycle): void {
  const frames = lifecycle.acceptedFrames;
  const sessionId = lifecycle.sessionId;
  if (!sessionId || !frames || frames.length === 0) return;
  const accepted = frames.splice(0);
  for (let offset = 0; offset < accepted.length; offset += FRAME_RECORD_BATCH_SIZE) {
    recordAcceptedFrames(
      lifecycle.engine,
      sessionId,
      accepted.slice(offset, offset + FRAME_RECORD_BATCH_SIZE),
      lifecycle.workspace.path,
      1,
    );
  }
}

/** Register before sending. Release the returned gate after launch success or
 * rejection, so early terminal hooks cannot outrun contribution acceptance. */
export function registerPendingRunLifecycle(
  placeholderId: string,
  lifecycle: RunLifecycle,
): (sessionId?: string | null) => void {
  lifecycle.acceptedFrames = [];
  lifecycle.launchSettled = false;
  runLifecycles.set(placeholderId, lifecycle);
  captureBuffers.set(placeholderId, { lifecycle, text: "", sources: [] });
  pendingRuns.set(placeholderId, lifecycle);
  return (sessionId) => {
    if (lifecycle.launchSettled) return;
    lifecycle.launchSettled = true;
    if (sessionId && !lifecycle.sessionId) lifecycle.sessionId = sessionId;
    persistAcceptedFrames(lifecycle);
    const terminal = lifecycle.deferredAfterTurn;
    if (terminal) {
      lifecycle.deferredAfterTurn = undefined;
      dispatchAfterTurn({ ...terminal, sessionId: lifecycle.sessionId });
    }
  };
}

/** Move a pre-registered lifecycle onto the run id the send returned and adopt
 * the native session id. Safe to call after an early event already bound it, or
 * when it is already gone. */
export function bindRunLifecycle(
  placeholderId: string,
  runId: string,
  sessionId?: string | null,
): void {
  const pending = pendingRuns.get(placeholderId);
  if (!pending) {
    // An early event already bound it (or the lifecycle is gone). Still record
    // the native session so later internal-message events carry it.
    const bound = runLifecycles.get(runId);
    if (bound && sessionId) {
      bound.sessionId = sessionId;
      persistAcceptedFrames(bound);
    }
    pendingRuns.delete(placeholderId);
    rememberRunId(runId);
    return;
  }
  if (sessionId) {
    pending.sessionId = sessionId;
    persistAcceptedFrames(pending);
  }
  if (placeholderId === runId) {
    pendingRuns.delete(placeholderId);
    rememberRunId(runId);
    return;
  }
  const buffer = captureBuffers.get(placeholderId);
  pendingRuns.delete(placeholderId);
  runLifecycles.delete(placeholderId);
  captureBuffers.delete(placeholderId);
  runLifecycles.set(runId, pending);
  if (buffer) captureBuffers.set(runId, buffer);
  rememberRunId(runId);
}

// A same-session broadcast can be another client's launch. Only the ACK
// can identify a legacy backend's replacement for our requested run id.
export function awaitingOwner(event: ChatEngineEvent): boolean {
  if (!pendingRuns.size || runRouting.has(event.runId) ||
      runLifecycles.has(event.runId) || knownRunIds.has(event.runId)) return false;
  for (const pending of pendingRuns.values()) {
    if (pending.engine === event.engine &&
        (!pending.sessionId || pending.sessionId === event.sessionId)) return true;
  }
  return false;
}

export function finishRunLifecycle(
  runId: string,
  status: "completed" | "cancelled" | "failed",
  error?: string,
  sessionId?: string | null,
): void {
  const lifecycle = runLifecycles.get(runId);
  if (!lifecycle) return;
  if (sessionId) lifecycle.sessionId = sessionId;
  unregisterRunLifecycle(runId);
  const terminal: AfterTurnEvent = {
    runId,
    turnId: lifecycle.turnId,
    engine: lifecycle.engine,
    sessionId: lifecycle.sessionId,
    workspace: lifecycle.workspace,
    occurredAt: new Date().toISOString(),
    status,
    ...(error === undefined ? {} : { error }),
  };
  if (lifecycle.launchSettled === false) lifecycle.deferredAfterTurn = terminal;
  else dispatchAfterTurn(terminal);
}
export function unregisterRunLifecycle(runId: string): void {
  // A turn can settle before its send result resolved the native session id.
  // Frames accepted meanwhile are parked on the lifecycle, so flush them here:
  // after this the lifecycle is gone and a later bind finds nothing, leaving
  // the frame hidden live but visible again on reload. A run that never
  // resolved a session id has no scope to record under and cannot be saved.
  const lifecycle = runLifecycles.get(runId);
  if (lifecycle) persistAcceptedFrames(lifecycle);
  runLifecycles.delete(runId);
  captureBuffers.delete(runId);
  pendingRuns.delete(runId);
  bufferedEarlyEvents.delete(runId);
}

function frameOpen(nonce: string): string {
  return `<CCGUI_INTERNAL_${nonce}>`;
}

function frameClose(nonce: string): string {
  return `</CCGUI_INTERNAL_${nonce}>`;
}
function validInternalNonce(nonce: string | undefined): nonce is string {
  return (
    nonce !== undefined &&
    nonce.length >= 1 &&
    nonce.length <= 128 &&
    /^[A-Za-z0-9_-]+$/.test(nonce)
  );
}

/**
 * A frame is consumed (hidden from the transcript and routed to its plugin)
 * only when it parses as complete JSON, fits the byte budget, and the owning
 * plugin's synchronous validator explicitly accepts the payload. Rejected,
 * oversized, and incomplete frames stay visible — the host must not hide
 * output the plugin cannot vouch for.
 */
function acceptsCapture(
  capture: InternalMessageCapture,
  payload: unknown,
  bytes: number,
): boolean {
  if (payload === undefined || bytes > capture.maxBytes) return false;
  if (!capture.validate) return true;
  try {
    return capture.validate(payload) === true;
  } catch {
    return false;
  }
}

interface FrameMatch {
  capture: RegisteredInternalMessageCapture;
  index: number;
  open: string;
  close: string;
}

function firstFrame(rest: string, captures: RegisteredInternalMessageCapture[]) {
  let selected: FrameMatch | undefined;
  for (const capture of captures) {
    if (!isInternalMessageCaptureActive(capture)) continue;
    const nonce = capture.capture.nonce;
    if (!validInternalNonce(nonce)) continue;
    const open = frameOpen(nonce);
    const index = rest.indexOf(open);
    if (index >= 0 && (!selected || index < selected.index)) {
      selected = { capture, index, open, close: frameClose(nonce) };
    }
  }
  return selected;
}

function partialFrameStart(rest: string, captures: RegisteredInternalMessageCapture[]) {
  // Keep the longest suffix that could still become one of this run's
  // complete opening tags. Deltas may split anywhere, including inside
  // the nonce; retaining only the fixed marker leaks that frame before
  // the next chunk can complete it.
  let split = rest.length;
  for (const registered of captures) {
    if (!isInternalMessageCaptureActive(registered)) continue;
    const nonce = registered.capture.nonce;
    if (!validInternalNonce(nonce)) continue;
    const open = frameOpen(nonce);
    const maxPrefix = Math.min(rest.length, open.length - 1);
    for (let size = maxPrefix; size > 0; size--) {
      if (open.startsWith(rest.slice(-size))) {
        split = Math.min(split, rest.length - size);
        break;
      }
    }
  }
  return split;
}

export function filterAssistantChunks(runId: string, text: string, assistant?: AssistantItem, flush = false): AssistantChunk[] {
  const state = captureBuffers.get(runId);
  if (!state?.lifecycle.captures.length) return text ? [{ text, assistant }] : [];
  if (text) {
    state.text += text;
    const last = state.sources.at(-1);
    if (last && !last.assistant?.snapshot && !assistant?.snapshot &&
        last.assistant?.itemKey === assistant?.itemKey && last.assistant?.phase === assistant?.phase) {
      last.end = state.text.length;
    } else {
      state.sources.push({ end: state.text.length, assistant });
    }
  }
  const visible: AssistantChunk[] = [];
  let rest = state.text;
  let sourceIndex = 0;
  // A tag can span messages. Only accepted tag bytes are hidden. Every
  // visible slice retains its original item, including a flushed partial tag.
  const emit = (from: number, to: number, accepted = false) => {
    const offset = state.text.length - rest.length;
    let pos = offset + from;
    const limit = offset + to;
    while (pos < limit) {
      while (state.sources[sourceIndex].end <= pos) sourceIndex++;
      const source = state.sources[sourceIndex];
      const end = Math.min(source.end, limit);
      // A captured item may consist entirely of hidden text yet still own
      // a citation. Release that item in source order when its end is known.
      if (!accepted || (end === source.end && source.assistant?.memoryCitation && !source.assistant.displayed)) {
        visible.push({ text: accepted ? "" : state.text.slice(pos, end), assistant: source.assistant });
      }
      pos = end;
    }
  };
  while (rest) {
    const selected = firstFrame(rest, state.lifecycle.captures);
    if (!selected) {
      const split = flush ? rest.length : partialFrameStart(rest, state.lifecycle.captures);
      emit(0, split);
      rest = rest.slice(split);
      break;
    }
    emit(0, selected.index);
    const contentStart = selected.index + selected.open.length;
    const closeIndex = rest.indexOf(selected.close, contentStart);
    if (closeIndex < 0) {
      rest = rest.slice(selected.index);
      // A UTF-16 code unit never encodes to fewer than one UTF-8 byte, so more
      // pending units than the budget means more pending bytes too. Re-encoding
      // the whole pending payload on every delta would make this quadratic over
      // a turn; this bound is O(1) and still releases before growth is
      // unbounded.
      const pendingUnits = rest.length - selected.open.length;
      // Flushing, or a payload already past the capture's own budget: this
      // frame can never be accepted, so release it instead of holding the rest
      // of the turn behind one unterminated tag.
      if (flush || pendingUnits > selected.capture.capture.maxBytes) {
        emit(0, rest.length);
        rest = "";
      }
      break;
    }
    const payloadText = rest.slice(contentStart, closeIndex);
    const bytes = new TextEncoder().encode(payloadText).byteLength;
    let payload: unknown;
    try {
      payload = JSON.parse(payloadText);
    } catch {
      payload = undefined;
    }
    const frameEnd = closeIndex + selected.close.length;
    const frame = rest.slice(selected.index, frameEnd);
    if (!acceptsCapture(selected.capture.capture, payload, bytes) || !isInternalMessageCaptureActive(selected.capture)) {
      emit(selected.index, frameEnd);
    } else {
      emit(selected.index, frameEnd, true);
      const lifecycle = state.lifecycle;
      (lifecycle.acceptedFrames ??= []).push(frame);
      persistAcceptedFrames(lifecycle);
      dispatchInternalMessage(selected.capture, {
        runId,
        turnId: lifecycle.turnId,
        engine: lifecycle.engine,
        sessionId: lifecycle.sessionId,
        workspace: lifecycle.workspace,
        occurredAt: new Date().toISOString(),
        channel: selected.capture.capture.channel,
        ...(selected.capture.capture.nonce ? { nonce: selected.capture.capture.nonce } : {}),
        payload,
      });
    }
    rest = rest.slice(frameEnd);
  }
  const consumed = state.text.length - rest.length;
  if (consumed) {
    state.sources = state.sources.filter(source => source.end > consumed);
    for (const source of state.sources) source.end -= consumed;
    state.text = rest;
  }
  return visible;
}

export function filterInternalFrameDelta(runId: string, text: string): string {
  return filterAssistantChunks(runId, text).map(chunk => chunk.text).join("");
}

export function flushInternalFrameDelta(runId: string): string {
  return filterAssistantChunks(runId, "", undefined, true).map(chunk => chunk.text).join("");
}

export function flushCapturedText(runId: string, key: string, model: string | null, effort: string | null = null) {
  for (const chunk of filterAssistantChunks(runId, "", undefined, true)) {
    bufferStreamPart(key, "delta", chunk.text, model, effort, chunk.assistant);
  }
}

export function dispatchNormalized(event: ChatEngineEvent, terminal?: EngineTerminalFact): void {
  // Live tool permission details belong to the approval card. Plan-review
  // events have no runtime-event projection.
  if (
    (event.kind === "question" && (event.data as { permission?: unknown } | null)?.permission) ||
    event.kind === "plan_draft" ||
    event.kind === "plan_review" ||
    event.kind === "plan_review_settled"
  )
    return;
  const lifecycle = runLifecycles.get(event.runId);
  if (!lifecycle) return;
  const normalized = normalizeEngineEvent(event as EngineEventPayload, {
    turnId: lifecycle.turnId,
    workspaceId: lifecycle.workspace.id,
    workspacePath: lifecycle.workspace.path,
    occurredAt: new Date().toISOString(),
    ...(terminal ? { terminal } : {}),
  });
  if (normalized) {
    // 一次工具调用可能改多个文件（hashline / apply_patch），normalizer 以
    // 数组返回多条 file-changed；其余事件仍是单个对象。
    for (const item of Array.isArray(normalized) ? normalized : [normalized]) {
      dispatchRuntimeEvent(item);
    }
  }
}
