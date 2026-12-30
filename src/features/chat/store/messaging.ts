import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { rejectedStopRuns, type StopAttempt } from "./engine-terminal";
import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { sessionKey } from "./persistence";
import {
  EMPTY_SESSION,
  applyPendingStream,
  cancelPendingQuestions,
  drainPending,
  interruptOpenTools,
  cancelRefreshCheck,
  stoppingRuns,
  patchSession,
  rememberSettledRun,
  runRouting,
  setSessionFlag,
  settleLiveRows,
  untrackRun, runOwner, routedRunsFor, recordTerminal, type SendOwner,
} from "./stream";
import { ASK_OTHER_OPTION, askLoops, beginAskSubmit, revertAskSubmit } from "./ask-loop";
import { ownsComputerUse, releaseComputerUseIfIdle } from "./computer-use";
import { patchPlanReview, planReviewsIn, updatePendingPlanReviews } from "./plan-review";
import type { ChatStore } from "./types";
import type { LoadHistoryPage, StoreGet, StoreSet, StoreSubscribe } from "./context";
import type { EngineEventDeps } from "./engine-events";
import { sendPrompt as launchPrompt, type SendContext, type SendPrompt } from "./message-send";
import { createDrainQueue, createQueueActions, keyOfTarget } from "./message-queue-actions";
import { createCompactContext, createRefreshSessionUsage } from "./message-compaction";
import * as engineEvents from "./engine-events";
import {
  finishRunLifecycle,
  handleEngineEvents,
  interruptingRunTerminals,
  settledRuns,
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

export interface PendingSend {
  owner: SendOwner;
  runId: string;
  cancelled: boolean;
  /** The ACK waits only for the initial IPC round. Send Now also needs
   * the outcome of the stop against the acknowledged transport ID. */
  stopping?: Promise<void>;
  retryStop?: PromiseWithResolvers<boolean>;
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
  // 授权只属于本地这条用户消息，历史记录和别的客户端不能赋予重发权限。
  const computerUseRows = new WeakSet<object>();
  // A replacement can reset the shared interrupted flag. Track cancellation per send.
  const pendingSends = new Map<string, PendingSend>();
  const launchesByOwner = new WeakMap<SendOwner, PendingSend>();
  const sendPrompt: SendPrompt = (...args) => launchPrompt(runtime, ...args);
  const drainQueue = createDrainQueue(deps, sendPrompt);
  const replayDeps: EngineEventDeps = {
    set, get, drainQueue, markUnseenIfBackground,
    upsertSessionMeta: (meta) => upsertSessionMetaInto(set, meta),
    refreshSessionUsage: (sessionKey) => get().refreshSessionUsage(sessionKey),
    refreshSubagentStatus: key => void get().refreshSubagentStatus(key),
  };
  const runtime: SendContext = {
    get, set, pendingSends, launchesByOwner, releaseRoute, interruptOwnedRun, replayDeps, computerUseRows, events: engineEvents, drainQueue,
  };
  function releaseRoute(runId: string, owner: SendOwner) {
    if (runOwner(runId) !== owner) return;
    if (interruptingRunTerminals.get(runId)?.owner === owner) {
      interruptingRunTerminals.delete(runId);
      stoppingRuns.delete(runId);
    }
    if (rejectedStopRuns.get(runId) === owner) rejectedStopRuns.delete(runId);
    runRouting.delete(runId);
    untrackRun(runId);
    dropRunUsage(runId);
  }

  function settleInterruptedSession(key: string) {
    const pending = drainPending(key);
    set((s) => {
      const cur = s.bySession[key] ?? EMPTY_SESSION;
      const messages = settleLiveRows(applyPendingStream(cur, pending));
      return {
        bySession: {
          ...s.bySession,
          [key]: {
            ...cur,
            messages: cancelPendingQuestions(interruptOpenTools(messages, cur.observedTurn)),
            streaming: false,
            interrupted: true,
            queuePaused: true,
            turnStartedAt: null,
            retry: null,
            compaction: null,
            turnUsage: null,
          },
        },
        streamingByKey: setSessionFlag(s.streamingByKey, key, false),
        retryingByKey: setSessionFlag(s.retryingByKey, key, false),
      };
    });
  }

  function interruptOwnedRun(runId: string, retry = false) {
    const key = runRouting.get(runId);
    return key ? stopRuns(key, runId, retry ? "retry" : "interrupt") : Promise.resolve(false);
  }

  /** Freeze the targets before IPC. Session aliases can stop an untracked
   * process, but a positive alias response cannot identify a routed sibling. */
  async function stopRuns(key: string, target?: string, mode: "interrupt" | "queue" | "retry" = "interrupt") {
    const ids = target === undefined ? routedRunsFor(key) : [target];
    if (ids.some(id => interruptingRunTerminals.has(id) || stoppingRuns.has(id))) {
      throw new Error("run_stop_pending");
    }
    const session = get().bySession[key];
    const initialOwner = session?.sendOwner;
    const preparing = target === undefined ? pendingSends.get(key) : undefined;
    const beforeLaunch = preparing && !runRouting.has(preparing.runId) && !preparing.cancelled &&
      preparing.owner === initialOwner && !settledRuns.has(preparing.runId);
    if (beforeLaunch) {
      preparing.cancelled = true;
      pendingSends.delete(key);
    }
    const attempts: StopAttempt[] = ids.map(runId => ({ runId, owner: runOwner(runId)!, events: [] }));
    const launches = new Map<SendOwner, PendingSend>();
    const barrier = Promise.withResolvers<void>();
    for (const { owner } of attempts) {
      const launch = mode !== "retry" && launchesByOwner.get(owner);
      if (!launch) continue;
      launches.set(owner, launch);
      launch.retryStop ??= Promise.withResolvers<boolean>();
      launch.stopping = barrier.promise;
    }
    cancelRefreshCheck(key);
    for (const attempt of attempts) {
      interruptingRunTerminals.set(attempt.runId, attempt);
      stoppingRuns.add(attempt.runId);
    }
    const shared = target !== undefined && routedRunsFor(key).some(id => id !== target);
    if (!shared && session) patchSession(set, key, {
      queuePaused: true,
      ...(target === undefined && { interrupted: true }),
    });
    const sessionId = target === undefined && !key.startsWith("new:") && key.includes("/")
      ? key.slice(key.indexOf("/") + 1) : "";
    const addresses = [...new Set([...(sessionId ? [sessionId] : []), ...ids])];
    try {
      const replies = await Promise.allSettled(addresses.map(async id => ipc.interruptSession(id)));
      const accepted = new Set(addresses.filter((_, index) => {
        const reply = replies[index];
        return reply.status === "fulfilled" && reply.value;
      }));
      // The two addresses can race to remove one process. Only a unique
      // route in the original snapshot identifies the alias's target.
      if (sessionId && accepted.has(sessionId) && attempts.length === 1) {
        accepted.add(attempts[0].runId);
      }
      const confirmed = (attempt: StopAttempt) => accepted.has(attempt.runId);
      const retries = new Map<string, Promise<boolean>>();
      let complete = attempts.length ? attempts.every(confirmed) : Boolean(beforeLaunch || accepted.has(sessionId));
      const refresh = new Set<string>();
      let releaseShortcut = false;
      // Remove confirmed runs before replay. A rejected run's terminal
      // should see exactly the siblings that remain live.
      attempts.sort((a, b) => Number(confirmed(b)) - Number(confirmed(a)));
      for (const attempt of attempts) {
        const { runId, owner, events } = attempt;
        const stopped = confirmed(attempt);
        const terminal = events.find(e => e.kind === "done" || e.kind === "error");
        const launch = launches.get(owner);
        if (stopped && launch) launch.cancelled = true;
        if (interruptingRunTerminals.get(runId) === attempt) {
          interruptingRunTerminals.delete(runId);
          stoppingRuns.delete(runId);
        }
        const originalKey = runRouting.get(runId);
        if (stopped && originalKey && runOwner(runId) === owner &&
            get().bySession[originalKey]?.sendOwner === initialOwner) {
          // Keep the session announcement and task exits even if text and
          // the terminal are cancelled. Adoption can move the entire queue.
          const retained = events.filter(e =>
            (e.kind === "session" && (!initialOwner || initialOwner === owner)) ||
            (e.kind === "message" && (e.data as { role?: string } | null)?.role === AGENT_STATUS_ROLE));
          if (retained.length) handleEngineEvents(retained, replayDeps);
        }
        const liveKey = runRouting.get(runId);
        const owned = liveKey && runOwner(runId) === owner;
        const replaced = !owned || get().bySession[liveKey]?.sendOwner !== initialOwner;
        if (mode === "queue" && launch?.retryStop && !replaced && (stopped || !terminal)) {
          retries.set(runId, launch.retryStop.promise);
        }
        if (!stopped && owned) {
          rejectedStopRuns.set(runId, owner);
          if (!replaced) {
            if (terminal) patchSession(set, liveKey, { interrupted: false });
            if (events.length) handleEngineEvents(events, replayDeps);
            continue;
          }
        }
        // A superseded receipt can finish its own hook but cannot touch a
        // replacement's text, streaming flags, queue or capture parser.
        if (!stopped && !terminal) continue;
        if (owned) {
          if (ownsComputerUse(get().bySession[liveKey], runId)) releaseShortcut = true;
          if (terminal && !stopped) recordTerminal(runId, terminal.kind === "error" ? "error" : "done");
          releaseRoute(runId, owner);
          const cur = get().bySession[liveKey];
          if (!replaced && cur) {
            patchSession(set, liveKey, {
              settledRunIds: rememberSettledRun(cur, runId),
              messages: cancelPendingQuestions(cur.messages, [runId]),
            });
            refresh.add(liveKey);
          }
        }
        finishRunLifecycle(runId, stopped ? "cancelled" : terminal?.kind === "error" ? "failed" : "completed",
          !stopped && typeof terminal?.data === "string" ? terminal.data : undefined, terminal?.sessionId, owner);
      }
      if (!attempts.length && complete && get().bySession[key]?.sendOwner === initialOwner) refresh.add(key);
      for (const liveKey of refresh) {
        if (complete && !routedRunsFor(liveKey).length && get().bySession[liveKey]?.sendOwner === initialOwner) {
          settleInterruptedSession(liveKey);
        }
        void get().refreshSessionUsage(liveKey);
      }
      if (releaseShortcut) releaseComputerUseIfIdle(get());
      if (retries.size) {
        // acceptLaunch is itself waiting for this round. Let it bind the
        // native ID and perform any retry before resolving the queue click.
        barrier.resolve();
        const outcomes = await Promise.all(attempts.map(a => retries.get(a.runId) ?? confirmed(a)));
        complete = outcomes.every(Boolean);
      }
      if (!complete) {
        const failure = replies.find(reply => reply.status === "rejected");
        if (failure?.status === "rejected") {
          if (mode !== "retry") throw failure.reason;
          // A transport failure on the post-ACK retry is a Stop failure.
          // Keep the live route and shortcut available for another attempt.
          const attempt = attempts[0];
          const failedKey = runRouting.get(attempt.runId);
          if (failedKey && runOwner(attempt.runId) === attempt.owner) {
            patchSession(set, failedKey, { error: errorText(failure.reason) });
          }
        }
        if (target !== undefined && mode !== "retry" && !launches.size &&
            !attempts.some(a => a.events.some(e => e.kind === "done" || e.kind === "error"))) {
          throw new Error("run_stop_failed");
        }
      }
      return complete;
    } finally {
      for (const attempt of attempts) {
        if (interruptingRunTerminals.get(attempt.runId) !== attempt) continue;
        interruptingRunTerminals.delete(attempt.runId);
        stoppingRuns.delete(attempt.runId);
      }
      barrier.resolve();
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
    drainQueue,
    markUnseenIfBackground,

    send: async (prompt, images, options, target) => {
      const session = target === undefined ? get().active : target;
      return session ? sendPrompt(session, prompt, images, options) : false;
    },

    ...createReplyActions(deps),
    ...createPlanReviewActions(deps),
    ...createQueueActions(deps, drainQueue, key => stopRuns(key, undefined, "queue")),

    resendLastUser: async (key) => {
      const s = get();
      if (s.streamingByKey[key]) return false; // a turn is already running
      const lastUser = s.bySession[key]?.messages.findLast((m) => m.role === "user");
      if (!lastUser) return false;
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
      if (runId !== undefined) return interruptOwnedRun(runId);
      const key = keyOfTarget(target === undefined ? get().active : target, null);
      if (!key) return false;
      return stopRuns(key);
    },

    compactContext: createCompactContext(deps, sendPrompt),
    refreshSessionUsage: createRefreshSessionUsage(deps),
  };
}
