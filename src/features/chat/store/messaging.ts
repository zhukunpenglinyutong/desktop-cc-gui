import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { sessionKey } from "./persistence";
import {
  cancelRefreshCheck,
  routedRunsFor,
  settledRuns,
  patchSession,
  runRouting,
  setSessionFlag,
} from "./stream";
import { ASK_OTHER_OPTION, askLoops, beginAskSubmit, revertAskSubmit } from "./ask-loop";
import { ownsComputerUse, releaseComputerUseIfIdle } from "./computer-use";
import { patchPlanReview, planReviewsIn, updatePendingPlanReviews } from "./plan-review";
import type { ChatStore } from "./types";
import type { LoadHistoryPage, StoreGet, StoreSet, StoreSubscribe } from "./context";
import type { EngineEventDeps } from "./engine-events";
import { sendPrompt as launchPrompt, type PendingSend, type SendContext, type SendPrompt } from "./message-send";
import { createDrainQueue, createQueueActions, keyOfTarget } from "./message-queue-actions";
import { createCompactContext, createRefreshSessionUsage } from "./message-compaction";
import * as engineEvents from "./engine-events";
import { rememberFailedStop, settleInterruptedRun, settleInterruptedSession } from "./engine-terminal";
import {
  handleEngineEvents,
  interruptingRunTerminals,
  type ChatEngineEvent,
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

/** A terminal is also confirmation. Buffer it while the stop IPC is in
 * flight so it cannot clear a successor's state or start a queue drain. */
function createInterrupts(context: InterruptContext) {
  const { get, set, pendingSends, replayDeps } = context;
  type StopResult = { confirmed: boolean; error?: unknown; liveKey?: string };
  const runStops = new Map<string, Promise<StopResult>>();
  const sessionStops = new Map<string, {
    runs: string[];
    pending?: PendingSend;
    result: Promise<StopResult>;
  }>();

  async function requestStop(id: string): Promise<StopResult> {
    try {
      return { confirmed: await ipc.interruptSession(id) };
    } catch (error) {
      return { confirmed: false, error };
    }
  }

  function stopRun(runId: string, native: Promise<StopResult>, observedTurn?: number): Promise<StopResult> {
    const existing = runStops.get(runId);
    if (existing) return existing;
    const terminals: ChatEngineEvent[] = [];
    interruptingRunTerminals.set(runId, terminals);
    // Keep collecting matching terminals until both requests have returned.
    const result = Promise.all([requestStop(runId), native]).then(([outcome]) => {
      const key = runRouting.get(runId);
      if (!outcome.confirmed && !terminals.length && !settledRuns.has(runId)) {
        rememberFailedStop(runId, observedTurn);
        return { ...outcome, liveKey: key };
      }
      if (!key) return { confirmed: true };
      settleInterruptedRun(context, key, runId);
      return { confirmed: true, liveKey: key };
    }).finally(() => {
      runStops.delete(runId);
      interruptingRunTerminals.delete(runId);
      if (terminals.length) handleEngineEvents(terminals, replayDeps);
    });
    runStops.set(runId, result);
    return result;
  }

  function stop(key: string, exactId?: string, retry = false): Promise<StopResult> {
    const runs = exactId ? [exactId] : routedRunsFor(key);
    // A session announcement can move the route before the launch receipt.
    const pending = [...pendingSends.values()].find(send => runs.includes(send.runId))
      ?? (!exactId ? pendingSends.get(key) : undefined);
    const previous = sessionStops.get(key);
    if (!exactId && previous && previous.pending === pending && runs.length === previous.runs.length &&
        runs.every(id => previous.runs.includes(id))) return previous.result;

    cancelRefreshCheck(key);
    if (pending) pending.cancelled = true;
    const session = get().bySession[key];
    // Keyboard Stop can cancel a queue preparation before it launches.
    // The caller already invalidated it. There is no native turn to stop.
    if (!runs.length && !pending && !session?.streaming && !get().streamingByKey[key]) {
      return Promise.resolve({ confirmed: true });
    }
    const computerUse = runs.some(id => ownsComputerUse(session, id));
    const hasSuccessor = (target: string) => {
      const current = pendingSends.get(target);
      return (current && current !== pending) || routedRunsFor(target).some(id => !runs.includes(id));
    };
    if (session && !hasSuccessor(key)) patchSession(set, key, { interrupted: true });
    // Both identifiers are tried for a session Stop. A native-id success
    // alone cannot prove that a particular routed run has ended.
    const nativeId = !exactId && !key.startsWith("new:") && key.includes("/")
      ? key.slice(key.indexOf("/") + 1) : "";
    const native = nativeId ? requestStop(nativeId) : Promise.resolve({ confirmed: false });
    const stops = runs.map(id => stopRun(id, native, session?.observedTurn));
    const result = Promise.all([native, ...stops]).then(([nativeStopped, ...stopped]) => {
      const failed = stopped.find(outcome => !outcome.confirmed);
      const confirmed = runs.length ? !failed : nativeStopped.confirmed || !!pending;
      // A first turn can adopt its native id while the IPCs are pending.
      const target = stopped.find(outcome => outcome.liveKey)?.liveKey ?? key;
      const current = get().bySession[target];
      if (current && !hasSuccessor(target)) {
        if (confirmed && !routedRunsFor(target).length) {
          settleInterruptedSession(set, target);
          void get().refreshSessionUsage(target);
        } else if (!confirmed) {
          // A legacy receipt can identify a different live run after a
          // successful provisional stop. Make the real run stoppable again.
          const restore = retry && !!exactId && runRouting.get(exactId) === target;
          if (restore && !get().streamingByKey[target]) {
            set(s => ({ streamingByKey: setSessionFlag(s.streamingByKey, target, true) }));
          }
          patchSession(set, target, {
            interrupted: false,
            ...(restore && { streaming: true }),
            ...(current.error === session?.error && !current.deliveryUncertain &&
              (!retry || !current.error) && { error: i18n.t("chat.stopFailed") }),
          });
        }
      }
      if (computerUse) releaseComputerUseIfIdle(get());
      return failed ?? { confirmed };
    }).finally(() => {
      if (sessionStops.get(key)?.result === result) sessionStops.delete(key);
    });
    if (pending && !retry) pending.stopping = result;
    if (!exactId) sessionStops.set(key, { runs, pending, result });
    return result;
  }

  return {
    async byKey(key: string) {
      if (!(await stop(key)).confirmed) throw new Error("run_stop_failed");
    },
    async byRun(runId: string, retry = false) {
      const key = runRouting.get(runId);
      if (!key) return;
      // Esc before computer-use registration is retried on acknowledgement.
      const launching = !retry && ownsComputerUse(get().bySession[key], runId) &&
        [...pendingSends.values()].some(send => send.runId === runId);
      const outcome = await stop(key, runId, retry);
      if (!outcome.confirmed && !retry && !launching) throw outcome.error ?? new Error("run_stop_failed");
    },
  };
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
  | "editQueued"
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
  /** Invalidate any in-flight queue head preparation for a closed tab. */
  invalidateQueuePreparation: (key: string) => void;
} {
  const { set, get } = deps;
  // 授权只属于本地这条用户消息，历史记录和别的客户端不能赋予重发权限。
  const computerUseRows = new WeakSet<object>();
  // A replacement can reset the shared interrupted flag. Track cancellation per send.
  const pendingSends = new Map<string, PendingSend>();
  const sendPrompt: SendPrompt = (...args) => launchPrompt(runtime, ...args);
  const { drainQueue, invalidateQueuePreparation } = createDrainQueue(deps, sendPrompt, key => interrupts.byKey(key));
  const replayDeps: EngineEventDeps = {
    set, get, drainQueue, markUnseenIfBackground,
    upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
    refreshSessionUsage: (sessionKey) => get().refreshSessionUsage(sessionKey),
  };
  const runtime: SendContext = {
    preparingDrafts: new Map(),
    retryInterrupt: runId => interrupts.byRun(runId, true),
    get, set, pendingSends, replayDeps, computerUseRows, events: engineEvents, drainQueue,
  };
  const interrupts = createInterrupts(runtime);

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
    invalidateQueuePreparation,
    drainQueue,
    markUnseenIfBackground,

    send: async (prompt, images, options, target) => {
      const session = target === undefined ? get().active : target;
      return session ? sendPrompt(session, prompt, images, options) : false;
    },

    ...createReplyActions(deps),
    ...createPlanReviewActions(deps),
    ...createQueueActions(deps, drainQueue),

    resendLastUser: async (key) => {
      const s = get();
      if (s.streamingByKey[key]) return false; // a turn is already running
      // Failed validation withdraws the optimistic row. The questions before
      // the summary marker belong to the original session and cannot be retried.
      const lastUser = s.bySession[key]?.messages.findLast((m) => m.role === "user" || m.role === "revert_notice");
      if (lastUser?.role !== "user") return false;
      const tab =
        s.openTabs.find(
          (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
        ) ?? (keyOfTarget(null, s.active) === key ? s.active : null);
      if (!tab) return false;
      return sendPrompt(tab, lastUser.text, lastUser.images ?? [], {
        computerUse: computerUseRows.has(lastUser),
      });
    },

    interrupt: async (target, runId) => {
      const key = runId !== undefined ? runRouting.get(runId)
        : keyOfTarget(target === undefined ? get().active : target, null);
      if (!key) return;
      invalidateQueuePreparation(key);
      if (runId !== undefined) return interrupts.byRun(runId);
      await interrupts.byKey(key);
    },

    compactContext: createCompactContext(deps, sendPrompt),
    refreshSessionUsage: createRefreshSessionUsage(deps),
  };
}
