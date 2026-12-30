import { ipc } from "@/lib/ipc";
import { runOwner } from "./stream";
import { rejectedStopRuns } from "./engine-terminal";
import { migrateAutoCompactSettings } from "../auto-compact-context";
import { rememberSelection } from "./selection-persistence";
import { persistTabs, sessionKey } from "./persistence";
import {
  moveSessionFlag,
  migratePendingStream,
  patchSession,
  recordTerminal,
  routeRun,
  rememberSettledRun,
  runRouting,
  settledRuns,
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
  events.bindRunLifecycle(hookRunId, result.runId, result.sessionId ?? tab.sessionId, pendingSend.owner);
  settleLaunch(result.sessionId ?? tab.sessionId);
  // Older backends choose their own id. Retire the provisional route.
  if (result.runId !== hookRunId) {
    const ownerKey = runRouting.get(hookRunId);
    if (ownerKey && get().bySession[ownerKey]?.computerUseRunId === hookRunId) {
      patchSession(set, ownerKey, { computerUseRunId: result.runId });
    }
    turn.context.releaseRoute(hookRunId, pendingSend.owner);
  }
  // 宿主能力（插件轮次）靠这个钩子在 spawn 成功后拿到轮次身份；
  // 聊天发送不传，行为不变。
  pendingSend.runId = result.runId;
  options?.onStarted?.({ runId: result.runId, sessionId: result.sessionId ?? null });
}

function resolveReceipt(turn: PreparedTurn, result: SendResult, routedKey: string | undefined, replaced: boolean) {
  const { context: { get }, tab, key, engine, pendingSend } = turn;
  // A whole turn can finish while invoke is still pending. Its session
  // event has then moved the state and done has removed the routing entry.
  const terminal = settledRuns.get(result.runId);
  const knownKey = runRouting.get(result.runId) ?? terminal?.evictedKey ?? routedKey ?? Object.keys(get().bySession).find(
    (candidate) => get().bySession[candidate]?.settledRunIds?.includes(result.runId),
  );
  const settled = pendingSend.cancelled || !!terminal || (knownKey && get().bySession[knownKey]?.settledRunIds?.includes(result.runId));
  // A closed first turn can settle and be evicted before invoke returns.
  // Its pending key is reusable. Retarget the old follow-up route, but
  // never move a replacement tab, its draft or its running turn.
  const evictedPending = terminal?.evictedKey === key && !tab.sessionId;
  if (evictedPending && result.sessionId) {
    terminal.evictedKey = sessionKey(engine, result.sessionId, tab.workspacePath);
  }
  if (terminal && replaced) return null;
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
  if (!settled) void events.reapOrphanedRuns(set, routeRun(runId, newKey, turn.pendingSend.owner));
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
}

export async function acceptLaunch(
  turn: PreparedTurn,
  launch: RegisteredLaunch,
  result: SendResult,
  pendingSwitch: ChatStore["pendingRuntimeSwitch"],
  switchEvent: RuntimeSwitchEvent | null,
): Promise<boolean> {
  const { context, key, engine, tab, pendingSend, hookRunId: requestedRunId } = turn;
  const { set, get, replayDeps, pendingSends, events, releaseRoute, interruptOwnedRun } = context;
  const { owner } = pendingSend;
  const { finishRunLifecycle, replayBufferedEngineEvents } = events;
  const { settleLaunch } = launch;
      const routedKey = runRouting.get(requestedRunId);
      const launchKey = routedKey ?? Object.keys(get().bySession).find(
        k => get().bySession[k]?.sendOwner === owner,
      ) ?? key;
      const liveOwner = runOwner(result.runId);
      const priorTerminal = settledRuns.get(result.runId);
      const replaced = get().bySession[launchKey]?.sendOwner !== owner &&
        (pendingSends.get(key) !== pendingSend || !!get().bySession[launchKey]?.sendOwner);
      const collision = (liveOwner && liveOwner !== owner) || (priorTerminal?.owner && priorTerminal.owner !== owner);
      if (replaced && (collision || pendingSend.cancelled || pendingSend.retryStop)) {
        // Only a distinct, unclaimed transport id is safe to interrupt. The
        // successor can already have finished and released its route.
        finishRunLifecycle(requestedRunId, pendingSend.cancelled ? "cancelled" : "failed", undefined, result.sessionId, owner);
        settleLaunch(result.sessionId);
        releaseRoute(requestedRunId, owner);
        if (!collision && (pendingSend.cancelled || pendingSend.retryStop)) {
          // A legacy ACK can supply an ID we have never routed. Retire it
          // before IPC so a trailing session event cannot open a new tab.
          recordTerminal(result.runId, "done");
          await ipc.interruptSession(result.runId);
        }
        return false;
      }
      // Retire only the previous generation. A terminal delivered before ACK
      // belongs to this send and must not resurrect a route.
      if (result.runId !== requestedRunId && !pendingSend.cancelled) {
        if (liveOwner && liveOwner !== owner) releaseRoute(result.runId, liveOwner);
        rejectedStopRuns.delete(result.runId);
        settledRuns.delete(result.runId);
        set((s) => {
          let changed = false;
          const nextBySession = { ...s.bySession };
          for (const [k, entry] of Object.entries(s.bySession)) {
            if (!entry.settledRunIds?.includes(result.runId)) continue;
            changed = true;
            nextBySession[k] = {
              ...entry,
              settledRunIds: entry.settledRunIds.filter((id) => id !== result.runId),
            };
          }
          return changed ? { bySession: nextBySession } : {};
        });
      }
  bindAcknowledgement(turn, launch, result, pendingSwitch, switchEvent);
  const ownership = resolveReceipt(turn, result, routedKey, replaced);
  if (!ownership) return false;
  const { knownKey, settled, evictedPending, stillPending } = ownership;
  // A session event can migrate this run first. Once its native session
  // was announced, the pending key is free for a new tab, draft and send.
  const alreadyAdopted = knownKey && knownKey !== key && get().createdSessionKeys[knownKey];
  if (result.sessionId && !tab.sessionId && !alreadyAdopted
      && (!settled || (knownKey && get().bySession[knownKey]?.interrupted) || stillPending)) {
    adoptNativeSession(turn, result.runId, result.sessionId, settled, evictedPending);
      } else if (!runRouting.has(result.runId) && !settled && (routedKey || get().bySession[launchKey])) {
        // Archiving can drop the transcript while its live process still
        // owns a route. Esc must follow that route to the confirmed ID.
        // The engine can announce its session id while the invoke is in
        // flight; onSession rekeys the run to the native key then, and
        // routing it back to the pre-send key would strand the live turn
        // there while the tab renders the native key. If the pending state
        // is already gone the turn migrated (and possibly settled): routing
        // the id back would resurrect a dead pending key on the next event.
        void events.reapOrphanedRuns(set, routeRun(result.runId, launchKey, owner));
      }
      if (pendingSend.cancelled) {
        const liveKey = result.sessionId ? sessionKey(engine, result.sessionId, tab.workspacePath) : launchKey;
        const session = get().bySession[liveKey];
        if (session?.sendOwner === owner) {
          patchSession(set, liveKey, { settledRunIds: rememberSettledRun(session, result.runId) });
        }
        // A legacy host may have registered a different transport ID.
        if (!collision) {
          const stopped = result.runId === requestedRunId || await ipc.interruptSession(result.runId);
          pendingSend.retryStop?.resolve(stopped);
        }
        return false;
      }
      if (pendingSend.retryStop && runOwner(result.runId) === owner) {
        const retry = interruptOwnedRun(result.runId, true);
        replayBufferedEngineEvents(result.runId, replayDeps);
        pendingSend.retryStop.resolve(await retry);
        return false;
      }
      replayBufferedEngineEvents(result.runId, replayDeps);
      return pendingSends.get(key) === pendingSend;
}
