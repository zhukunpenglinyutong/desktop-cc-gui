import { migrateAutoCompactSettings } from "../auto-compact-context";
import { rememberSelection } from "./selection-persistence";
import { persistTabs, sessionKey } from "./persistence";
import {
  moveSessionFlag,
  migratePendingStream,
  patchSession,
  routeRun,
  rememberSettledRun,
  recordTerminal,
  runRouting,
  settledRuns,
  untrackRun,
} from "./stream";
import { moveComposerState } from "./attachments";
import { movePendingPlanReviews } from "./plan-review";
import { migrateSelectedBot } from "@/features/bots/selected-bot";
import { adoptNativeContributions, sessionLifecycleBase } from "./lifecycle";
import { confirmPromptContributions, dispatchAfterSwitch, dispatchSessionCreated } from "@/features/plugins/runtime/hooks";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { sessionSelection } from "./selection";
import type { RuntimeSwitchEvent } from "@ccgui/plugin-sdk";
import type { ChatStore } from "./types";
import type { SendResult } from "@/lib/ipc";
import type { PreparedTurn, RegisteredLaunch } from "./message-send";
import { adoptPendingTab, adoptPendingTabs, matchesPendingTab, migrateSessionDraft } from "./session-adoption";

function bindAcknowledgement(
  turn: PreparedTurn,
  { promptContributions, settleLaunch }: RegisteredLaunch,
  result: SendResult,
  pendingSwitch: ChatStore["pendingRuntimeSwitch"],
  switchEvent: RuntimeSwitchEvent | null,
) {
  const { context: { get, set, events }, hookRunId, tab, pendingSend, options } = turn;
  confirmPromptContributions(promptContributions);
  if (switchEvent) {
    set((s) => ({
      pendingRuntimeSwitch:
        s.pendingRuntimeSwitch === pendingSwitch ? null : s.pendingRuntimeSwitch,
    }));
    dispatchAfterSwitch({ ...switchEvent, occurredAt: new Date().toISOString() });
  }
  // Rekey the pre-registered lifecycle to the real run id (a no-op when an
  // early event already bound it) and adopt the native session id.
  events.bindRunLifecycle(hookRunId, result.runId, result.sessionId ?? tab.sessionId);
  settleLaunch(result.sessionId ?? tab.sessionId);
  // Older backends choose their own id. Retire the provisional route.
  if (result.runId !== hookRunId) {
    const ownerKey = runRouting.get(hookRunId);
    if (ownerKey && get().bySession[ownerKey]?.computerUseRunId === hookRunId) {
      patchSession(set, ownerKey, { computerUseRunId: result.runId });
    }
    runRouting.delete(hookRunId);
    untrackRun(hookRunId);
  }
  // 宿主能力（插件轮次）靠这个钩子在 spawn 成功后拿到轮次身份；
  // 聊天发送不传，行为不变。
  pendingSend.runId = result.runId;
  options?.onStarted?.({ runId: result.runId, sessionId: result.sessionId ?? null });
}

function resolveReceipt(turn: PreparedTurn, result: SendResult) {
  const { context: { get, pendingSends }, tab, key, engine, pendingSend } = turn;
  // A whole turn can finish while invoke is still pending. Its session
  // event has then moved the state and done has removed the routing entry.
  const terminal = settledRuns.get(result.runId);
  const knownKey = runRouting.get(result.runId) ?? terminal?.evictedKey ?? Object.keys(get().bySession).find(
    (candidate) => get().bySession[candidate]?.settledRunIds?.includes(result.runId),
  );
  const settled = !!terminal || (knownKey && get().bySession[knownKey]?.settledRunIds?.includes(result.runId));
  // A closed first turn can settle and be evicted before invoke returns.
  // Its pending key is reusable. Retarget the old follow-up route, but
  // never move a replacement tab, its draft or its running turn.
  const evictedPending = terminal?.evictedKey === key && !tab.sessionId;
  if (evictedPending && result.sessionId) {
    terminal.evictedKey = sessionKey(engine, result.sessionId, tab.workspacePath);
  }
  if (terminal && pendingSends.get(key) !== pendingSend) return null;
  if (evictedPending && get().openTabs.some(t =>
    sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
  ) && !get().bySession[key]?.settledRunIds?.includes(result.runId)) return null;
  // A turn that settled while invoke was pending still needs the adoption
  // when its session announcement never arrived (an older backend, or a
  // done that carried the id silently): without it the tab stays pending
  // forever and no one clears its streaming flag. If onSession already
  // migrated the state, bySession[key] is gone and this stays a no-op.
  const stillPending = evictedPending || (get().bySession[key] !== undefined && (!knownKey || knownKey === key));
  return { settled: !!settled, knownKey, evictedPending, stillPending };
}

function announceNative(turn: PreparedTurn, sessionId: string, activeWasPending: boolean) {
  const { context: { get, set, events }, tab, engine, prompt } = turn;
  const { upsertSessionMetaInto, optimisticMeta, firstLineTitle } = events;
  // The adopting tab may be the active one: its sessionId just went
  // null → native id, so the retained activation (emitted when the
  // pending tab was focused) is stale and can never be repaired by
  // emitSessionSelectionChanged, which matches on engine+sessionId.
  // Re-emit with the current selection.
  const adoptedActive = get().active;
  if (
    activeWasPending &&
    adoptedActive?.engine === engine &&
    adoptedActive.sessionId === sessionId &&
    adoptedActive.workspacePath === tab.workspacePath
  ) {
    emitSessionActivated(
      engine,
      sessionId,
      sessionSelection(get(), engine, sessionId, tab.workspacePath),
    );
  }
  // Sidebar row + tab title pick the new session up immediately
  // instead of waiting for the post-turn rescan.
  upsertSessionMetaInto(
    set,
    optimisticMeta(
      engine,
      sessionId,
      tab.workspacePath,
      firstLineTitle(prompt),
    ),
  );
  const createdTab = { ...tab, sessionId };
  const createdKey = sessionKey(engine, sessionId, tab.workspacePath);
  if (!get().createdSessionKeys[createdKey]) {
    set((s) => ({
      createdSessionKeys: { ...s.createdSessionKeys, [createdKey]: true },
    }));
    dispatchSessionCreated(sessionLifecycleBase(get, createdTab));
  }
}

function adoptNativeSession(
  turn: PreparedTurn,
  runId: string,
  sessionId: string,
  settled: boolean,
  evictedPending: boolean,
) {
  const { context: { get, set, events }, tab, engine, key, model, effort, provider } = turn;
  // Preassigned native id (grok): adopt immediately.
  migrateSelectedBot(tab.workspacePath, sessionId);
  const newKey = sessionKey(
    engine,
    sessionId,
    tab.workspacePath,
  );
  // The session event can arrive after the pending key has been reused.
  // Transfer these settings when the tab first adopts the native id.
  migrateAutoCompactSettings(key, newKey);
  adoptNativeContributions(set, engine, tab.workspacePath, sessionId);
  rememberSelection(engine, sessionId, { model, effort, provider });
  // The pending key might already belong to another tab after eviction.
  if (!evictedPending) migratePendingStream(key, newKey);
  if (!settled) void events.reapOrphanedRuns(set, routeRun(runId, newKey));
  // Whether this set is the one that hands the active tab its native
  // id: when the session event beat this response, onSession already
  // adopted it and announced the activation.
  const activeWasPending = matchesPendingTab(get().active, engine, tab.workspacePath);
  const native = { engine, sessionId, workspacePath: tab.workspacePath };
  set((s) => {
    const bySession = { ...s.bySession };
    if (bySession[key]) {
      bySession[newKey] = bySession[key];
      if (newKey !== key) delete bySession[key];
    }
    const openTabs = adoptPendingTabs(s.openTabs, native, "acknowledgement");
    // A background queue drain must leave the user's active tab untouched.
    const active = matchesPendingTab(s.active, engine, tab.workspacePath)
      ? adoptPendingTab(s.active, native, "acknowledgement")
      : s.active;
    const drafts = migrateSessionDraft(s.drafts, key, newKey);
    // Un-sent attachments ride along too (see the draft note above):
    // a picture attached before the CLI assigned the session id is
    // still waiting in the composer of THIS conversation — or still
    // being saved, which the recorded move redirects. Only when this
    // set is the migration: if the session event beat this response,
    // onSession already moved them, and recording the move again would
    // pull a picture pasted since into the next new chat (same key)
    // over to this session.
    const attachments =
      evictedPending || s.bySession[key] !== undefined ? moveComposerState(s, key, newKey) : {};
    return {
      bySession,
      openTabs,
      active,
      drafts,
      ...attachments,
      pendingPlanReviewsByKey: movePendingPlanReviews(s.pendingPlanReviewsByKey, key, newKey),
      streamingByKey: moveSessionFlag(s.streamingByKey, key, newKey),
      retryingByKey: moveSessionFlag(s.retryingByKey, key, newKey),
    };
  });
  persistTabs(get().openTabs, get().active);
  announceNative(turn, sessionId, activeWasPending);
  // First turn may have finished (done/error) before result.sessionId
  // arrived; promote its deferred unread flag onto the formal key unless
  // the user already viewed the draft tab.
  const terminal = settledRuns.get(runId);
  if (terminal?.pendingUnseen) {
    const deferred = terminal.pendingUnseen;
    delete terminal.pendingUnseen;
    turn.context.markUnseenIfBackground(newKey, { failed: deferred.failed });
  }
}

function retireCancelledRun(turn: PreparedTurn, runId: string, liveKey?: string) {
  const { context: { events, set, get } } = turn;
  events.finishRunLifecycle(runId, "cancelled");
  if (!settledRuns.has(runId)) recordTerminal(runId, "error");
  if (liveKey !== undefined) {
    patchSession(set, liveKey, { settledRunIds: rememberSettledRun(get().bySession[liveKey], runId) });
  }
  runRouting.delete(runId);
  untrackRun(runId);
  events.dropRunUsage(runId);
  // A replacement may already own the same native session. Only the
  // immutable run id belongs to this late acknowledgement.
  return "interrupt" as const;
}

function lostPendingTab(turn: PreparedTurn): boolean {
  const { pendingSend, tab, context: { get, pendingSends }, key, optimisticRow } = turn;
  if (!pendingSend.cancelled || tab.sessionId) return false;
  // Stop frees the pending key immediately. A replacement may have started
  // or even moved to a native session by the time the old launch returns.
  const current = pendingSends.get(key);
  return (!!current && current !== pendingSend)
    || get().bySession[key]?.messages.findLast(row => row.role === "user") !== optimisticRow;
}

export function acceptLaunch(
  turn: PreparedTurn,
  launch: RegisteredLaunch,
  result: SendResult,
  pendingSwitch: ChatStore["pendingRuntimeSwitch"],
  switchEvent: RuntimeSwitchEvent | null,
): boolean | "interrupt" {
  bindAcknowledgement(turn, launch, result, pendingSwitch, switchEvent);
  const ownership = resolveReceipt(turn, result);
  if (!ownership) return false;
  if (lostPendingTab(turn)) return retireCancelledRun(turn, result.runId);

  const { context, key, engine, tab, pendingSend } = turn;
  const { set, get, replayDeps, pendingSends, events } = context;
  const { knownKey, settled, evictedPending, stillPending } = ownership;
  // A session event can migrate this run first. Once its native session
  // was announced, the pending key is free for a new tab, draft and send.
  const alreadyAdopted = knownKey && knownKey !== key && get().createdSessionKeys[knownKey];
  if (result.sessionId && !tab.sessionId && !alreadyAdopted
      && (!settled || (knownKey && get().bySession[knownKey]?.interrupted) || stillPending)) {
    adoptNativeSession(turn, result.runId, result.sessionId, settled, evictedPending);
  } else if (!runRouting.has(result.runId) && !settled &&
      (get().bySession[key] || (tab.sessionId && turn.options?.computerUse && !pendingSend.cancelled))) {
    // The engine can announce its session id while the invoke is in
    // flight; onSession rekeys the run to the native key then, and
    // routing it back to the pre-send key would strand the live turn
    // there while the tab renders the native key. Only an existing native
    // session can lose its tab to an archive and still need the new id for
    // Esc. Never resurrect a missing pending key after migration.
    void events.reapOrphanedRuns(set, routeRun(result.runId, key));
  }
  // Clear any previous turn's unread flag only after this send is confirmed
  // live and still owns the session — BEFORE replaying buffered events so a
  // buffered terminal event for this run can still set its own fresh unseen.
  const preReplayKey = runRouting.get(result.runId) ?? knownKey ?? (
    result.sessionId && !tab.sessionId
      ? sessionKey(engine, result.sessionId, tab.workspacePath)
      : key);
  if (
    !settled &&
    !pendingSend.cancelled &&
    pendingSends.get(key) === pendingSend &&
    !get().bySession[preReplayKey]?.interrupted
  ) {
    set((s) => {
      const prevErrors = s.unseenErrors ?? {};
      const dropLive = preReplayKey in s.unseen || preReplayKey in prevErrors;
      const dropOrig = key !== preReplayKey && (key in s.unseen || key in prevErrors);
      if (!dropLive && !dropOrig) return {};
      const unseen = { ...s.unseen };
      const unseenErrors = { ...prevErrors };
      delete unseen[preReplayKey];
      delete unseenErrors[preReplayKey];
      if (key !== preReplayKey) {
        delete unseen[key];
        delete unseenErrors[key];
      }
      return { unseen, unseenErrors };
    });
  }
  events.replayBufferedEngineEvents(result.runId, replayDeps);
  // Stop can precede native spawn while invoke is still in flight; retry
  // the interrupt now that the backend has registered the child.
  // Session adoption may have moved the state, so read the live key.
  const liveKey = runRouting.get(result.runId) ?? knownKey ?? (
    result.sessionId && !tab.sessionId
      ? sessionKey(engine, result.sessionId, tab.workspacePath)
      : key);
  if (pendingSend.cancelled || get().bySession[liveKey]?.interrupted) {
    return retireCancelledRun(turn, result.runId, liveKey);
  }
  return pendingSends.get(key) === pendingSend;
}
