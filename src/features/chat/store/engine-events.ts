import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { ipc, type Message, type QuestionSpec, type SessionMeta } from "@/lib/ipc";
import type { PlanReview, PlanReviewStatus } from "@/lib/ipc";
import { invalidateSlashCommandCatalog } from "@/components/application/ai-chat/slash-commands";
import type { EngineEventPayload } from "@/lib/events";
import {
  applyPlanDraft,
  applyPlanReview,
  movePendingPlanReviews,
  patchPlanReview,
  updatePendingPlanReviews,
} from "./plan-review";
import { computerUseRuns, ownsComputerUse, setComputerUseShortcut, releaseComputerUseIfIdle } from "./computer-use";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { pendingWorkspaceOfKey, dedupeTabs, persistTabs, sessionKey } from "./persistence";
import {
  notifyTurnComplete,
  notifyInterrupted,
  notifyTurnError,
  notifyQuestion,
  notifyPlanReview,
  notifyPermissionRequest,
} from "@/lib/notifications";
import { planRevisionStatus, turnAwaitsUser, turnReplyText } from "./turn-notice";
import { turnStartIndex } from "../internal-rows";
import { migrateSessionContributions } from "./session-contributions";
import { moveComposerState } from "./attachments";
import { migrateAutoCompactSettings } from "../auto-compact-context";
import {
  EMPTY_SESSION,
  appendToolMessages,
  applyPendingStream,
  bufferStreamPart,
  cancelPendingQuestions,
  drainPending,
  stoppingRuns,
  hasUnackedSend,
  noteSessionActivity,
  nextReceiptOrder,
  runOwner,
  routedRunsFor,
  type SendOwner,
  type SessionState,
  staleRunKey,
  migratePendingStream,
  moveSessionFlag,
  patchSession,
  resolveSessionEffort,
  resolveSessionModel,
  rememberSettledRun,
  routeRun,
  runRouting,
  settledRuns,
  scheduleDeltaFlush,
  setSessionFlag,
  settleLiveRows,
  touchRun,
  untrackRun,
  updatePendingStreamModel,
  type ToolMessageInput,
} from "./stream";
import type { ChatStore } from "../store";
import {
  ASK_OTHER_OPTION,
  askLoops,
  declaredMulti,
  openAskLoop,
  parseAskFrame,
  takeAskEditor,
  type AskLoop,
} from "./ask-loop";
import {
  mergeUsage,
  occupancyUsageOf,
  parseUsage,
  reportedContextWindow,
  type ParsedUsage,
} from "../usage";
import type {
  RegisteredInternalMessageCapture,
} from "@/features/plugins/runtime/hooks";
import {
  dispatchAfterTurn,
  dispatchInternalMessage,
  dispatchRuntimeEvent,
  dispatchSessionCreated,
  isInternalMessageCaptureActive,
} from "@/features/plugins/runtime/hooks";
import { normalizeEngineEvent, type EngineTerminalFact } from "../normalized-runtime-events";
import { workspaceMetadata } from "./lifecycle";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { sessionSelection } from "./selection";
import type { AfterTurnEvent, InternalMessageCapture, WorkspaceMetadata } from "@ccgui/plugin-sdk";
import { migrateSelectedBot } from "@/features/bots/selected-bot";
interface RunLifecycle {
  owner?: SendOwner;
  turnId: string;
  engine: string;
  sessionId: string | null;
  workspace: WorkspaceMetadata;
  captures: RegisteredInternalMessageCapture[];
  acceptedFrames?: string[];
  launchSettled?: boolean;
  /** A previous Claude turn settled while this send still owned the composer. */
  priorTurnSettled?: boolean;
  deferredAfterTurn?: AfterTurnEvent;
}

interface CaptureBuffer {
  lifecycle: RunLifecycle;
  text: string;
}

const runLifecycles = new Map<string, RunLifecycle>();
// A Stop can still owe afterTurn after its transport id has been reused.
// The old owner stays reachable only for as long as that operation does.
const ownedLifecycles = new WeakMap<SendOwner, RunLifecycle>();
const captureBuffers = new Map<string, CaptureBuffer>();
/** Placeholder id -> lifecycle awaiting its real run id. A fast engine can
 * emit session/delta/done before the send resolves, so the lifecycle is
 * registered under the requested id. Only the send result may change that id. */
const pendingRuns = new Map<string, RunLifecycle>();
/** Run ids already bound to a lifecycle (bounded, oldest first). Keeps a
 * trailing event from a settled run off another run's pending lifecycle. */
const knownRunIds = new Set<string>();
const KNOWN_RUN_ID_LIMIT = 512;
/** Events that outran an ambiguous set of same-engine pending sends. The
 * SendResult later identifies the owner and replays that run in order. */
interface EarlyEvents {
  events: ChatEngineEvent[];
  candidates: Set<SendOwner>;
  routedOwner?: SendOwner;
  bytes: number;
  incomplete: boolean;
}
const bufferedEarlyEvents = new Map<string, EarlyEvents>();
const BUFFERED_EARLY_RUN_LIMIT = 64;
const EARLY_BYTES_PER_RUN = 2 * 1024 * 1024;

function scheduleIncompleteHistoryReload(key: string, deps: EngineEventDeps): void {
  if (!deps.get().bySession[key]?.recoverEarlyHistory) return;
  queueMicrotask(() => {
    const state = deps.get();
    const session = state.bySession[key];
    if (!session?.recoverEarlyHistory || session.streaming || state.streamingByKey[key]) return;
    const meta = state.sessions.find(s => sessionKey(s.engine, s.sessionId, s.workspacePath) === key);
    if (meta) void state.reloadSession(meta);
  });
}

function bufferEarlyEvent(event: ChatEngineEvent, afterTerminal = false): void {
  const batch: EarlyEvents = bufferedEarlyEvents.get(event.runId) ?? {
    events: [], bytes: 0, incomplete: false,
    candidates: new Set(candidateOwners(event)),
    // The previous owner can still be routed while Stop waits for IPC.
    // Its buffered terminal already closed its conversational prefix.
    routedOwner: afterTerminal ? undefined : runOwner(event.runId),
  };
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
  if (last?.kind === event.kind &&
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

function persistAcceptedFrames(lifecycle: RunLifecycle): void {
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
  lifecycle.owner ??= { turnId: lifecycle.turnId, requestedRunId: placeholderId };
  ownedLifecycles.set(lifecycle.owner, lifecycle);
  lifecycle.acceptedFrames = [];
  lifecycle.launchSettled = false;
  runLifecycles.set(placeholderId, lifecycle);
  captureBuffers.set(placeholderId, { lifecycle, text: "" });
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
  owner?: SendOwner,
): void {
  const pending = pendingRuns.get(placeholderId);
  // An early terminal can remove the placeholder. Its launch closure still
  // adopts the native id, but this ACK must never edit another binding.
  if (!pending) {
    // A second confirmation can supply a native session after binding.
    const bound = runLifecycles.get(runId);
    if (bound?.owner?.requestedRunId === placeholderId && (!owner || bound.owner === owner) && sessionId) {
      bound.sessionId = sessionId;
      persistAcceptedFrames(bound);
    }
    return;
  }
  if (owner && pending.owner !== owner) return;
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
  else captureBuffers.delete(runId);
  rememberRunId(runId);
}

function* candidateOwners(event: ChatEngineEvent) {
  for (const pending of pendingRuns.values()) {
    if (pending.owner && pending.engine === event.engine &&
        (!pending.sessionId || !event.sessionId || pending.sessionId === event.sessionId)) yield pending.owner;
  }
}

// Capture eligible launches at arrival. A later launch with the same engine
// must never inherit an earlier unclaimed prefix.
function awaitingOwner(event: ChatEngineEvent): boolean {
  if (!pendingRuns.size || runRouting.has(event.runId) ||
      runLifecycles.has(event.runId) || knownRunIds.has(event.runId)) return false;
  return !candidateOwners(event).next().done;
}

function waitingForAck(batch: EarlyEvents): boolean {
  for (const owner of batch.candidates) {
    if (pendingRuns.get(owner.requestedRunId)?.owner === owner) return true;
  }
  return false;
}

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

export function finishRunLifecycle(
  runId: string,
  status: "completed" | "cancelled" | "failed",
  error?: string,
  sessionId?: string | null,
  owner?: SendOwner,
): void {
  const lifecycle = owner ? ownedLifecycles.get(owner) : runLifecycles.get(runId);
  if (!lifecycle) return;
  if (sessionId) lifecycle.sessionId = sessionId;
  if (runLifecycles.get(runId) === lifecycle) unregisterRunLifecycle(runId);
  else {
    persistAcceptedFrames(lifecycle);
    if (lifecycle.owner) ownedLifecycles.delete(lifecycle.owner);
  }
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
  if (lifecycle?.owner) ownedLifecycles.delete(lifecycle.owner);
  runLifecycles.delete(runId);
  captureBuffers.delete(runId);
  pendingRuns.delete(runId);
  if (!lifecycle) bufferedEarlyEvents.delete(runId);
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

function processCaptureBuffer(runId: string, flush: boolean): string {
  const state = captureBuffers.get(runId);
  if (!state) return "";
  // No capture registered for this run (the default when no plugin asked for
  // one): nothing can ever be a hidden frame, so the buffered text is visible
  // as-is. Returning it here — and clearing it — keeps deltas flowing; the
  // frame scanner below would otherwise hold the text forever.
  if (state.lifecycle.captures.length === 0) {
    const visible = state.text;
    state.text = "";
    return visible;
  }
  let visible = "";
  let rest = state.text;
  while (rest) {
    let selected:
      | { capture: RegisteredInternalMessageCapture; index: number; open: string; close: string }
      | undefined;
    for (const capture of state.lifecycle.captures) {
      if (!isInternalMessageCaptureActive(capture)) continue;
      const nonce = capture.capture.nonce;
      if (!validInternalNonce(nonce)) continue;
      const open = frameOpen(nonce);
      const index = rest.indexOf(open);
      if (index >= 0 && (!selected || index < selected.index)) {
        selected = { capture, index, open, close: frameClose(nonce) };
      }
    }
    if (!selected) {
      if (flush) {
        visible += rest;
        rest = "";
      } else {
        // Keep the longest suffix that could still become one of this run's
        // complete opening tags. Deltas may split anywhere, including inside
        // the nonce; retaining only the fixed marker leaks that frame before
        // the next chunk can complete it.
        let split = rest.length;
        for (const registered of state.lifecycle.captures) {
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
        visible += rest.slice(0, split);
        rest = rest.slice(split);
      }
      break;
    }
    visible += rest.slice(0, selected.index);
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
        visible += rest;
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
      visible += frame;
    } else {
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
  state.text = rest;
  return visible;
}

export function filterInternalFrameDelta(runId: string, text: string): string {
  const state = captureBuffers.get(runId);
  if (!state) return text;
  state.text += text;
  return processCaptureBuffer(runId, false);
}

export function flushInternalFrameDelta(runId: string): string {
  return processCaptureBuffer(runId, true);
}

function dispatchNormalized(event: ChatEngineEvent, terminal?: EngineTerminalFact): void {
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

/** Collapse whitespace and cap a prompt for use as a session title. */
export function firstLineTitle(text: string): string {
  return text.replace(/\s+/g, " ").trim().slice(0, 40);
}

/** List-cache entry for a session the backend scanner has not seen yet. */
export function optimisticMeta(
  engine: string,
  sessionId: string,
  workspacePath: string,
  title: string,
): SessionMeta {
  const now = Date.now();
  return {
    engine,
    sessionId,
    workspacePath,
    filePath: "",
    fileSize: 0,
    fileMtimeMs: 0,
    title,
    preview: "",
    createdAt: now,
    updatedAt: now,
    messageCount: 1,
    pinned: false,
    customTitle: null,
  };
}

/** Insert a freshly created session into the sidebar list cache (or bump its
 * timestamp when already present). Without this the row and the tab title
 * stayed missing/"新对话" until the post-turn rescan completed. */
export function upsertSessionMetaInto(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  meta: SessionMeta,
) {
  set((s) => {
    if (s.archivedSessionKeys[sessionKey(meta.engine, meta.sessionId, meta.workspacePath)]) {
      return {};
    }
    const idx = s.sessions.findIndex(
      (x) => x.engine === meta.engine && x.sessionId === meta.sessionId,
    );
    if (idx < 0) return { sessions: [meta, ...s.sessions] };
    const sessions = s.sessions.slice();
    sessions[idx] = { ...sessions[idx], updatedAt: meta.updatedAt };
    return { sessions };
  });
}

/** Rows and the ledger describe this turn, not the next picker selection.
 * activeModel is seeded on send and updated by engine reports; it may be a
 * concrete custom model while the tab deliberately keeps a family alias. */
function stampedModel(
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
function stampedEffort(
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
function applyModelDisplay(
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
function applyEffortDisplay(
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
function onLaunch(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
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
function onServed(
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

/** Sessions whose run is inside a provider-retry backoff. Kept out of the
 *  store read path on purpose: the delta handlers test this set (O(1)) rather
 *  than reading `bySession` for every streamed token. */
const retryingKeys = new Set<string>();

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

function dropStreamDisplayContext(runId: string) {
  streamDisplayContexts.delete(runId);
}

function onDelta(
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

function onThinking(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  // Content resumed: a re-issued request succeeded, so the retry chip goes.
  if (retryingKeys.has(key)) clearRetry(key, deps);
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

function onMessage(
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

/** Model a local send resolved for a session key, held until the run reports
 *  the native session id (`session` event) so the two can be remembered
 *  together — the engine transcript only carries the bare model name, and the
 *  new session's id is not known before that event. Only local sends fill
 *  this: an observer must never write its own (bare) reading of a run. */
const pendingSessionModels = new Map<string, string>();
/** Same hand-off for the reasoning level: it is chosen before the first send
 *  of a new session and can only be filed under the id the `session` event
 *  carries. */
const pendingSessionEfforts = new Map<string, string>();
/** Same hand-off for the in-app channel: spawn injects env from this id, and
 *  a brand-new session only learns its native id from the `session` event. */
const pendingSessionProviders = new Map<string, string>();

export function rememberModelForRun(
  key: string,
  model: string | null | undefined,
) {
  if (model) pendingSessionModels.set(key, model);
}

export function rememberEffortForRun(
  key: string,
  effort: string | null | undefined,
) {
  if (effort) pendingSessionEfforts.set(key, effort);
}

export function rememberProviderForRun(
  key: string,
  provider: string | null | undefined,
) {
  if (provider) pendingSessionProviders.set(key, provider);
}

function onSession(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const nativeId = event.data as string;
  // Init can arrive after this event: SessionStart hooks emit
  // `system/hook_started` (with a session_id) before `system/init`, and the
  // backend records the advertised command list only when init is parsed.
  // This is a best-effort refresh; `onDone` invalidates again once the first
  // turn settles, so a catalog fetched during the hook window is not cached
  // for its full TTL.
  if (event.engine === "claude") invalidateSlashCommandCatalog();
  const lifecycle = runLifecycles.get(event.runId);
  if (lifecycle) {
    lifecycle.sessionId = nativeId;
    persistAcceptedFrames(lifecycle);
  }
  // Resolve the workspace from the tab that owns this key — not from the
  // active tab. A first message sent on a background tab must not adopt the
  // foreground tab's workspace (the session would be orphaned there).
  const state = deps.get();
  const owner = state.openTabs.find(
    (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
  );
  const pendingCandidates = state.openTabs.filter(
    (t) =>
      t.engine === event.engine &&
      t.sessionId === null &&
      state.bySession[sessionKey(t.engine, null, t.workspacePath)] !==
        undefined,
  );
  // With several pending tabs of one engine, guessing would pin the session
  // onto an unrelated tab's workspace. Adopt only a unique candidate;
  // otherwise fall back to the active tab's workspace.
  const tab =
    owner ?? (pendingCandidates.length === 1 ? pendingCandidates[0] : undefined);
  // 插件轮次（ctx.sessions.startRun）不占标签页：工作区要从轮次路由键
  // （`new:<engine>:<workspacePath>`）取。回落成「当前激活工作区」会让新行
  // 先挂在用户正看着的仓库下（点同步才归位），还可能把前台的待发标签页
  // 认领成这个会话。
  const routedWorkspace = tab ? "" : pendingWorkspaceOfKey(event.engine, key);
  const workspacePath =
    lifecycle?.workspace.path ||
    tab?.workspacePath ||
    routedWorkspace ||
    deps.get().active?.workspacePath ||
    "";
  const newKey = sessionKey(event.engine, nativeId, workspacePath);
  // The active tab may be the pending tab about to adopt this native id: its
  // retained activation (sessionId:null) can never be repaired afterwards —
  // emitSessionSelectionChanged matches the retained payload on
  // engine+sessionId — so it needs a fresh activation emit below.
  const activeAdoptsPending =
    state.active?.engine === event.engine &&
    state.active.sessionId === null &&
    state.active.workspacePath === workspacePath;
  // The event can resolve straight to the native key when it beat the send
  // response (the run had no routing entry yet). The turn rows and streaming
  // flag still sit under the pending key then; migrate from there instead of
  // orphaning them on a key nothing renders.
  const pendingKey = sessionKey(event.engine, null, workspacePath);
  // The live turn sits under the pending key only while the run is still
  // routed there (the session event beat the send response). A stopped or
  // failed pending chat in the same workspace belongs to a different run:
  // folding it in would merge its rows into this session and clobber the
  // draft the user is typing.
  const fromKey =
    pendingKey !== newKey && runRouting.get(event.runId) === pendingKey
      ? pendingKey
      : key;

  const sentModel =
    pendingSessionModels.get(fromKey) ?? pendingSessionModels.get(key);
  if (sentModel) {
    pendingSessionModels.delete(fromKey);
    pendingSessionModels.delete(key);
    void ipc
      .rememberSessionModel?.(event.engine, nativeId, sentModel)
      ?.catch(() => {});
  }
  const sentEffort =
    pendingSessionEfforts.get(fromKey) ?? pendingSessionEfforts.get(key);
  if (sentEffort) {
    pendingSessionEfforts.delete(fromKey);
    pendingSessionEfforts.delete(key);
    void ipc
      .rememberSessionEffort?.(event.engine, nativeId, sentEffort)
      ?.catch(() => {});
  }
  const sentProvider =
    pendingSessionProviders.get(fromKey) ?? pendingSessionProviders.get(key);
  if (sentProvider) {
    pendingSessionProviders.delete(fromKey);
    pendingSessionProviders.delete(key);
    void ipc
      .rememberSessionProvider?.(event.engine, nativeId, sentProvider)
      ?.catch(() => {});
  }

  void reapOrphanedRuns(deps.set, routeRun(event.runId, newKey));
  // Unflushed stream chunks sit under the pre-migration key; move them too.
  migratePendingStream(fromKey, newKey);
  // A delta-only engine reports no native id from the send, so a remembered
  // session contribution still sits under the pending scope. Rekey it onto the
  // native id exactly like the session state (the workspace resolved above is
  // the one sendPrompt remembered under), so later turns re-inject it.
  deps.set((s) => {
    const next = migrateSessionContributions(
      s.sessionContributions,
      event.engine,
      workspacePath,
      nativeId,
    );
    return next ? { sessionContributions: next } : {};
  });
  // Migrate pending key -> native key.
  deps.set((s) => {
    const prev = s.bySession[fromKey];
    if (!prev) return {};
    const cur = s.bySession[newKey];
    const messages =
      cur && cur !== prev && cur.messages.length > 0
        ? [...prev.messages, ...cur.messages]
        : prev.messages;
    // prev (the sender's live turn under the pending key) owns the scalar
    // fields: queue, turnStartedAt, streaming and the active model/effort/
    // provider stamps. cur is a placeholder built from EMPTY_SESSION by
    // events that beat this session event to the native key — spreading it
    // last would silently drop a queue the user filled mid-flight. cur keeps
    // only what arrived under the native key: usage tails and settle records.
    const bySession = {
      ...s.bySession,
      [newKey]: {
        ...cur,
        ...prev,
        messages,
        usage: cur?.usage ?? prev.usage,
        turnUsage: cur?.turnUsage ?? prev.turnUsage,
        settledRunIds: [
          ...new Set([
            ...(prev.settledRunIds ?? []),
            ...(cur && cur !== prev ? (cur.settledRunIds ?? []) : []),
          ]),
        ],
      },
    };
    if (fromKey !== newKey) delete bySession[fromKey];
    const drafts = { ...s.drafts };
    // A same-key migration (a resumed engine re-announces its id every turn)
    // must never touch the draft: the user is typing the next message while
    // this event lands. When the keys differ, the pending draft follows the
    // tab, but never over an already-typed native draft.
    if (fromKey !== newKey && drafts[fromKey] !== undefined) {
      if (drafts[newKey] === undefined) drafts[newKey] = drafts[fromKey];
      delete drafts[fromKey];
    }
    // Pending attachments follow their tab the same way the draft does: the
    // composer reads the native key afterwards, so chips left under `new:`
    // would vanish from the very conversation that sent them. The recorded
    // move also redirects a picture that is still being saved.
    const attachments = moveComposerState(s, fromKey, newKey);
    const streamingByKey = moveSessionFlag(s.streamingByKey, fromKey, newKey);
    const retryingByKey = moveSessionFlag(s.retryingByKey, fromKey, newKey);
    const activeNext =
      s.active &&
      s.active.engine === event.engine &&
      s.active.sessionId === null &&
      s.active.workspacePath === workspacePath
        ? { ...s.active, sessionId: nativeId, effort: undefined, provider: undefined }
        : s.active;
    return {
      bySession,
      drafts,
      ...attachments,
      pendingPlanReviewsByKey: movePendingPlanReviews(s.pendingPlanReviewsByKey, fromKey, newKey),
      streamingByKey,
      retryingByKey,
      active: activeNext,
    };
  });
  // The pending tab owning this run adopts the native id. Stamp only the
  // first match: blanketing every pending tab of this engine+workspace
  // would turn a second "new chat" tab into a duplicate of this session
  // (identical React keys break the tab strip). Match by the resolved
  // workspace, so a background tab updates itself, not the foreground tab.
  deps.set((s) => {
    let stamped = false;
    const openTabs = dedupeTabs(
      s.openTabs.map((t) => {
        if (
          stamped ||
          t.engine !== event.engine ||
          t.sessionId !== null ||
          t.workspacePath !== workspacePath
        ) {
          return t;
        }
        stamped = true;
        return { ...t, sessionId: nativeId, effort: undefined, provider: undefined };
      }),
    );
    persistTabs(openTabs, s.active);
    return { openTabs };
  });
  if (activeAdoptsPending && deps.get().active?.sessionId === nativeId) {
    emitSessionActivated(
      event.engine,
      nativeId,
      sessionSelection(deps.get(), event.engine, nativeId, workspacePath),
    );
  }
  const createdKey = sessionKey(event.engine, nativeId, workspacePath);
  if (!deps.get().createdSessionKeys[createdKey]) {
    deps.set((s) => ({
      createdSessionKeys: { ...s.createdSessionKeys, [createdKey]: true },
    }));
    // One workspace, one identity: fall back to the same metadata helper every
    // other hook event uses — fabricating id = path would hand plugins a
    // second identity for the same directory.
    // Test doubles and early boot states may lack the workspaces list; the
    // helper derives a stable id from the path either way.
    const workspace =
      lifecycle?.workspace ?? workspaceMetadata(deps.get().workspaces ?? [], workspacePath);
    dispatchSessionCreated({
      engine: event.engine,
      sessionId: nativeId,
      workspace,
      occurredAt: new Date().toISOString(),
    });
  }
  // The pinned agent followed the draft key; move it onto the native id so
  // the next send in this tab injects it again.
  migrateSelectedBot(workspacePath, nativeId);
  // The auto-compaction threshold/toggle follows the draft too: a value set on
  // a brand-new chat must survive the adoption of the native session id.
  migrateAutoCompactSettings(
    sessionKey(event.engine, null, workspacePath),
    newKey,
  );
  // Sidebar row + tab title pick the new session up immediately instead of
  // waiting for the post-turn rescan.
  const firstUser = (deps.get().bySession[newKey]?.messages ?? []).find(
    (m) => m.role === "user",
  );
  deps.upsertSessionMeta(
    optimisticMeta(
      event.engine,
      nativeId,
      workspacePath,
      firstUser ? firstLineTitle(firstUser.text) : "",
    ),
  );
}

/** Running token totals for the reply in flight, keyed by run. `usage` keeps
 *  the newest report (the context meter needs occupancy, not a sum), while
 *  the tail indicator and the settled row show this total: what the reply has
 *  spent so far. Claude reports nothing until the end, so it never appears. */
const turnUsageTotals = new Map<string, ParsedUsage>();
/** Drop a run's usage bookkeeping (settled, interrupted, or swept). */
export function dropRunUsage(runId: string) {
  turnUsageTotals.delete(runId);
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
  const owners = new Map(candidates.map(([id]) => [id, runOwner(id)]));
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
    if (runOwner(runId) !== owners.get(runId)) continue;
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
  const byKey = new Map<string, string[]>();
  for (const [runId, key] of orphaned) {
    recordTerminal(runId, "error", true);
    runRouting.delete(runId);
    untrackRun(runId);
    rejectedStopRuns.delete(runId);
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
  let releaseComputerUse = false;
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

function onUsage(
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

function terminalOwnership(event: ChatEngineEvent, key: string, prev: SessionState) {
  const owner = runOwner(event.runId);
  const stopRejected = !!owner && rejectedStopRuns.get(event.runId) === owner;
  if (stopRejected) rejectedStopRuns.delete(event.runId);
  const continuing = (prev.resumedRunId === event.runId && hasLocalSuccessor(event, key)) ||
    (stopRejected && routedRunsFor(key).some(id => id !== event.runId));
  return { stopRejected, continuing };
}

function onError(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const rawError = typeof event.data === "string" ? event.data : "";
  const errorMessage = localizedEngineError(rawError);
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
  clearRetry(key, deps);
  // A round cannot outlive its turn: the CLI's question died with it.
  if (askLoops.get(key)?.runId === event.runId) askLoops.delete(key);
  if (deps.get().bySession[key]?.compaction) patchSession(deps.set, key, { compaction: null });
  // Fold unflushed chunks into rows and settle them: the turn stops here,
  // and the scheduled flush must not write them in after the fact.
  const prev = deps.get().bySession[key] ?? EMPTY_SESSION;
  const { stopRejected, continuing } = terminalOwnership(event, key, prev);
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
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          messages,
          error: cur.deliveryUncertain ? cur.error : errorMessage,
          interrupted: stopRejected ? false : cur.interrupted,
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
  if (!prev.interrupted || stopRejected) {
    if (looksLikeDisconnection(rawError)) {
      void notifyInterrupted(key, errorMessage);
    } else {
      void notifyTurnError(key, errorMessage);
    }
  }
  void deps.refreshSessionUsage?.(key).catch(() => {});
  // An error settles the turn exactly like done does — the messages typed
  // behind it are the user's next step, and parking them here left the queue
  // stuck until it was sent or cleared by hand. A stop is still the user's
  // own call: that queue stays parked, even when the stop was rejected.
  if (!prev.interrupted && !prev.queuePaused && !stopRejected && !continuing && !prev.deliveryUncertain) deps.drainQueue(key);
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

/** Patch the grant state of one card row, located by its message seq. */
export function patchGrantBySeq(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  key: string,
  seq: number,
  patch: (grant: NonNullable<Message["grant"]>) => NonNullable<Message["grant"]>,
) {
  set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    let changed = false;
    const messages = cur.messages.map((m) => {
      if ((m.actionSeq ?? m.seq) !== seq || m.role !== "grant" || !m.grant) return m;
      changed = true;
      return { ...m, grant: patch(m.grant) };
    });
    if (!changed) return {};
    return { bySession: { ...s.bySession, [key]: { ...cur, messages } } };
  });
}

/** Control-protocol request IDs are scoped to the run that issued them. */
export function patchQuestionByRequestId(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  key: string,
  runId: string,
  requestId: string,
  patch: (question: NonNullable<Message["question"]>) => NonNullable<Message["question"]>,
) {
  set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    let changed = false;
    const messages = cur.messages.map((m) => {
      const question = m.question;
      if (m.role !== "question" || question?.runId !== runId || question.requestId !== requestId) return m;
      const next = patch(question);
      if (next === question) return m;
      changed = true;
      return { ...m, question: next };
    });
    if (!changed) return {};
    return { bySession: { ...s.bySession, [key]: { ...cur, messages } } };
  });
}

/** Patch a question card by its row seq: a multi-select round keeps one card
 * across the fresh request ids the CLI re-asks it with. */
export function patchQuestionBySeq(
  set: (fn: (s: ChatStore) => Partial<ChatStore>) => void,
  key: string,
  seq: number,
  patch: (question: NonNullable<Message["question"]>) => NonNullable<Message["question"]>,
) {
  set((s) => {
    const cur = s.bySession[key];
    if (!cur) return {};
    let changed = false;
    const messages = cur.messages.map((m) => {
      if ((m.actionSeq ?? m.seq) !== seq || m.role !== "question" || !m.question) return m;
      changed = true;
      return { ...m, question: patch(m.question) };
    });
    if (!changed) return {};
    return { bySession: { ...s.bySession, [key]: { ...cur, messages } } };
  });
}

/** A permission denial arrives mid-turn (tool_result) and again in the
 * final result's permission_denials; one card per denied path. The card is
 * the actionable surface: grant → next launch gets --add-dir. */
function onPermissionDenied(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const data = event.data as {
    tool?: string | null;
    path?: string | null;
    message?: string;
    toolUseId?: string | null;
  };
  const path = data.path?.trim() || null;
  const message = (data.message ?? "").trim();
  const toolUseId = data.toolUseId?.trim() || null;
  let rowSeq = -1;
  updateLiveMessages(deps, key, event, (messages) => {
    // The result line repeats the turn's denials, and its copy can disagree
    // with the mid-turn one on path and text (e.g. a path scraped from the
    // error text vs none in the tool input): the same call id is the same
    // denial, even on a card the user already declined.
    const dup = messages.some(
      (m) =>
        m.role === "grant" &&
        ((toolUseId !== null && m.grant?.toolUseId === toolUseId) ||
          ((path ? m.path === path : m.text === message) && m.grant?.status !== "declined")),
    );
    if (dup) return null;
    rowSeq = (messages.at(-1)?.seq ?? 0) + 1;
    return [...messages, {
      seq: rowSeq,
      role: "grant",
      text: message,
      path,
      ts: new Date().toISOString(),
      grant: { status: "pending", toolUseId },
    }];
  });
  // Preview the directory a grant would cover; failure is non-fatal — the
  // backend re-resolves inside grant_root.
  if (path && rowSeq > 0) {
    void ipc
      .grantScope(path)
      .then((dir) =>
        patchGrantBySeq(deps.set, key, rowSeq, (grant) => ({ ...grant, dir })),
      )
      .catch(() => {});
  }
  if (rowSeq > 0) {
    void notifyPermissionRequest(key, path ?? "", message || data.tool?.trim() || "");
  }
}

/** End a multi-select round through the CLI's free-form row: the only answer
 * that both stops the re-ask loop and reaches the formatted result. */
function sendAskTerminator(loop: AskLoop, key: string, deps: EngineEventDeps) {
  void ipc
    .answerQuestion(loop.runId, loop.requestId, { [loop.base]: ASK_OTHER_OPTION })
    .catch((error) => patchSession(deps.set, key, { error: errorText(error) }));
}

const OMP_PERMISSION_KIND_I18N: Record<string, string> = {
  allow_once: "chat.ompPermissionAllowOnce",
  allow_always: "chat.ompPermissionAllowAlways",
  reject_once: "chat.ompPermissionRejectOnce",
  reject_always: "chat.ompPermissionRejectAlways",
};

function localizeOmpPermissionQuestions(
  questions: QuestionSpec[],
  ompAcpPermission?: { kinds?: Record<string, string> },
): QuestionSpec[] {
  if (!ompAcpPermission) return questions;
  const kinds = ompAcpPermission.kinds ?? {};
  return questions.map((q) => ({
    ...q,
    question: q.question.trim() ? q.question : i18n.t("chat.ompPermissionFallbackTitle"),
    options: (q.options ?? []).map((opt) => {
      if (opt.description) return opt;
      const key = OMP_PERMISSION_KIND_I18N[kinds[opt.label] ?? ""];
      return key ? { ...opt, description: i18n.t(key) } : opt;
    }),
  }));
}

function onToolPermission(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
  requestId: string,
  permission: NonNullable<NonNullable<Message["question"]>["permission"]>,
  toolUseId?: string | null,
) {
  const { toolName, input } = permission;
  if (!toolName || !input || typeof input !== "object" || Array.isArray(input)) return;
  if (event.engine === "codex") {
    if (!["commandExecution", "fileChange", "permissions"].includes(toolName)) return;
  } else if (event.engine !== "claude") return;
  // Codex grants an additional permissions profile for the turn. Its command
  // and file decisions, like Claude tool approvals, cover a single request.
  const turnGrant = event.engine === "codex" && toolName === "permissions";
  let added = false;
  updateLiveMessages(deps, key, event, (messages) => {
    if (messages.some((m) => m.question?.runId === event.runId &&
      m.question.requestId === requestId)) return null;
    added = true;
    return [...messages, {
      seq: (messages.at(-1)?.seq ?? 0) + 1,
      role: "question",
      text: toolName,
      ts: new Date().toISOString(),
      question: {
        runId: event.runId,
        requestId,
        toolUseId,
        permission: turnGrant ? { toolName, input, scope: "turn" } : { toolName, input },
        questions: [],
        status: "pending",
      },
    }];
  });
  if (added) void notifyQuestion(key, toolName);
}

function onQuestion(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const data = event.data as {
    requestId?: string;
    toolUseId?: string | null;
    input?: {
      questions?: QuestionSpec[];
      extui?: { method?: string };
      ompAcpPermission?: { kinds?: Record<string, string> };
    };
    permission?: NonNullable<Message["question"]>["permission"];
  };
  const requestId = data.requestId?.trim();
  const permission = data.permission;
  if (!requestId) return;
  if (permission) {
    onToolPermission(event, key, deps, requestId, permission, data.toolUseId);
    return;
  }
  const rawQuestions = data.input?.questions;
  if (!Array.isArray(rawQuestions) || rawQuestions.length === 0) return;
  const ompPermission = data.input?.ompAcpPermission;
  const questions = localizeOmpPermissionQuestions(rawQuestions, ompPermission);
  const method = data.input?.extui?.method;
  // The CLI's free-form editor, opened by a multi-select submit: the picked
  // labels travel as its text, so it must not surface as another card.
  const editing = method === "editor" || method === "input" ? takeAskEditor(key, event.runId) : undefined;
  if (editing) {
    void ipc
      .answerQuestion(editing.runId, requestId, { [editing.base]: editing.text })
      .catch((error) => patchSession(deps.set, key, { error: errorText(error) }));
    return;
  }
  const spec = questions[0];
  if (!spec) return;
  const frame = parseAskFrame(spec.question, spec.options ?? []);
  // An rpc select frame carries no checkbox state: its question is multi-select
  // when the ask tool declared it so, or once the CLI reports a selection.
  const rpc = method === "select";
  // The CLI re-asks a multi-select question with a fresh request id after every
  // answer, so those frames resume the card the round already owns.
  const loop = askLoops.get(key);
  if (rpc && loop?.runId === event.runId && loop.base === frame.base) {
    if (loop.phase === "sent") {
      // It re-asked because the editor answer was lost: re-arm and re-send.
      loop.requestId = requestId;
      sendAskTerminator(loop, key, deps);
      return;
    }
    patchQuestionBySeq(deps.set, key, loop.seq, (question) => ({
      ...question,
      requestId,
      // Same shape as a fresh card: the CLI's runtime rows are not options.
      questions: rpc && questions.length === 1
        ? [{ ...spec, multiSelect: true, options: frame.options }]
        : questions,
      ...(question.status === "pending" ? {} : { status: "pending" as const }),
    }));
    return;
  }
  const multi = rpc
    ? frame.selectedCount !== null ||
      declaredMulti(deps.get().bySession[key]?.messages ?? [], frame)
    : spec.multiSelect === true;
  let rowSeq = -1;
  updateLiveMessages(deps, key, event, (messages) => {
    // A replayed frame (initialize re-arm) must not double-render the card.
    const dup = messages.some(
      (m) => m.role === "question" && m.question?.runId === event.runId && m.question.requestId === requestId,
    );
    if (dup) return null;
    rowSeq = (messages.at(-1)?.seq ?? 0) + 1;
    return [...messages, {
      seq: rowSeq,
      role: "question",
      text: spec.question ?? "",
      ts: new Date().toISOString(),
      question: {
        requestId,
        runId: event.runId,
        toolUseId: data.toolUseId ?? null,
        ...(ompPermission && { kind: "permission" as const }),
        // The CLI's runtime rows (free-form Other, done) are not the
        // question's options: the card answers through the round.
        questions: rpc && questions.length === 1
          ? [{ ...spec, multiSelect: multi, options: frame.options }]
          : questions,
        status: "pending",
      },
    }];
  });
  if (rowSeq > 0 && rpc && multi) {
    openAskLoop(key, { base: frame.base, seq: rowSeq, requestId, runId: event.runId });
  }
  if (rowSeq > 0) void notifyQuestion(key, spec.question || "");
}

/** Fold unflushed chunks before applying a live card update. Returning null
 * from the transform skips the card and keeps any drained rows live, so a
 * replay cannot drop buffered text or split the next delta into a new row. */
function updateLiveMessages(
  deps: EngineEventDeps,
  key: string,
  event: ChatEngineEvent,
  transform: (messages: Message[]) => Message[] | null,
  review?: PlanReview,
) {
  const pending = drainPending(key);
  deps.set((s) => {
    // A plan can arrive after done evicted the transcript. The card
    // alone cannot stand in for a fully loaded page on the next visit.
    const cur = s.bySession[key] ?? (event.kind === "plan_draft" || event.kind === "plan_review"
      ? { ...EMPTY_SESSION, historyEvicted: true }
      : EMPTY_SESSION);
    const base = applyPendingStream(cur, pending, s.models[event.engine]);
    const next = transform(settleLiveRows(base));
    if (!next && !pending) return s;
    return {
      bySession: { ...s.bySession, [key]: { ...cur, messages: next ?? base } },
      ...(next && review && {
        pendingPlanReviewsByKey: updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, [review], cur.planReviewResume),
      }),
    };
  });
}

const PLAN_STATUSES: readonly PlanReviewStatus[] = [
  "draft",
  "awaiting_review",
  "submitting",
  "approved",
  "changes_requested",
  "deferred",
  "cancelled",
  "expired",
  "superseded",
];

function onPlanDraft(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const data = (event.data ?? {}) as {
    planId?: unknown;
    text?: unknown;
    replace?: unknown;
  };
  const planId = typeof data.planId === "string" ? data.planId.trim() : "";
  const text = typeof data.text === "string" ? data.text : "";
  if (!planId) return;
  updateLiveMessages(deps, key, event, (messages) =>
    applyPlanDraft(messages, {
      planId,
      text,
      replace: data.replace === true,
      engine: event.engine,
      sessionId: event.sessionId,
      runId: event.runId,
      ts: event.ts ?? Date.now(),
    }),
  );
}

function onPlanReview(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  const record = event.data as PlanReview | null | undefined;
  // Fail closed on a malformed record: a card without identity/revision
  // could never be CAS-arbitrated, so it must not reach the timeline.
  if (
    !record ||
    typeof record.planId !== "string" ||
    !record.planId.trim() ||
    typeof record.revision !== "number" ||
    !PLAN_STATUSES.includes(record.status)
  ) {
    return;
  }
  const statusOf = () =>
    planRevisionStatus(deps.get().bySession[key]?.messages ?? [], record.planId, record.revision);
  const before = statusOf() ?? deps.get().pendingPlanReviewsByKey[key]?.find(
    (item) => item.planId === record.planId && item.revision === record.revision,
  )?.status;
  updateLiveMessages(deps, key, event, (messages) => applyPlanReview(messages, record), record);
  // Notify a revision once, when it first enters review (new, or upgraded
  // from its draft). A re-broadcast, a replay that moves a deferred or
  // submitting card back, or a stale frame the card rejected stays silent.
  const firstSight = before === undefined || before === "draft";
  if (firstSight && statusOf() === "awaiting_review") {
    void notifyPlanReview(key, record.title);
  }
}

function onPlanReviewSettled(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const data = (event.data ?? {}) as {
    planId?: unknown;
    revision?: unknown;
    status?: unknown;
  };
  const planId = typeof data.planId === "string" ? data.planId.trim() : "";
  const revision = typeof data.revision === "number" ? data.revision : -1;
  const status = data.status as PlanReviewStatus;
  if (!planId || revision < 0 || !PLAN_STATUSES.includes(status)) return;
  patchPlanReview(deps.set, key, planId, revision, (record) =>
    record.status === status ? record : { ...record, status }, true);
}

function onQuestionSettled(
  event: ChatEngineEvent,
  key: string,
  deps: EngineEventDeps,
) {
  const data = event.data as { requestId?: string; decision?: "allow" | "deny"; status?: "answered" | "dismissed" } | null;
  const requestId = data?.requestId?.trim();
  if (!requestId) return;
  patchQuestionByRequestId(deps.set, key, event.runId, requestId, (question) => {
    if (question.status !== "pending") return question;
    if (question.permission) {
      const { toolName, scope } = question.permission;
      return {
        ...question,
        status: data?.decision === "allow" ? "answered" :
          data?.decision === "deny" ? "dismissed" : "cancelled",
        permission: scope ? { toolName, scope } : { toolName },
      };
    }
    if (event.engine === "omp" && (data?.status === "answered" || data?.status === "dismissed")) {
      return { ...question, status: data.status };
    }
    return data?.decision ? question : { ...question, status: "cancelled" };
  });
  // A settled frame ends its round: whatever the CLI was waiting on is gone.
  const loop = askLoops.get(key);
  if (loop?.runId === event.runId && loop.requestId === requestId) askLoops.delete(key);
}

function onWarn(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  // Non-terminal notice (e.g. an upstream 429 the CLI is retrying): show the
  // banner, but the turn is still alive — streaming state, unflushed chunks,
  // and run routing all stay untouched. Cleared by onDone when the turn
  // recovers, overwritten by onError if it ends up failing.
  if (deps.get().bySession[key]?.deliveryUncertain) return;
  patchSession(deps.set, key, { error: localizedEngineError(event.data as string) });
}

/**
 * Live provider-retry progress (claude `system/api_retry`, codex
 * `Reconnecting... n/m`, omp `auto_retry_start`). Shown in the run status
 * line as "重试中 x/y" — deliberately NOT the error banner: the CLI is
 * backing off and will re-issue the request, so this is progress. An attempt
 * of 0 (or a retry-end event) clears it; so does the next content event.
 */
function onRetry(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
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
function clearRetry(key: string, deps: EngineEventDeps) {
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
function onCompaction(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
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

function onDone(event: ChatEngineEvent, key: string, deps: EngineEventDeps) {
  // `system/init` advertises the `/` picker's CLI commands, but a SessionStart
  // hook can announce the session before init arrives. Refresh once the turn
  // settles so a catalog fetched during the hook window is not cached for its
  // full TTL.
  if (event.engine === "claude") invalidateSlashCommandCatalog();
  clearRetry(key, deps);
  if (askLoops.get(key)?.runId === event.runId) askLoops.delete(key);
  if (deps.get().bySession[key]?.compaction) patchSession(deps.set, key, { compaction: null });
  const prev = deps.get().bySession[key] ?? EMPTY_SESSION;
  const { stopRejected, continuing } = terminalOwnership(event, key, prev);
  const data = event.data as { usage: unknown };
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
  // The run is over: drop its routing entry so the map cannot grow forever.
  runRouting.delete(event.runId);
  // A rejected Stop keeps the queue parked even when the turn itself finishes
  // normally. Keep that intent separate from `interrupted`, which is restored
  // before a terminal that raced the stop is replayed.
  const cancelled = prev.interrupted && !stopRejected;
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
  // stopped the session, the next message is theirs to send. A rejected Stop
  // is a normal completion, but its queue stays parked as well.
  if (!cancelled) {
    const finalMessages = deps.get().bySession[key]?.messages ?? [];
    // A card this turn ended on (question, plan review, trailing grant) may
    // have raised its own notice already; notifyTurnComplete skips the second.
    const start = prev.streaming ? turnStartIndex(finalMessages, prev.observedTurn) : finalMessages.length;
    void notifyTurnComplete(key, turnReplyText(finalMessages, start), turnAwaitsUser(finalMessages, start));
    if (!continuing && !prev.queuePaused && !prev.deliveryUncertain && !stopRejected) deps.drainQueue(key);
    // Claude's result line and OMP ACP's prompt result report the turn's
    // summed usage (every request of the turn added up), and OMP's ACP
    // `usage_update` only carries total `used`/`size` without the per-bucket
    // breakdown — so re-read the latest per-message snapshot from the session
    // file once the engine has settled it (preserving `model_context_window`
    // via `mergeUsage`). /compact turns need the same re-read on every engine.
    const lastUser = [...prev.messages].reverse().find((m) => m.role === "user");
    const compactTurn = Boolean(lastUser?.text.trim().startsWith("/compact"));
    if (event.engine === "claude" || event.engine === "omp" || compactTurn) {
      setTimeout(() => {
        deps.refreshSessionUsage?.(key)?.catch(() => {});
      }, 400);
    }
  }
  deps.refreshSubagentStatus?.(key);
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

// Retain terminal run identities after routing is removed. A delayed retry
// can otherwise fall back to sessionId and masquerade as a new observed run.
// Bound this history; real new turns always carry a fresh runId.
// Exported like runRouting so tests can reset it — reusing one runId across
// tests would otherwise leak the previous test's terminal state.
export { settledRuns };
const MAX_SETTLED_RUNS = 256;

export function recordTerminal(runId: string, kind: "done" | "error", recovered = false) {
  settledRuns.set(runId, { kind, owner: runOwner(runId), ...(recovered && { recovered }) });
  if (settledRuns.size > MAX_SETTLED_RUNS) {
    settledRuns.delete(settledRuns.keys().next().value!);
  }
}

export type StopAttempt = { owner: SendOwner; runId: string; events: ChatEngineEvent[] };
export const interruptingRunTerminals = new Map<string, StopAttempt>();
export const rejectedStopRuns = new Map<string, SendOwner>();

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
    const isAgentStatus = data?.role === AGENT_STATUS_ROLE;
    if (toolBatch && (
      !isTool ||
      event.runId !== toolBatch.event.runId ||
      event.engine !== toolBatch.event.engine ||
      event.sessionId !== toolBatch.event.sessionId
    )) {
      flushTools();
    }
    // Plans outlive their run's terminal event: expire_parked_plans settles
    // parked approvals after done/error at teardown (either order for a
    // kill), so plan events must reach the switch even then.
    const isPlanEvent =
      event.kind === "plan_draft" ||
      event.kind === "plan_review" ||
      event.kind === "plan_review_settled";
    const isCardSettlement =
      event.kind === "question_settled" || event.kind === "plan_review_settled";
    const startsReply = event.kind === "launch" || event.kind === "session" || event.kind === "delta" ||
      event.kind === "thinking" || (event.kind === "message" && !isAgentStatus);
    // Keep the entire ordered stream until Stop is decided. Already-issued
    // approval cards can settle independently of the process lifetime.
    const stopping = interruptingRunTerminals.get(event.runId);
    if (stopping && stopping.owner === runOwner(event.runId) && !isPlanEvent &&
        (!isCardSettlement || stopping.events.some(e => e.kind === "question"))) {
      if ([...candidateOwners(event)].some(owner => owner !== stopping.owner)) {
        bufferEarlyEvent(event, startsReply && stopping.events.some(e => e.kind === "done" || e.kind === "error"));
      } else stopping.events.push(event);
      continue;
    }
    // A resumption or card settlement must never overtake its buffered
    // done/question. Replay removes the buffer before dispatching the batch.
    const early = bufferedEarlyEvents.get(event.runId);
    if (early) {
      bufferEarlyEvent(event);
      if (event.sessionId && !waitingForAck(early)) {
        replayBufferedEngineEvents(event.runId, deps);
      }
      continue;
    }
    if (event.kind === "turn_resumed") {
      reopenSettledRun(event, deps);
      continue;
    }
    const terminal = settledRuns.get(event.runId);
    const settled = terminal?.kind;
    // A previously settled legacy id can be offered again. Defer a new
    // prefix until the ACK decides, without reviving a trailing diagnostic.
    if (settled && !runRouting.has(event.runId) && pendingRuns.size && startsReply &&
        !candidateOwners(event).next().done) {
      bufferEarlyEvent(event);
      continue;
    }
    // EOF stderr/failure can follow Done, and the turn's final usage report
    // can trail either terminal event. Keep those, but never adopt the run
    // again or drain its queue a second time.
    if (
      settled &&
      !(
        event.kind === "usage" ||
        isAgentStatus ||
        isCardSettlement ||
        (settled === "done" &&
          (event.kind === "warn" ||
            event.kind === "error" ||
            // A next_turn review can arrive after its plan turn's done.
            event.kind === "plan_draft" ||
            event.kind === "plan_review"))
      )
    )
      continue;
    if (!settled && !isCardSettlement && awaitingOwner(event) &&
        !(event.sessionId && deps.get().bySession[
          sessionKey(event.engine, event.sessionId, "")
        ]?.settledRunIds?.includes(event.runId))) {
      bufferEarlyEvent(event);
      continue;
    }
    const state = deps.get();
    let key = runRouting.get(event.runId) ?? terminal?.evictedKey ?? Object.keys(state.bySession).find(
      (candidate) => state.bySession[candidate]?.settledRunIds?.includes(event.runId),
    );
    if (key) touchRun(event.runId);
    if (!key && event.sessionId) {
      key = sessionKey(event.engine, event.sessionId, "");
    }
    if (!key) {
      if ([...pendingRuns.values()].some((lifecycle) => lifecycle.engine === event.engine)) {
        bufferEarlyEvent(event);
      }
      continue;
    }
    // An open refresh check for this session must not trust its answer now.
    noteSessionActivity(key);
    if (isPlanEvent && state.archivedSessionKeys?.[key]) continue;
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
      continue;
    }
    if (!settled && (event.kind === "done" || event.kind === "error")) {
      recordTerminal(event.runId, event.kind);
      const recorded = settledRuns.get(event.runId)!;
      if (event.sessionId) recorded.sessionId = event.sessionId;
      if (event.kind === "error" && typeof event.data === "string") recorded.error = event.data;
      if (runRouting.has(event.runId) && ownsComputerUse(state.bySession[key], event.runId)) {
        releaseComputerUseIfIdle(state, event.runId);
      }
    }
    if (isAgentStatus) {
      // Telemetry updates the lane without adopting the run or settling
      // the assistant text that may still be streaming.
      deps.set((s) => {
        const session = s.bySession[key];
        if (!session) return {};
        const seq = (session.messages.at(-1)?.seq ?? 0) + 1;
        const report: Message = {
          seq, role: AGENT_STATUS_ROLE, text: "", result: data.result, receiptOrder: event.receiptOrder, ts: new Date().toISOString(),
        };
        return {
          bySession: { ...s.bySession, [key]: { ...session, messages: [...session.messages, report] } },
        };
      });
      continue;
    }
    if (!isPlanEvent && !isCardSettlement &&
      (settled || state.bySession[key]?.settledRunIds?.includes(event.runId))) {
      // A usage report trailing the terminal event carries the turn's final
      // occupancy. Re-read it from the transcript instead of patching the
      // settled state — the file can lag the event, and refreshSessionUsage
      // retries briefly for exactly that.
      if (!state.bySession[key]) continue;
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
      continue;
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

    switch (event.kind) {
      case "delta":
        onDelta(event, key, deps);
        break;
      case "thinking":
        onThinking(event, key, deps);
        break;
      case "message":
        if (isTool && data) {
          if (retryingKeys.has(key)) clearRetry(key, deps);
          toolBatch ??= { event, key, tools: [] };
          toolBatch.tools.push({ ...data, receiptOrder: event.receiptOrder, patch: data.patch === true });
        } else {
          onMessage(event, key, deps);
        }
        break;
      case "session":
        onSession(event, key, deps);
        break;
      case "usage":
        onUsage(event, key, deps);
        break;
      case "error":
        if (settled === "done") onWarn(event, key, deps);
        else onError(event, key, deps);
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
      case "permission_denied":
        onPermissionDenied(event, key, deps);
        break;
      case "question":
        onQuestion(event, key, deps);
        break;
      case "question_settled":
        onQuestionSettled(event, key, deps);
        break;
      case "plan_draft":
        onPlanDraft(event, key, deps);
        break;
      case "plan_review":
        onPlanReview(event, key, deps);
        break;
      case "plan_review_settled":
        onPlanReviewSettled(event, key, deps);
        break;
      case "done":
        onDone(event, key, deps);
        break;
      case "model": {
        const reported = typeof event.data === "string" ? event.data.trim() : "";
        if (reported) applyModelDisplay(reported, key, deps);
        break;
      }
      case "effort": {
        const reported = typeof event.data === "string" ? event.data.trim() : "";
        if (reported) applyEffortDisplay(reported, key, deps);
        break;
      }
      case "launch":
        onLaunch(event, key, deps);
        break;
      case "served":
        onServed(event, key, deps);
        break;
    }
  }
  flushTools();
}
