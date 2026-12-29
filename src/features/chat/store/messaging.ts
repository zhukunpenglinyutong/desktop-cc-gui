import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { getSelectedBot } from "@/features/bots/selected-bot";
import i18n from "@/lib/i18n";
import { resolveAttachmentKey } from "./attachments";
import { sameTab, sessionKey, type ActiveSession } from "./persistence";
import {
  EMPTY_SESSION,
  applyPendingStream,
  cancelPendingQuestions,
  drainPending,
  cancelRefreshCheck,
  routedRunsFor,
  stoppingRuns,
  patchSession,
  rememberSettledRun,
  runRouting,
  setSessionFlag,
  settleLiveRows,
  untrackRun,
} from "./stream";
import { appendSteer, steerTarget } from "./codex-steering";
import { ASK_OTHER_OPTION, askLoops, beginAskSubmit, revertAskSubmit } from "./ask-loop";
import { ownsComputerUse, releaseComputerUseIfIdle } from "./computer-use";
import { patchPlanReview, planReviewsIn, updatePendingPlanReviews } from "./plan-review";
import type { ChatStore } from "./types";
import type { LoadHistoryPage, StoreGet, StoreSet, StoreSubscribe } from "./context";
import type { EngineEventDeps } from "./engine-events";
import { sendPrompt as launchPrompt, type SendContext, type SendPrompt } from "./message-send";
import { createDrainQueue, createQueueActions, createQueueState, type QueueSource, keyOfTarget } from "./message-queue-actions";
import { createCompactContext, createRefreshSessionUsage } from "./message-compaction";
import * as engineEvents from "./engine-events";
import {
  finishRunLifecycle,
  handleEngineEvents,
  interruptingRunTerminals,
  type ChatEngineEvent,
  dropRunUsage,
  patchGrantBySeq,
  patchQuestionByRequestId,
  upsertSessionMetaInto,
} from "./engine-events";

/**
 * Messaging: sending prompts (optimistic turn, native-id adoption, queue
 * drain), the message queue, interrupt, grant/question replies, compaction,
 * and the post-turn usage refresh. drainQueue and markUnseenIfBackground are
 * returned alongside the actions — init wires them into engine-event handling.
 */

export interface MessagingDeps {
  set: StoreSet;
  get: StoreGet;
  loadHistoryPage: LoadHistoryPage;
  subscribe: StoreSubscribe;
  queuePermissions?: (tab: ActiveSession, permission: ChatStore["permission"]) => {
    visible: ChatStore["permission"];
    saved: ChatStore["permission"];
  };
}

/** The one answer value a question card sends. A multi-select pick arrives as
 * labels and travels as the text the CLI's free-form editor would have given. */
function answerText(answers: Record<string, string | string[]>): string {
  const value = Object.values(answers)[0];
  return Array.isArray(value) ? value.join(", ") : value ?? "";
}

function createReplyActions({ get, set }: MessagingDeps): Pick<
  ChatStore, "respondToGrant" | "respondToToolPermission" | "respondToQuestion"
> {
  return {
    respondToGrant: async (key, seq, accept) => {
      const message = get().bySession[key]?.messages.find((m) => m.grant && (m.actionSeq ?? m.seq) === seq);
      if (!message || message.role !== "grant" || message.grant?.status !== "pending") {
        return;
      }
      if (!accept) {
        patchGrantBySeq(set, key, seq, () => ({ status: "declined" }));
        return;
      }
      const path = message.path;
      if (!path) return;
      try {
        await ipc.grantRoot(path);
        patchGrantBySeq(set, key, seq, (grant) => ({
          ...grant,
          status: "granted",
        }));
      } catch (error) {
        patchSession(set, key, { error: errorText(error) });
      }
    },

    respondToToolPermission: async (key, runId, requestId, allow) => {
      const pending = () => get().bySession[key]?.messages.some(({ question }) =>
        question?.permission && question.runId === runId &&
        question.requestId === requestId && question.status === "pending",
      );
      if (!pending()) return;
      // Only the host's settlement confirms a decision, including replies
      // from another window and timeouts while this client was submitting.
      try {
        await ipc.answerQuestion(runId, requestId, allow === true ? { decision: "allow" } : null);
      } catch (error) {
        if (pending()) patchSession(set, key, { error: errorText(error) });
      }
    },

    respondToQuestion: async (key, seq, answers) => {
      const message = get().bySession[key]?.messages.find((m) => m.question && (m.actionSeq ?? m.seq) === seq);
      const question = message?.question;
      if (
        !message ||
        message.role !== "question" ||
        !question ||
        question.permission ||
        question.status !== "pending"
      ) {
        return;
      }
      // A multi-select round is answered through the CLI's free-form row, whose
      // editor then carries the picked labels: replying to the select frame with
      // a label only toggles the CLI's own set and re-asks the same question.
      const loop = answers
        ? beginAskSubmit(key, seq, answerText(answers))
        : undefined;
      try {
        await ipc.answerQuestion(
          question.runId,
          question.requestId,
          loop ? { [loop.base]: ASK_OTHER_OPTION } : answers,
        );
        patchQuestionByRequestId(set, key, question.runId, question.requestId, (cur) => ({
          ...cur,
          status: answers ? ("answered" as const) : ("dismissed" as const),
          ...(answers ? { answers } : {}),
        }));
        // Skipping abandons the round: the CLI settles it as cancelled.
        if (!answers) askLoops.delete(key);
      } catch (error) {
        // The answer never reached the process (the run is gone): surface it;
        // a later question_settled event resolves the still-pending card.
        if (loop) revertAskSubmit(key, seq);
        patchSession(set, key, { error: errorText(error) });
      }
    },
  };
}

function createPlanReviewActions({ get, set }: MessagingDeps): Pick<
  ChatStore, "respondToPlanReview" | "resumePlanReview"
> {
  return {
    respondToPlanReview: async (key, planId, expectedRevision, decision, feedback) => {
      const row = (get().bySession[key]?.messages ?? []).find(
        (m) =>
          m.planReview?.planId === planId &&
          m.planReview?.revision === expectedRevision,
      );
      const record = row?.planReview;
      // Only an open revision can be decided; anything else (already
      // submitted, settled, unknown) is a stale click the backend CAS would
      // reject anyway.
      if (
        !record ||
        (record.status !== "awaiting_review" && record.status !== "deferred")
      ) {
        return { kind: "error", error: i18n.t("chat.planReviewNotPending") };
      }
      const text = feedback?.trim() || undefined;
      if (decision === "request_changes" && !text) {
        return { kind: "error", error: i18n.t("chat.planReviewFeedbackRequired") };
      }
      if (decision !== "defer" && !record.complete) {
        return { kind: "error", error: i18n.t("chat.planReviewIncomplete") };
      }
      const revertTo = record.status;
      patchPlanReview(set, key, planId, expectedRevision, (cur) => ({
        ...cur,
        status: "submitting",
      }));
      try {
        const outcome = await ipc.respondPlanReview(
          planId,
          expectedRevision,
          decision,
          text,
        );
        // Applied or conflict, the returned record is the backend's truth:
        // a conflict replaces the card with the current state instead of
        // pretending the submit landed.
        patchPlanReview(set, key, planId, expectedRevision, () => outcome.review, true);
        return outcome.outcome === "applied"
          ? { kind: "applied", record: outcome.review }
          : { kind: "conflict", record: outcome.review };
      } catch (error) {
        // Never fake success: the card returns to its pre-submit status so
        // the user can retry (or the next settled event resolves it).
        patchPlanReview(set, key, planId, expectedRevision, (cur) =>
          cur.status === "submitting" ? { ...cur, status: revertTo } : cur,
        );
        return { kind: "error", error: errorText(error) };
      }
    },

    resumePlanReview: (key, resume) => {
      set((s) => {
        const cur = s.bySession[key];
        if (!cur || cur.planReviewResume === resume) return {};
        return {
          bySession: { ...s.bySession, [key]: { ...cur, planReviewResume: resume } },
          pendingPlanReviewsByKey: updatePendingPlanReviews(s.pendingPlanReviewsByKey, key, planReviewsIn(cur.messages), resume),
        };
      });
    },
  };
}

type InterruptContext = Pick<SendContext, "get" | "set" | "pendingSends" | "replayDeps">;

function settleInterruptedSession(set: StoreSet, key: string) {
  // Settle locally FIRST: the killed run's done event can arrive while
  // the kill IPCs below are still in flight, and onDone drains the queue
  // whenever interrupted is still false — that would fire the next
  // queued message right after the user pressed stop.
  const pending = drainPending(key);
  set((s) => {
    const cur = s.bySession[key] ?? EMPTY_SESSION;
    const messages = settleLiveRows(applyPendingStream(cur, pending));
    return {
      bySession: {
        ...s.bySession,
        [key]: {
          ...cur,
          messages: cancelPendingQuestions(messages),
          streaming: false,
          interrupted: true,
          turnStartedAt: null,
          retry: null,
          compaction: null,
        },
      },
      streamingByKey: setSessionFlag(s.streamingByKey, key, false),
      retryingByKey: setSessionFlag(s.retryingByKey, key, false),
    };
  });
}

function settleInterruptedRun({ get, set }: InterruptContext, key: string, runId: string) {
  finishRunLifecycle(runId, "cancelled");
  const session = get().bySession[key];
  if (session) patchSession(set, key, { settledRunIds: rememberSettledRun(session, runId) });
  runRouting.delete(runId);
  untrackRun(runId);
  dropRunUsage(runId);
}

async function interruptOwnedRun(context: InterruptContext, runId: string) {
  const { set, get, pendingSends, replayDeps } = context;
  const originalKey = runRouting.get(runId);
  if (!originalKey) return;
  if (stoppingRuns.has(runId) || interruptingRunTerminals.has(runId)) throw new Error("run_stop_pending");
  cancelRefreshCheck(originalKey);
  const terminals: ChatEngineEvent[] = [];
  interruptingRunTerminals.set(runId, terminals);
  try {
    // Esc can arrive before spawn, even after an early session adoption.
    // Remember it by launch ID. sendPrompt retries with the acknowledged
    // ID if this first interrupt reaches the host before registration.
    const launching = ownsComputerUse(get().bySession[originalKey], runId)
      ? [...pendingSends.values()].find(send => send.runId === runId)
      : undefined;
    if (launching) {
      launching.cancelled = true;
      void ipc.interruptSession(runId).catch(() => false);
    } else {
      let stopped: boolean;
      try {
        stopped = await ipc.interruptSession(runId);
      } catch (error) {
        if (!terminals.length) throw error;
        stopped = false;
      }
      if (!stopped && !terminals.length) throw new Error("run_stop_failed");
    }
    const key = runRouting.get(runId);
    if (!key) return;
    const pending = pendingSends.get(key);
    const computerUse = ownsComputerUse(get().bySession[key], runId);
    if (pending?.runId === runId) pending.cancelled = true;
    const shared = (pending && pending.runId !== runId)
      || [...runRouting].some(([other, route]) => other !== runId && route === key);
    if (!shared) settleInterruptedSession(set, key);
    else {
      const messages = get().bySession[key]?.messages;
      if (messages) patchSession(set, key, { messages: cancelPendingQuestions(messages, [runId]) });
    }
    settleInterruptedRun(context, key, runId);
    if (computerUse) releaseComputerUseIfIdle(get());
    if (!shared) void get().refreshSessionUsage(key);
  } finally {
    interruptingRunTerminals.delete(runId);
    if (terminals.length) handleEngineEvents(terminals, replayDeps);
  }
}

export function createMessagingActions(
  deps: MessagingDeps,
): Pick<
  ChatStore,
  | "send"
  | "respondToGrant"
  | "respondToToolPermission"
  | "respondToPlanReview"
  | "resumePlanReview"
  | "respondToQuestion"
  | "resendLastUser"
  | "trySteer"
  | "queueMessage"
  | "removeQueued"
  | "moveQueued"
  | "clearQueue"
  | "sendQueuedNow"
  | "interrupt"
  | "compactContext"
  | "refreshSessionUsage"
> & {
  onQueueSelection: (state: ChatStore, previous: ChatStore) => void;
  /** After a turn ends, send the oldest queued message for that session. */
  drainQueue: (key: string) => void;
  cancelPreparing: (matches: (tab: ActiveSession) => boolean) => void;
  onPermissionTransition: (tab: ActiveSession | null, permission: string) => void;
  /** Flag a finished background session for the sidebar's unseen dot. */
  markUnseenIfBackground: (key: string) => void;
} {
  const { set, get } = deps;
  // 授权只属于本地这条用户消息，历史记录和别的客户端不能赋予重发权限。
  const computerUseRows = new WeakSet<object>();
  // A replacement can reset the shared interrupted flag. Track cancellation per send.
  const resolvingBots = new Set<string>();
  const queues = createQueueState(deps);
  const { launches, checkingQueue, preparing, origins, stops, sourceTab, pauseQueue, pendingStop } = queues;
  const pendingSends: SendContext["pendingSends"] = new Map();
  const sendPrompt: SendPrompt = (...args) => launchPrompt(runtime, ...args);
  const drainQueue = createDrainQueue(deps, sendPrompt, queues);
  const replayDeps: EngineEventDeps = {
    set, get, drainQueue, markUnseenIfBackground,
    upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
    refreshSessionUsage: (sessionKey) => get().refreshSessionUsage(sessionKey),
  };
  const runtime: SendContext = {
    get, set, queues, pendingSends, replayDeps, computerUseRows, events: engineEvents, drainQueue,
  };
  /** Stop only the runs that owned this conversation when the user requested it. */
  async function interruptByKey(key: string, replacing = false) {
    cancelRefreshCheck(key);
    preparing.delete(key);
    checkingQueue.delete(key);
    // An in-flight send is awaiting plugin beforeTurn hooks: mark it cancelled
    // so its late launch does not start a run the user already stopped.
    const pendingSend = pendingSends.get(key);
    if (pendingSend && !runRouting.has(pendingSend.runId)) {
      pendingSend.cancelled = true;
      pendingSends.delete(key);
      if (pendingSend.restoreUnsent) {
        pendingSend.release?.();
        pendingSend.restoreUnsent();
        set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, key, false) }));
        patchSession(set, key, { streaming: false, interrupted: true, compaction: null });
        return true;
      }
    }
    // 停止范围在等待 IPC 前固定，后发轮次不在这次请求内。
    const deadRunIds: string[] = [];
    const terminals = new Map<string, ChatEngineEvent[]>();
    for (const [runId, routed] of runRouting) {
      if (routed !== key || stoppingRuns.has(runId)) continue;
      deadRunIds.push(runId);
      if (!replacing) stoppingRuns.add(runId);
      else if (!interruptingRunTerminals.has(runId)) {
        // An old done may arrive before the stop reply. It confirms that run
        // ended, but must not settle a newer turn sharing the same session.
        const events: ChatEngineEvent[] = [];
        terminals.set(runId, events);
        interruptingRunTerminals.set(runId, events);
      }
    }
    const computerUse = deadRunIds.some(id => ownsComputerUse(get().bySession[key], id));
    if (replacing) patchSession(set, key, { interrupted: true });
    else settleInterruptedSession(set, key);
    // Codex run IDs target a single request, even in a shared session.
    const sessionId = key.includes("/") ? key.slice(key.indexOf("/") + 1) : "";
    const bySession = sessionId && !key.startsWith("new:") && (!deadRunIds.length || !key.startsWith("codex/")) &&
      !(pendingSend && !deadRunIds.length)
      ? await ipc.interruptSession(sessionId).catch(() => false) : false;
    const results = await Promise.all(
      deadRunIds.map((runId) => ipc.interruptSession(runId).catch(() => false)),
    );
    for (const id of terminals.keys()) interruptingRunTerminals.delete(id);
    const ended = (index: number) => results[index] || terminals.get(deadRunIds[index])?.length ||
      !runRouting.has(deadRunIds[index]) || (bySession && deadRunIds.length === 1);
    const confirmed = deadRunIds.length ? deadRunIds.every((_, index) => ended(index)) : Boolean(bySession || pendingSend);
    // A first turn can acquire a native session id while the stop is in flight.
    // Only settle the runs captured above, even if a newer turn shares their key.
    const completed = new Set<string>();
    deadRunIds.forEach((id, index) => {
      if (!replacing) stoppingRuns.delete(id);
      if (replacing && !ended(index)) return;
      for (const [pendingKey, send] of pendingSends) {
        if (send.runId !== id) continue;
        send.cancelled = true;
        pendingSends.delete(pendingKey);
      }
      const owner = runRouting.get(id);
      if (owner) {
        completed.add(owner);
        settleInterruptedRun(runtime, owner, id);
      }
    });
    if (confirmed && !completed.size) completed.add(key);
    for (const owner of completed) {
      const current = get().bySession[owner];
      if (replacing && current?.interrupted && current.streaming && !routedRunsFor(owner).length) {
        settleInterruptedSession(set, owner);
      }
      if (current && !get().bySession[owner]?.streaming) void get().refreshSessionUsage(owner);
    }
    if (confirmed && computerUse) releaseComputerUseIfIdle(get());
    return confirmed;
  }

  async function stopTurn(key: string, confirm: boolean, source?: QueueSource) {
    const since = get().composerAttachmentMoves?.seq ?? 0;
    const request = {
      currentKey: () => resolveAttachmentKey(get().composerAttachmentMoves, key, since),
      source, valid: true,
    };
    stops.add(request);
    try {
      const stopped = await interruptByKey(key, confirm);
      const owner = request.currentKey();
      if (!owner) return null;
      const current = get().bySession[owner];
      if (confirm && !stopped && current?.interrupted && current.streaming) {
        patchSession(set, owner, { error: i18n.t("chat.queueStopFailed") });
      }
      return stopped && request.valid ? owner : null;
    } finally {
      stops.delete(request);
    }
  }

  /** Flag a finished background session as unseen so the sidebar shows the
   * green dot until the user opens it; the watched active tab never flags. */
  function markUnseenIfBackground(key: string) {
    const active = get().active;
    const activeKey = active
      ? sessionKey(active.engine, active.sessionId, active.workspacePath)
      : null;
    if (key === activeKey) return;
    set((s) => (s.unseen[key] ? {} : { unseen: { ...s.unseen, [key]: true } }));
  }

  return {
    trySteer: (text, images, tab) => {
      const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
      const target = steerTarget(get(), key, tab, text);
      if (!target || (!text.trim() && !images.length)) return false;
      const source = { engine: tab.engine, workspacePath: tab.workspacePath, permission: target.permission };
      const current = sourceTab(key, source);
      if (!current || (current !== tab && !steerTarget(get(), key, current, text))) return false;
      const row = appendSteer({
        set, get, key, target, drainQueue,
        canRestoreDraft: () => !!sourceTab(key) && !!sourceTab(key, source),
      }, text, images);
      origins.set(row, source);
      return true;
    },

    drainQueue,
    cancelPreparing(matches) {
      for (const launch of launches) {
        if (!matches(launch.target)) continue;
        launch.discarded = true;
        const key = keyOfTarget(launch.target, null);
        checkingQueue.delete(key);
        preparing.delete(key);
        launch.cancel?.();
        launches.delete(launch);
      }
    },
    onPermissionTransition(tab, permission) {
      if (!tab) {
        for (const launch of launches) {
          if (launch.target.engine === "codex" && launch.target.sessionId) launch.revoked = true;
        }
        return;
      }
      const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
      if (permission !== "bypass") {
        for (const launch of launches) {
          if (sameTab(launch.target, tab.engine, tab.sessionId, tab.workspacePath)) launch.revoked = true;
        }
      }
      pauseQueue(key, source => source.workspacePath === tab.workspacePath && source.permission !== permission);
    },
    markUnseenIfBackground,

    onQueueSelection(state, previous) {
      if (state.permission === previous.permission && state.openTabs === previous.openTabs &&
          state.engines === previous.engines && state.providers === previous.providers) return;
      // Changing back must not re-authorize a waiting or edited message.
      for (const launch of launches) {
        const { engine, sessionId, workspacePath } = launch.target;
        if (engine !== "codex") continue;
        const current = state.openTabs.find(t => sameTab(t, engine, sessionId, workspacePath));
        if (current && queues.origin(current).permission !== "bypass") launch.revoked = true;
      }
      const keys = new Set(checkingQueue.keys());
      for (const stop of stops) {
        const key = stop.currentKey();
        if (key && stop.source) keys.add(key);
      }
      for (const tab of state.openTabs) {
        const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
        if (state.bySession[key]?.queue.length) keys.add(key);
      }
      for (const key of keys) pauseQueue(key, source => !sourceTab(key, source));
    },

    send: async (prompt, images, options, target) => {
      // Automatic continuation belongs to the pane that requested compaction.
      if (options?.canResume) return target ? sendPrompt(target, prompt, images, options) : false;
      const session = target === undefined ? get().active : target;
      if (!session) return false;
      const key = keyOfTarget(session, null);
      const current = get().bySession[key];
      const fromComposer = !options?.onStarted && !options?.nativeCompact;
      // The first turn is not streaming yet while its agent prompt loads.
      // Later submissions wait for that turn without starting another lookup.
      if (fromComposer && resolvingBots.has(key) && !current?.streaming) {
        get().queueMessage(prompt, images, options, session);
        return true;
      }
      if (current?.queue.length && fromComposer) {
        // A failed delivery stays paused until the user chooses how to retry.
        if (current.deliveryUncertain || (!current.interrupted && !current.queue[0].manualOnly &&
            !current.retryComposer && !current.codexProviderConflict)) {
          get().queueMessage(prompt, images, options, session);
          if (!current.deliveryUncertain) void drainQueue(key);
          return true;
        }
      }
      const bot = fromComposer && !prompt.startsWith("/") && getSelectedBot(session.workspacePath, session.sessionId);
      if (!bot || bot.block || current?.streaming) return sendPrompt(session, prompt, images, options);
      resolvingBots.add(key);
      try {
        return await sendPrompt(session, prompt, images, options);
      } finally {
        resolvingBots.delete(key);
      }
    },

    ...createReplyActions(deps),
    ...createPlanReviewActions(deps),
    ...createQueueActions(deps, queues, drainQueue, stopTurn),

    resendLastUser: async (key) => {
      const s = get();
      if (s.streamingByKey[key]) return false; // a turn is already running
      const messages = s.bySession[key]?.messages ?? [];
      const lastUser = [...messages].reverse().find((m) => m.role === "user");
      if (!lastUser) return false;
      const source = origins.get(lastUser);
      const tab = sourceTab(key, source) ?? (!source && s.active && keyOfTarget(null, s.active) === key &&
        !s.openTabs.length ? s.active : undefined);
      if (!tab) {
        patchSession(set, key, { error: i18n.t("chat.queuePaused") });
        return false;
      }
      return sendPrompt(tab, lastUser.text, lastUser.images ?? [], {
        computerUse: computerUseRows.has(lastUser),
      });
    },

    interrupt: async (target, runId) => {
      if (runId !== undefined) {
        const owner = runRouting.get(runId);
        const request = owner && pendingStop(owner);
        if (owner && request) {
          request.valid = false;
          if (await ipc.interruptSession(runId) && runRouting.get(runId) === owner) {
            settleInterruptedSession(set, owner);
            settleInterruptedRun(runtime, owner, runId);
            releaseComputerUseIfIdle(get());
          }
          return;
        }
        return interruptOwnedRun(runtime, runId);
      }
      const key = keyOfTarget(target === undefined ? get().active : target, null);
      if (!key) return;
      const pending = pendingStop(key);
      if (pending) {
        // A second Stop cancels the replacement requested by Send Now.
        pending.valid = false;
        return;
      }
      const session = get().bySession[key];
      const confirm = !!session?.streaming && (routedRunsFor(key).length > 0 || !pendingSends.has(key));
      await stopTurn(key, confirm);
    },

    compactContext: createCompactContext(deps, sendPrompt),
    refreshSessionUsage: createRefreshSessionUsage(deps),
  };
}
