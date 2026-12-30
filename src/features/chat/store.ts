import { historyRoute, sessionForHistoryKey } from "./store/session-utils";
import { create } from "zustand";
import { ipc, type SessionMeta, type SessionPage } from "@/lib/ipc";
import { botById } from "@/features/bots/bot-store";
import { getSelectedBot } from "@/features/bots/selected-bot";
import { noteSessionEnded, noteTurnCompleted, reviewSchedule, reviewTranscript, type ReviewContext } from "@/features/bots/memory-review";
import { ENGINE_PREF_KEY, persistTabs, sessionKey } from "./store/persistence";
import { clearDraftPendingUnseen, patchSession, resolveLaunchModel } from "./store/stream";
import { readPermissionPref } from "./store/permissions";
import { createTabActions } from "./store/tabs";
import { createMessagingActions } from "./store/messaging";
import { createSessionActions } from "./store/sessions";
import { createWorkspaceActions } from "./store/workspaces";
import { createPreferenceActions } from "./store/preferences";
import { createComposerActions } from "./store/composer";
import { isChatSurfaceInView, subscribeChatSurfaceReturn } from "./center-surfaces";
import { paneIdForSession, useSplitStore } from "./split/store";
import { listPanes } from "./split/tree";
import { parseDraftSessionKey } from "./store/persistence";
import { NO_ATTACHMENT_MOVES, NO_COMPOSER_ATTACHMENTS } from "./store/attachments";
import { watchSessionSelection } from "./store/selection";
import type { ChatStore } from "./store/types";
import type { StoreSet, StoreGet } from "./store/context";

// Facade re-exports: callers keep importing everything from "../store".
export { parseDraftSessionKey, sessionKey } from "./store/persistence";
export type { ActiveSession } from "./store/persistence";
export type {
  QueuedMessage,
  QueueMoveDirection,
  SessionState,
} from "./store/stream";
export type { ChatStore } from "./store/types";
export { effectivePermission } from "./store/permissions";
export { sortedWorkspaceGroups } from "./store/session-utils";

/** Unlisteners for the module-scope event subscriptions set up in init. */
const eventTeardowns: Array<() => void> = [];

/** Load a page of session history, routing remote (plugin-fed, e.g. WSL
 *  distro CLI) transcripts through the host's remote fetch instead of the
 *  local db lookup. `meta` is looked up from the current session catalog
 *  when not supplied (usage refresh can't key by workspace). */
function loadHistoryPage(
  engine: string,
  sessionId: string,
  workspacePath: string,
  limit?: number,
  beforeSeq?: number | null,
  meta?: SessionMeta,
  forceReload?: boolean,
): Promise<SessionPage> {
  // The usage refresh of a closed tab only has the engine/session key.
  const source = meta ?? historyRoute(useChatStore.getState(), engine, sessionId, workspacePath);
  if (source?.remote) {
    const { remotePath } = source;
    // Summary-only sources support resume but have no transcript to load.
    if (!remotePath?.trim()) return Promise.resolve({ messages: [], nextBefore: null, subagentHistory: [] });
    if (forceReload) return ipc.loadRemoteSessionPage(source.workspacePath, engine, sessionId, remotePath, limit, beforeSeq, true);
    return ipc.loadRemoteSessionPage(source.workspacePath, engine, sessionId, remotePath, limit, beforeSeq);
  }
  if (forceReload) return ipc.loadSessionPage(engine, sessionId, limit, beforeSeq, true);
  return beforeSeq === undefined
    ? ipc.loadSessionPage(engine, sessionId, limit)
    : ipc.loadSessionPage(engine, sessionId, limit, beforeSeq);
}

function createMemoryReviewCallbacks(get: StoreGet) {
  /** 一轮对话 / 一个会话的复盘上下文：选中了开着重盘的 Bot 才返回。
   *  复盘是记忆的子功能：记忆或复盘任一关着、Bot 已删，都不触发。 */
  function memoryReviewContext(key: string): ReviewContext | null {
    const s = get();
    const session = s.bySession[key];
    // 正在流式的轮次不算「结束」：等它落定或用户真的离开会话再复盘，
    // 否则整理的是半截对话还多付一次调用。
    if (!session || session.streaming) return null;
    const tab = s.openTabs.find(
      (t) => sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
    );
    const meta = tab ? undefined : sessionForHistoryKey(s, key);
    const engine = tab?.engine ?? meta?.engine;
    const sessionId = tab?.sessionId ?? meta?.sessionId;
    const workspacePath = tab?.workspacePath ?? meta?.workspacePath;
    if (!engine || !sessionId || !workspacePath) return null;
    const selected = getSelectedBot(workspacePath, sessionId);
    const bot = selected ? botById(selected.id) : null;
    const schedule = reviewSchedule(bot);
    if (!bot || !schedule) return null;
    const transcript = reviewTranscript(session.messages);
    // 只有工具行没有正文的轮次没什么可整理。
    if (!transcript.trim()) return null;
    return {
      key,
      botId: bot.id,
      engine,
      providerId: session.activeProvider ?? s.providers[engine] ?? null,
      // A background review is a send like any other: launch from the request
      // side, never from the name the engine reported running (#1554).
      model: resolveLaunchModel(tab ?? { engine }, session, s.models[engine]) ?? null,
      everyNTurns: schedule.everyNTurns,
      transcript,
    };
  }

  const turnSettled = (key: string) => {
    const context = memoryReviewContext(key);
    if (context) noteTurnCompleted(context);
  };
  const sessionEnded = (
    engine: string,
    sessionId: string,
    workspacePath: string,
  ) => {
    const context = memoryReviewContext(
      sessionKey(engine, sessionId, workspacePath),
    );
    if (context) noteSessionEnded(context);
  };
  return { turnSettled, sessionEnded };
}

function initialChatState(set: StoreSet) {
  return {
    workspaces: [],
    sessions: [],
    hiddenRemoteSessions: [],
    archivedSessionKeys: {},
    engines: [],
    active: null,
    openTabs: [],
    activeEngine: localStorage.getItem(ENGINE_PREF_KEY) ?? "claude",
    permission: readPermissionPref(),
    efforts: {},
    ompServiceTier: null,
    codexServiceTier: null,
    models: {},
    providers: {},
    threadLimit: 10,
    workspaceGroups: [],
    workspaceAliases: {},
    workspaceDefaultEngines: {},
    unavailableNewChat: null,
    dismissUnavailableNewChat: () => set({ unavailableNewChat: null }),
    archivedWorkspaces: [],
    sendShortcut: "enter",
    thinkingAutoCollapse: true,
    thinkingDefaultCollapsed: false,
    thinkingAutoRevision: 0,
    thinkingDefaultRevision: 0,
    alwaysShowReplyDetails: false,
    wideLayout: false,
    bySession: {},
    pendingPlanReviewsByKey: {},
    streamingByKey: {},
    retryingByKey: {},
    forkingByKey: {},
    unseen: {},
    unseenErrors: {},
    drafts: {},
    composerAttachments: NO_COMPOSER_ATTACHMENTS,
    composerAttachmentMoves: NO_ATTACHMENT_MOVES,
    pendingMention: null,
    actionError: null,
    initialized: false,
    restoredSessionKeys: {},
    createdSessionKeys: {},
    sessionContributions: {},
    pendingRuntimeSwitch: null,
  } satisfies Partial<ChatStore>;
}

export const useChatStore = create<ChatStore>((set, get, api) => {
  const { turnSettled, sessionEnded } = createMemoryReviewCallbacks(get);
  const {
    activateTab,
    stampActiveTab,
    removeTab,
    forgetClosedTab,
    forgetClosedTabs,
    onClosedTabChange,
    ...tabActions
  } = createTabActions({ set, get, sessionEnded, isChatSurfaceInView });
  eventTeardowns.push(api.subscribe(onClosedTabChange));
  const isSessionInView = (key: string): boolean => {
    if (!isChatSurfaceInView()) return false;
    if (!useSplitStore.getState().root) {
      const active = get().active;
      return Boolean(active && sessionKey(active.engine, active.sessionId, active.workspacePath) === key);
    }
    const draft = parseDraftSessionKey(key);
    if (draft) {
      return paneIdForSession({ engine: draft.engine, sessionId: null, workspacePath: draft.workspacePath }) !== null;
    }
    const slash = key.indexOf("/");
    if (slash <= 0) return false;
    return paneIdForSession({ engine: key.slice(0, slash), sessionId: key.slice(slash + 1), workspacePath: "" }) !== null;
  };
  const clearVisibleUnseen = () => {
    if (!isChatSurfaceInView()) return;
    const state = get();
    const stateErrors = state.unseenErrors ?? {};
    const visibleKeys: string[] = [];
    const root = useSplitStore.getState().root;
    if (root) {
      for (const pane of listPanes(root)) {
        if (pane.session) {
          visibleKeys.push(sessionKey(pane.session.engine, pane.session.sessionId, pane.session.workspacePath));
        }
      }
    } else if (state.active) {
      visibleKeys.push(sessionKey(state.active.engine, state.active.sessionId, state.active.workspacePath));
    }
    for (const k of visibleKeys) {
      if (parseDraftSessionKey(k)) clearDraftPendingUnseen(k);
    }
    if (Object.keys(state.unseen).length === 0 && Object.keys(stateErrors).length === 0) return;
    const toClear = visibleKeys.filter((k) => state.unseen[k] || stateErrors[k]);
    if (toClear.length === 0) return;
    set((s) => {
      const unseen = { ...s.unseen };
      const unseenErrors = { ...s.unseenErrors };
      for (const k of toClear) {
        delete unseen[k];
        delete unseenErrors[k];
      }
      return { unseen, unseenErrors };
    });
  };
  const { drainQueue, markUnseenIfBackground, ...messagingActions } =
    createMessagingActions({
      set,
      get,
      loadHistoryPage,
      subscribe: (listener) => useChatStore.subscribe(listener),
      isSessionInView,
    });
  const sessionActions = createSessionActions({
    set,
    get,
    loadHistoryPage,
    eventTeardowns,
    activateTab,
    removeTab,
    forgetClosedTab,
    drainQueue,
    markUnseenIfBackground,
    isChatSurfaceInView,
    clearVisibleUnseen,
    subscribeChatSurfaceReturn,
    turnSettled,
  });
  const workspaceActions = createWorkspaceActions({
    set,
    get,
    activateTab,
    forgetClosedTabs,
  });
  const preferenceActions = createPreferenceActions({
    set,
    get,
    stampActiveTab,
  });
  const composerActions = createComposerActions({ set });

  return {
    ...initialChatState(set),
    ...sessionActions,
    ...workspaceActions,
    ...tabActions,
    ...preferenceActions,
    ...composerActions,
    ...messagingActions,
  };
});

// Plugins follow the active session's provider/model through every path that
// moves it, not only the composer pickers (session://selection-changed).
eventTeardowns.push(
  watchSessionSelection((listener) => useChatStore.subscribe(listener)),
);

// Dev-only handle for poking the store from the webview console; stripped
// from production builds by the env guard.
if (import.meta.env.DEV) {
  (window as unknown as { __chatStore: typeof useChatStore }).__chatStore =
    useChatStore;
}

/**
 * Plugin API backend (ctx.sessions.setEffort, host:session): patch an
 * EXISTING session's effort and persist it. Unknown keys are rejected — a
 * wrong workspacePath/sessionId must not mint a ghost EMPTY_SESSION entry
 * via patchSession. The owning tab's effort stamp is cleared (parity with
 * setEffort's session branch) so refreshSessions cannot resurrect the
 * pre-patch level.
 */
export function setPluginSessionEffort(
  engine: string,
  sessionId: string,
  workspacePath: string,
  effort: string,
): void {
  const trimmed = effort.trim();
  if (!trimmed) {
    throw new Error("sessions.setEffort: effort must be non-empty");
  }
  if (!engine || !sessionId) {
    throw new Error("sessions.setEffort: engine and sessionId are required");
  }
  const key = sessionKey(engine, sessionId, workspacePath);
  const state = useChatStore.getState();
  if (!state.bySession[key]) {
    throw new Error(`sessions.setEffort: unknown session ${key}`);
  }
  patchSession(useChatStore.setState, key, { activeEffort: trimmed });
  void ipc.rememberSessionEffort?.(engine, sessionId, trimmed)?.catch(() => {});
  const clearStamp = <T extends { engine: string; sessionId: string | null; workspacePath: string; effort?: string }>(
    t: T,
  ): T =>
    sessionKey(t.engine, t.sessionId, t.workspacePath) === key && t.effort !== undefined
      ? { ...t, effort: undefined }
      : t;
  const openTabs = state.openTabs.map(clearStamp);
  const active = state.active ? clearStamp(state.active) : state.active;
  if (openTabs.some((t, i) => t !== state.openTabs[i]) || active !== state.active) {
    useChatStore.setState({ openTabs, active });
    persistTabs(openTabs, active);
  }
}

// HMR swaps this module for a fresh store; without dispose the old module's
// engine/session listeners keep firing into the dead store (and init on the
// new store would double-subscribe).
if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    for (const teardown of eventTeardowns.splice(0)) teardown();
  });
}
