import { ipc, type Message } from "@/lib/ipc";
import { extractPasteMentions } from "../prompt-history";
import { hasAgentBlock } from "../components/agent-block";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { sessionKey } from "./persistence";
import {
  EMPTY_SESSION,
  applyPendingStream,
  cancelPendingQuestions,
  drainPending,
  deliveryPending,
  cancelRefreshCheck,
  stoppingRuns,
  patchSession,
  rememberSettledRun,
  runRouting,
  setSessionFlag,
  settleLiveRows,
  untrackRun,
} from "./stream";
import { ASK_OTHER_OPTION, askLoops, beginAskSubmit, revertAskSubmit } from "./ask-loop";
import { ownsComputerUse, releaseComputerUseIfIdle } from "./computer-use";
import { patchPlanReview, planReviewsIn, updatePendingPlanReviews } from "./plan-review";
import type { ChatStore } from "./types";
import type { LoadHistoryPage, StoreGet, StoreSet, StoreSubscribe } from "./context";
import type { EngineEventDeps } from "./engine-events";
import { sendPrompt as launchPrompt, type RetryEntry, type SendContext, type SendPrompt } from "./message-send";
import { createDrainQueue, createQueueActions, keyOfTarget } from "./message-queue-actions";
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
          ...(cur.deliveryRunId && { deliveryRunId: undefined, deliveryUncertain: false, error: null }),
          turnStartedAt: null,
          retry: null,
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

/** 按会话 key 中断：公共 `interrupt(target)` 与队列「立即发送」共用。
 *  key 而不是会话对象，是因为后台会话的排队项只有 key。 */
async function interruptByKey(context: InterruptContext, key: string) {
  const { set, get, pendingSends } = context;
  cancelRefreshCheck(key);
  // An in-flight send is awaiting plugin beforeTurn hooks: mark it cancelled
  // so its late launch does not start a run the user already stopped.
  const pendingSend = pendingSends.get(key);
  if (pendingSend) {
    pendingSend.cancelled = true;
    pendingSends.delete(key);
  }
  // 停止范围在等待 IPC 前固定，后发轮次不在这次请求内。
  const deadRunIds: string[] = [];
  for (const [runId, routed] of runRouting) {
    if (routed !== key || stoppingRuns.has(runId)) continue;
    deadRunIds.push(runId);
    stoppingRuns.add(runId);
  }
  const computerUse = deadRunIds.some(id => ownsComputerUse(get().bySession[key], id));
  settleInterruptedSession(set, key);
  // Registry is keyed by native session id once known; before that the
  // run id routes. Try both.
  const sessionId = key.includes("/") ? key.slice(key.indexOf("/") + 1) : "";
  if (sessionId && !key.startsWith("new:"))
    await ipc.interruptSession(sessionId).catch(() => false);
  // Independent kills, one IPC call per routed run — fired together.
  await Promise.all(
    deadRunIds.map((runId) => ipc.interruptSession(runId).catch(() => false)),
  );
  // The runs are dead: drop their routing and usage entries so the maps
  // cannot grow forever. (A late done event would also remove them.)
  for (const runId of deadRunIds) {
    // Plugins observing this turn must receive its cancelled terminal state;
    // without it a registered lifecycle never settles.
    stoppingRuns.delete(runId);
    settleInterruptedRun(context, key, runId);
  }
  if (computerUse) releaseComputerUseIfIdle(get());
  // Refresh without holding Stop: the read can take three loads with
  // backoff, and Stop must complete immediately (every other caller
  // fires and forgets).
  void get().refreshSessionUsage(key);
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
  | "queueMessage"
  | "removeQueued"
  | "moveQueued"
  | "clearQueue"
  | "sendQueuedNow"
  | "interrupt"
  | "compactContext"
  | "refreshSessionUsage"
> & {
  /** After a turn ends, send the oldest queued message for that session. */
  drainQueue: (key: string) => void;
  /** Flag a finished background session for the sidebar's unseen dot. */
  markUnseenIfBackground: (key: string) => void;
} {
  const { set, get } = deps;
  // A replacement can reset the shared interrupted flag. Track cancellation per send.
  const pendingSends = new Map<string, { cancelled: boolean; runId: string }>();
  // Keep the last accepted turn retryable while a new send is in flight.
  // Evicting a row also releases its originals.
  const retryRows = new WeakMap<Message, RetryEntry>();

  function acceptUserRow(key: string, row: Message, forkText?: string) {
    // An early session event can move the row, and another turn can already
    // have been accepted. A late ACK may retire only rows before its own.
    const sessions = get().bySession;
    const owner = sessions[key]?.messages.includes(row)
      ? key
      : Object.keys(sessions).find(candidate => sessions[candidate].messages.includes(row));
    if (!owner) return;
    const messages = sessions[owner].messages;
    const entry = retryRows.get(row);
    if (entry) {
      entry.confirmed = true;
      // ACK order need not match row order. Keep in-flight inputs and only
      // the newest confirmed input, even if this receipt is the older one.
      let newest = true;
      for (let i = messages.length - 1; i >= 0; i--) {
        const candidate = retryRows.get(messages[i]);
        if (!candidate?.confirmed) continue;
        if (!newest && candidate.input) candidate.input = undefined;
        newest = false;
      }
    }
    if (forkText === undefined) return;
    const updated = { ...row, forkText };
    if (entry) {
      retryRows.delete(row);
      retryRows.set(updated, entry);
    }
    patchSession(set, owner, { messages: messages.map(message => message === row ? updated : message) });
  }
  const sendPrompt: SendPrompt = (...args) => launchPrompt(runtime, ...args);
  const drainQueue = createDrainQueue(deps, sendPrompt);
  const replayDeps: EngineEventDeps = {
    set, get, drainQueue, markUnseenIfBackground,
    upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
    refreshSessionUsage: (sessionKey) => get().refreshSessionUsage(sessionKey),
  };
  const runtime: SendContext = {
    get, set, loadHistoryPage: deps.loadHistoryPage, pendingSends, replayDeps, retryRows, acceptUserRow, events: engineEvents, drainQueue,
  };
  const stop = (key: string) => interruptByKey(runtime, key);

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
    drainQueue,
    markUnseenIfBackground,

    send: async (prompt, images, options, target) => {
      const session = target === undefined ? get().active : target;
      return session ? sendPrompt(session, prompt, images, options) : false;
    },

    ...createReplyActions(deps),
    ...createPlanReviewActions(deps),
    ...createQueueActions(deps, drainQueue, stop),

    resendLastUser: async (key) => {
      const s = get();
      if (s.streamingByKey[key] || deliveryPending(s.bySession[key]) || s.bySession[key]?.deliveryUncertain) return false;
      const lastUser = s.bySession[key]?.messages.findLast((m) => m.role === "user");
      if (!lastUser) return false;
      const entry = retryRows.get(lastUser);
      const input = entry?.input;
      if (input === null) return false;
      if ((entry && !input) || extractPasteMentions(input?.text ?? lastUser.text)
          .some(mention => !input?.options.pastedTexts?.[mention])) {
        patchSession(set, key, { error: i18n.t("chat.longPasteReattach") });
        return false;
      }
      const tab =
        s.openTabs.find(
          (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
        ) ?? (keyOfTarget(null, s.active) === key ? s.active : null);
      if (!tab) return false;
      if (input) return sendPrompt(tab, input.text, input.images, input.options);
      // Historical plain messages can still be retried. They cannot grant
      // computer use or supply a host-assembled prompt to the composer.
      if (lastUser.hostAppendedBot || hasAgentBlock(lastUser.text)) return false;
      return sendPrompt(tab, lastUser.text, lastUser.images ?? []);
    },

    interrupt: async (target, runId) => {
      if (runId !== undefined) return interruptOwnedRun(runtime, runId);
      const key = keyOfTarget(target === undefined ? get().active : target, null);
      if (!key) return;
      await stop(key);
    },

    compactContext: createCompactContext(deps, sendPrompt),
    refreshSessionUsage: createRefreshSessionUsage(deps),
  };
}
