import { ipc, type Message } from "@/lib/ipc";
import { workspaceEngineOptions } from "../components/engine-options";
import { writeStored } from "@/lib/storage";
import {
  ENGINE_PREF_KEY,
  UNBOUND_DRAFT_KEY,
  persistTabs,
  sameTab,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import {
  EMPTY_SESSION,
  moveSessionFlag,
  resolveSessionEffort,
  resolveLaunchModel,
  resolveSessionProvider,
  settledRuns,
} from "./stream";
import { effectivePermission, rememberCodexPermission } from "./permissions";
import { getSelectedBot } from "@/features/bots/selected-bot";
import { botById } from "@/features/bots/bot-store";
import { engineSupportsMemory } from "@/features/bots/memory";
import { isEmptyAttachments, moveComposerState, resolveAttachmentKey } from "./attachments";
import { hasUnsentInput } from "./session-utils";
import { emitSessionActivated } from "@/features/plugins/runtime/events";
import { sessionSelection } from "./selection";
import { dispatchSessionClosed } from "@/features/plugins/runtime/hooks";
import { clearScopedContributions, sessionLifecycleBase } from "./lifecycle";
import { getConversationModeState } from "@/features/plugins/conversation/state";
import { movePendingPlanReviews } from "./plan-review";
import type { ChatStore } from "./types";
import type { StoreGet, StoreSet } from "./context";

/**
 * Tab-strip actions: new/close/focus/move and the engine picker's pending-tab
 * retarget, plus the private helpers behind them (activateTab, removeTab, the
 * closed-tab reopen cache) which the other action groups reach through deps.
 */

export interface TabDeps {
  set: StoreSet;
  get: StoreGet;
  /** 离开一个会话（关标签 / 切走）时的钩子：后台复盘用它补一次收尾
   *  （features/bots/memory-review.ts）。 */
  sessionEnded?: (engine: string, sessionId: string, workspacePath: string) => void;
}

/** Private tab helpers other action groups use (lifecycle closes tabs on
 * archive/delete, workspaces drop the reopen cache of a removed root). */
export interface TabHelpers {
  /** Revisit closed tabs after asynchronous history reads and turn settlement. */
  onClosedTabChange: (state: ChatStore, prev: ChatStore) => void;
  /** Activate a tab: existing sessions lazy-load via selectSession, pending chats just set. */
  activateTab: (tab: ActiveSession | null) => void;
  stampActiveTab: (patch: Partial<ActiveSession>, target?: ActiveSession) => void;
  /** Remove a tab; when it was active, fall back to its nearest neighbor. */
  removeTab: (
    engine: string,
    sessionId: string | null,
    workspacePath: string,
  ) => void;
  /** Drop a key from the closed-tab reopen cache (session deleted/archived). */
  forgetClosedTab: (key: string) => void;
  /** Drop reopen-cache entries for a removed workspace's dead keys. */
  forgetClosedTabs: (keys: Set<string>) => void;
}

function createTabActivation(deps: TabDeps) {
  const { set, get } = deps;

  /** Warm the shared OMP ACP daemon (and pre-load an existing session via
   * `session/resume` when sessionId is present) so the next send skips cold
   * startup. Safe on pending tabs, existing tabs, and engine switches. */
  function prewarmOmpSession(tab: ActiveSession) {
    if (tab.engine !== "omp") return;
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    const session = get().bySession[key];
    if (get().streamingByKey[key] || session?.loading) return;
    const selectedBot = getSelectedBot(tab.workspacePath, tab.sessionId);
    const pinnedBot = selectedBot ? botById(selectedBot.id) : null;
    const memoryBot =
      pinnedBot &&
      pinnedBot.memory.enabled !== false &&
      engineSupportsMemory(get().engines, "omp")
        ? pinnedBot.id
        : null;
    void ipc
      .prewarmOmpSession?.({
        workspacePath: tab.workspacePath,
        sessionId: tab.sessionId,
        model: resolveLaunchModel(tab, session, get().models.omp) ?? null,
        effort: resolveSessionEffort(tab, session, get().efforts.omp) ?? null,
        permission: effectivePermission(get().engines, "omp", get().permission),
        providerId:
          resolveSessionProvider(tab, session, get().providers.omp) ?? null,
        memoryBot,
      })
      ?.catch(() => {});
  }

  /** Activate a tab: existing sessions lazy-load via selectSession, pending chats just set. */
  function activateTab(tab: ActiveSession | null) {
    // 切走一个已建立的会话 = 会话结束：后台复盘若还有没整理的轮次就补一次。
    // 关标签后激活邻居也走这里，记忆模块自己的轮次计数保证不会重复触发。
    const previous = get().active;
    if (
      previous?.sessionId &&
      (!tab || !sameTab(previous, tab.engine, tab.sessionId, tab.workspacePath))
    ) {
      deps.sessionEnded?.(previous.engine, previous.sessionId, previous.workspacePath);
    }
    if (!tab) {
      set({ active: null });
      persistTabs(get().openTabs, null);
      emitSessionActivated(null, null);
      return;
    }
    if (tab.sessionId) {
      prewarmOmpSession(tab);
      void get().selectSession(tab.engine, tab.sessionId, tab.workspacePath);
    }
    else {
      // A pending tab sends with its own engine, so the picker must follow it
      // — otherwise the chip shows one CLI while sends go to another.
      const { activeEngine, openTabs } = get();
      if (tab.engine !== activeEngine) writeStored(ENGINE_PREF_KEY, tab.engine);
      // A still-running first turn can be reopened from the sidebar after
      // its tab was closed. Restore the tab together with its selection.
      const tabs = openTabs.some((candidate) => sameTab(candidate, tab.engine, null, tab.workspacePath))
        ? openTabs
        : [...openTabs, tab];
      set({ active: tab, activeEngine: tab.engine, openTabs: tabs });
      persistTabs(tabs, tab);
      prewarmOmpSession(tab);
      emitSessionActivated(
        tab.engine,
        null,
        sessionSelection(get(), tab.engine, null, tab.workspacePath),
      );
    }
  }

  /** Split panes may update a tab without first moving keyboard focus. */
  function stampActiveTab(patch: Partial<ActiveSession>, target?: ActiveSession) {
    set((s) => {
      const current = target ?? s.active;
      if (!current) return {};
      const matches = (tab: ActiveSession) =>
        sameTab(tab, current.engine, current.sessionId, current.workspacePath);
      const focused = s.active && matches(s.active);
      const stored = focused ? s.active : s.openTabs.find(matches);
      if (!stored) return {};
      const updated = { ...stored, ...patch };
      if (patch.permission !== undefined) rememberCodexPermission(updated);
      const active = focused ? updated : s.active;
      const openTabs = s.openTabs.map((tab) => matches(tab) ? updated : tab);
      persistTabs(openTabs, active);
      return { openTabs, active };
    });
  }
  return { activateTab, prewarmOmpSession, stampActiveTab };
}

/** Reopen cache for closed tabs: keys whose bySession entry survives tab
 * close so selectSession skips a backend reload, most-recently-closed
 * last. Bounded both by entry count AND retained payload/message size so a
 * few huge tool-heavy sessions cannot pin hundreds of MB in renderer RAM. */
const CLOSED_CACHE_LIMIT = 4;
const CLOSED_CACHE_MAX_CHARS = 8_000_000;

function running(state: ChatStore, key: string) {
  const session = state.bySession[key];
  return state.streamingByKey[key] || session?.streaming || !!session?.pendingSteers?.length;
}

function tabKey(tab: ActiveSession) {
  return sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
}

function createHistorySizer() {
  // Immutable message arrays often survive several closes. A cached length
  // must not itself keep the history (or the session) alive.
  const sizesByRows = new WeakMap<Message[], number>();
  function historyChars(rows: Message[]): number {
    const known = sizesByRows.get(rows);
    if (known !== undefined) return known;
    let chars = 0;
    for (const m of rows) {
      chars += m.text.length + (m.planReview?.content.length ?? 0) + 128;
      for (const value of [m.args, m.result]) {
        if (value != null) chars += typeof value === "string" ? value.length : JSON.stringify(value).length;
      }
      if (m.images) {
        for (const img of m.images) chars += img.length;
      }
      if (chars > CLOSED_CACHE_MAX_CHARS) break;
    }
    sizesByRows.set(rows, chars);
    return chars;
  }
  return historyChars;
}

function createCacheTrimmer({ get, set }: TabDeps, closedTabCache: string[]) {
  const historyChars = createHistorySizer();
  function trimClosedTabs() {
    const state = get();
    const sizes = new Map<string, number>();
    let totalChars = 0;
    for (const cached of closedTabCache) {
      const session = state.bySession[cached];
      const size = historyChars(session.messages) + historyChars(session.subagentHistory);
      sizes.set(cached, size);
      totalChars += size;
    }
    let overflow = closedTabCache.length - CLOSED_CACHE_LIMIT;
    if (overflow <= 0 && totalChars <= CLOSED_CACHE_MAX_CHARS) return;
    const evict: string[] = [];
    for (const cached of closedTabCache) {
      if (overflow <= 0 && totalChars <= CLOSED_CACHE_MAX_CHARS) break;
      // A streaming closed tab still receives events — never evict it.
      if (running(state, cached)) continue;
      evict.push(cached);
      overflow--;
      totalChars -= sizes.get(cached) ?? 0;
    }
    if (evict.length === 0) return;
    for (const cached of evict) {
      closedTabCache.splice(closedTabCache.indexOf(cached), 1);
    }
    set((s) => {
      const bySession = { ...s.bySession };
      for (const cached of evict) {
        const current = bySession[cached];
        for (const id of current.settledRunIds ?? []) {
          const terminal = settledRuns.get(id);
          // A missed done can leave a parked Claude process waiting for
          // follow-up. Keep its identity without retaining the transcript.
          if (terminal?.kind === "done" || terminal?.recovered) terminal.evictedKey = cached;
        }
        const cards = current.messages.filter((m) =>
          m.question?.status === "pending" || (m.grant?.status === "pending" && m.path),
        );
        const closedDraft = hasUnsentInput(s, cached) ? current.closedDraft : undefined;
        if (cards.length || hasUnsentInput(s, cached)) {
          bySession[cached] = {
            ...EMPTY_SESSION, messages: cards, historyEvicted: true,
            historySource: current.historySource, closedDraft,
            settledRunIds: current.settledRunIds,
            queue: current.queue, failedQueue: current.failedQueue, interrupted: current.interrupted,
            recoveredInput: current.recoveredInput, retryComposer: current.retryComposer,
            requestedModel: current.requestedModel, reportedModel: current.reportedModel,
            activeModel: current.activeModel, activeEffort: current.activeEffort,
            activeProvider: current.activeProvider, providerChoice: current.providerChoice,
          };
        } else delete bySession[cached];
      }
      return { bySession };
    });
  }
  return trimClosedTabs;
}

function createClosedTabCache(deps: TabDeps) {
  const { get } = deps;
  const closedTabCache: string[] = [];
  const trimClosedTabs = createCacheTrimmer(deps, closedTabCache);

  function rememberClosedTab(key: string) {
    // Two workspace tabs may share one native session.
    if (!get().bySession[key] || get().openTabs.some(t => tabKey(t) === key)) return;
    const i = closedTabCache.indexOf(key);
    if (i >= 0) closedTabCache.splice(i, 1);
    closedTabCache.push(key);
    trimClosedTabs();
  }

  let trimScheduled = false;
  function onClosedTabChange(state: ChatStore, prev: ChatStore) {
    const moved = state.composerAttachmentMoves !== prev.composerAttachmentMoves;
    const tabsChanged = state.openTabs !== prev.openTabs;
    const runsChanged = state.streamingByKey !== prev.streamingByKey;
    if (!moved && !tabsChanged && !runsChanged && state.bySession === prev.bySession) return;
    const open = tabsChanged || moved || runsChanged ? new Set(state.openTabs.map(tabKey)) : null;
    // Also covers external archive and workspace removal, which can filter
    // the tab list without going through removeTab.
    if (tabsChanged) {
      // Migrate explicit choices from older tab snapshots. Closing a stale view must
      // never overwrite a selection saved by another window.
      for (const tab of state.openTabs) {
        if (tab.engine === "codex" && tab.sessionId && tab.permission &&
            !prev.openTabs.some(old => sameTab(old, tab.engine, tab.sessionId, tab.workspacePath))) {
          rememberCodexPermission(tab, true);
        }
      }
      for (const tab of prev.openTabs) {
        const key = tabKey(tab);
        if (!open?.has(key)) state.cancelSubagentStatusRefresh?.(key);
      }
    }
    // An observed or explicitly resumed turn can outlive its cache entry.
    if (runsChanged) {
      for (const key of Object.keys(state.streamingByKey)) {
        if (!prev.streamingByKey[key] && state.bySession[key]?.historyEvicted &&
            !open?.has(key) && !closedTabCache.includes(key)) closedTabCache.push(key);
      }
    }
    for (let i = closedTabCache.length - 1; i >= 0; i--) {
      const from = closedTabCache[i];
      // Both the session event and the send response log key migrations,
      // even without attachments. Follow a first send closed before its id arrived.
      // A refresh may retire uploads before the history itself is removed.
      const key = moved
        ? resolveAttachmentKey(state.composerAttachmentMoves, from, prev.composerAttachmentMoves?.seq ?? 0) ?? from
        : from;
      const current = state.bySession[key];
      if (!current || open?.has(key) || (moved && closedTabCache.lastIndexOf(key) > i)) {
        closedTabCache.splice(i, 1);
        continue;
      }
      closedTabCache[i] = key;
      if (trimScheduled || running(state, key)) continue;
      const before = prev.bySession[from];
      if (from === key && !running(prev, from) && before?.messages === current.messages &&
          before.subagentHistory === current.subagentHistory) continue;
      // Let a whole event batch settle (done → turn_resumed, queue draining,
      // synchronous reopen). No history walk on each live delta.
      trimScheduled = true;
      queueMicrotask(() => {
        trimScheduled = false;
        trimClosedTabs();
      });
    }
  }

  /** Drop a key from the closed-tab reopen cache (session deleted/archived). */
  function forgetClosedTab(key: string) {
    forgetClosedTabs(new Set([key]));
  }

  /** Drop reopen-cache entries for a removed workspace's dead keys. */
  function forgetClosedTabs(keys: Set<string>) {
    for (const terminal of settledRuns.values()) {
      if (terminal.evictedKey && keys.has(terminal.evictedKey)) delete terminal.evictedKey;
    }
    for (let i = closedTabCache.length - 1; i >= 0; i--) {
      if (keys.has(closedTabCache[i])) closedTabCache.splice(i, 1);
    }
  }

  return { rememberClosedTab, onClosedTabChange, forgetClosedTab, forgetClosedTabs };
}

function pendingSelection(state: ChatStore, engine: string, workspacePath: string) {
  if (engine !== "codex") return;
  const key = sessionKey(engine, null, workspacePath);
  const pending = state.bySession[key];
  if (pending?.streaming || pending?.queue.length || pending?.failedQueue?.length ||
      state.drafts[key] || !isEmptyAttachments(state.composerAttachments[key])) {
    return pending?.closedDraft;
  }
}

function openPendingTab(
  s: ChatStore,
  workspacePath: string,
  engine: string,
  usesWorkspaceEngine: boolean,
): Partial<ChatStore> {
  const existing = s.openTabs.find(
    (t) =>
      t.sessionId === null &&
      t.engine === engine &&
      t.workspacePath === workspacePath,
  );
  const source = s.active;
  const selection = s.nextChatModel;
  const selectedModel = !usesWorkspaceEngine && source && selection?.engine === engine &&
    selection.workspacePath === workspacePath && selection.sourceKey === sessionKey(source.engine, source.sessionId, source.workspacePath)
    ? selection.model : undefined;
  const existingKey = sessionKey(engine, null, workspacePath);
  const empty = !s.drafts[existingKey] &&
    isEmptyAttachments(s.composerAttachments[existingKey]) &&
    !s.bySession[existingKey]?.streaming && !s.bySession[existingKey]?.queue.length &&
    !s.bySession[existingKey]?.messages.length;
  const tab: ActiveSession = existing ? (empty && selectedModel
    ? {
        ...existing, model: selectedModel,
        ...(engine === "codex" && !selection?.supportsPersistent &&
          resolveSessionEffort(existing, s.bySession[existingKey], s.efforts[engine]) === "persistent"
          ? { effort: "medium" as const } : {}),
      }
    : existing) : {
    engine,
    sessionId: null,
    ...pendingSelection(s, engine, workspacePath),
    workspacePath,
    ...(empty && selectedModel ? { model: selectedModel } : {}),
  };
  const openTabs = existing ? s.openTabs.map(item => item === existing ? tab : item) : [...s.openTabs, tab];
  const newKey = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
  const pendingRuntimeSwitch =
    !usesWorkspaceEngine &&
    source &&
    source.sessionId !== null &&
    source.workspacePath === workspacePath &&
    source.engine !== tab.engine
      ? {
          sourceEngine: source.engine,
          targetEngine: tab.engine,
          sourceSessionId: source.sessionId,
          targetSessionId: null,
          workspacePath,
        }
      : usesWorkspaceEngine &&
          s.pendingRuntimeSwitch?.targetEngine === engine &&
          s.pendingRuntimeSwitch.targetSessionId === null &&
          s.pendingRuntimeSwitch.workspacePath === workspacePath
        ? null
        : s.pendingRuntimeSwitch;
  persistTabs(openTabs, tab);
  // 没有标签页时贴的图（composerAttachments[""]）同样交给这个会话。
  // 图片能合并去重、不会丢，所以总是搬（不像草稿要让位给已有文字）。
  // 无标签页输入框正显示着时（!s.active），即使图还没保存完也记一笔
  // 迁移，保存途中的那张图落地时跟到这个会话；有标签页时空键为空就
  // 不记，免得每次 ⌘N 都白记一条。
  const attachments =
    !s.active || !isEmptyAttachments(s.composerAttachments[UNBOUND_DRAFT_KEY])
      ? moveComposerState(s, UNBOUND_DRAFT_KEY, newKey)
      : {};
  // 还没有任何标签页时敲的字（drafts[""]）属于用户接下来的这个会话：
  // 搬过去并删掉空键，只搬一次——否则它会跟着之后新建的另一个工作区
  // 一起泄漏。其他键变化本来就会迁移草稿（engine-events 的
  // 待发→真实 id、setActiveEngine 的引擎切换），空键此前没人管。
  // 没有可搬的草稿（空串等于没写）或目标键已有自己的草稿时不换 drafts
  // 引用：startNewChat 也用于「聚焦已存在的待发页签」，白换引用会让
  // 整个 drafts 对象的订阅者无谓重渲染。
  const unbound = s.drafts[UNBOUND_DRAFT_KEY];
  if (!unbound || s.drafts[newKey] !== undefined) {
    return { openTabs, active: tab, activeEngine: engine, nextChatModel: undefined, unavailableNewChat: null, pendingRuntimeSwitch, ...attachments };
  }
  const drafts = { ...s.drafts, [newKey]: unbound };
  delete drafts[UNBOUND_DRAFT_KEY];
  return { openTabs, active: tab, activeEngine: engine, nextChatModel: undefined, unavailableNewChat: null, pendingRuntimeSwitch, drafts, ...attachments };
}

function createNewChatAction(
  { get, set }: TabDeps,
  prewarmOmpSession: (tab: ActiveSession) => void,
): ChatStore["startNewChat"] {
  return (workspacePath, engineOverride, onOpened) => {
    const state = get();
    const source = state.active;
    // Opening a chat syncs the picker to it, so a different picker engine on
    // an established chat means the user chose to continue it elsewhere.
    const pickedForSource =
      !engineOverride &&
      source !== null &&
      source.sessionId !== null &&
      source.workspacePath === workspacePath &&
      source.engine !== state.activeEngine;
    const workspace = state.workspaces.find((w) => w.path === workspacePath);
    const preferred = pickedForSource
      ? undefined
      : workspace && state.workspaceDefaultEngines[workspace.id];
    if (
      !engineOverride && preferred &&
      !workspaceEngineOptions(state.engines, workspacePath, (key) => key).some((option) => option.id === preferred)
    ) {
      // A repeat request while the dialog is up (⌘N) keeps the first one's cleanup.
      if (state.unavailableNewChat?.workspacePath !== workspacePath) {
        set({ unavailableNewChat: { workspacePath, engine: preferred, onOpened } });
      }
      return;
    }
    const usesWorkspaceEngine = Boolean(engineOverride || preferred);
    const engine = engineOverride ?? (preferred || state.activeEngine);
    if (engine !== state.activeEngine) writeStored(ENGINE_PREF_KEY, engine);
    // Before activation: callers clear center surfaces and the /new draft here.
    onOpened?.();
    // One pending chat per workspace+engine: re-focus it instead of
    // piling up empty "new" tabs.
    const previous = get().active;
    set((s) => openPendingTab(s, workspacePath, engine, usesWorkspaceEngine));
    // New-chat entry points (sidebar, ⌘N, workspace plus) skip activateTab,
    // so announce the switch here — otherwise plugins keep the previous
    // session's provider/model (and its sessionId) as the active one.
    // Re-focusing the same pending tab is not a switch: no event.
    const tab = get().active;
    if (
      tab &&
      (!previous ||
        !sameTab(previous, tab.engine, tab.sessionId, tab.workspacePath))
    ) {
      prewarmOmpSession(tab);
      emitSessionActivated(
        tab.engine,
        tab.sessionId,
        sessionSelection(get(), tab.engine, tab.sessionId, tab.workspacePath),
      );
    }
  };
}

function retargetPendingTab(s: ChatStore, engine: string): Partial<ChatStore> {
  const active = s.active;
  // A pending (never-sent) tab has no backend session yet, so it
  // follows the picker: retarget it to the newly selected engine.
  // Otherwise the chip shows the new CLI while sends still go to the
  // engine the tab was created with.
  if (!active || active.sessionId !== null || active.engine === engine) {
    return { activeEngine: engine };
  }
  const oldKey = sessionKey(active.engine, null, active.workspacePath);
  // First turn still in flight (native id not yet assigned): event
  // routing is keyed to the old engine, so leave the tab untouched.
  if (s.bySession[oldKey]?.streaming) return { activeEngine: engine };
  const newKey = sessionKey(engine, null, active.workspacePath);
  const existing = s.openTabs.find(
    (t) =>
      !sameTab(
        t,
        active.engine,
        active.sessionId,
        active.workspacePath,
      ) &&
      t.sessionId === null &&
      t.engine === engine &&
      t.workspacePath === active.workspacePath,
  );
  // Carry unsent drafts / session state over to the new key.
  const bySession = { ...s.bySession };
  const drafts = { ...s.drafts };
  if (bySession[oldKey] && !bySession[newKey]) {
    const previous = bySession[oldKey];
    bySession[newKey] = active.engine === "codex" || engine === "codex"
      ? {
          ...previous,
          error: null,
          activeModel: null, requestedModel: null, reportedModel: null,
          activeEffort: null, nextEffort: undefined, activeProvider: null, closedDraft: undefined,
        }
      : previous;
  }
  delete bySession[oldKey];
  // The text the user is looking at belongs to the tab the picker is
  // retargeting, so it wins over an empty destination draft. A
  // destination that already holds typed text keeps it (the tab was
  // folded into, not replaced), but an empty string is not a draft.
  if (drafts[oldKey] !== undefined) {
    if (!drafts[newKey]) drafts[newKey] = drafts[oldKey];
    delete drafts[oldKey];
  }
  // Un-sent attachments belong to the tab being retargeted, exactly like
  // its draft: the pending tab keeps its pictures across the switch.
  const attachments = moveComposerState(s, oldKey, newKey);
  let openTabs: ActiveSession[];
  let nextActive: ActiveSession;
  if (existing) {
    // A pending tab for this engine+workspace already exists: fold
    // into it instead of stacking a duplicate.
    openTabs = s.openTabs.filter(
      (t) =>
        !sameTab(
          t,
          active.engine,
          active.sessionId,
          active.workspacePath,
        ),
    );
    nextActive = existing;
  } else {
    // Engine retarget: the old engine's model/effort overrides don't
    // apply to the new one — drop them so defaults resolve fresh.
    nextActive = {
      ...active,
      engine,
      model: undefined,
      permission: undefined,
      effort: undefined,
      provider: undefined,
    };
    openTabs = s.openTabs.map((t) =>
      sameTab(t, active.engine, active.sessionId, active.workspacePath)
        ? nextActive
        : t,
    );
  }
  const choice = s.nextChatModel;
  if (choice && choice.sourceKey === oldKey && choice.workspacePath === active.workspacePath &&
      choice.engine === engine && !s.bySession[newKey]?.messages.length) {
    const effort = engine === "codex" && !choice.supportsPersistent &&
      resolveSessionEffort(nextActive, bySession[newKey], s.efforts[engine]) === "persistent"
      ? "medium" as const : nextActive.effort;
    const selected = { ...nextActive, model: choice.model, effort };
    openTabs = openTabs.map(tab => tab === nextActive ? selected : tab);
    nextActive = selected;
  }
  persistTabs(openTabs, nextActive);
  return {
    nextChatModel: undefined,
    activeEngine: engine,
    openTabs,
    active: nextActive,
    bySession,
    drafts,
    ...attachments,
    pendingPlanReviewsByKey: movePendingPlanReviews(s.pendingPlanReviewsByKey, oldKey, newKey),
    streamingByKey: moveSessionFlag(s.streamingByKey, oldKey, newKey),
    pendingRuntimeSwitch: {
      sourceEngine: active.engine,
      targetEngine: engine,
      sourceSessionId: active.sessionId,
      targetSessionId: null,
      workspacePath: active.workspacePath,
    },
    retryingByKey: moveSessionFlag(s.retryingByKey, oldKey, newKey),
  };
}

function createSetEngineAction(
  { get, set }: TabDeps,
  prewarmOmpSession: (tab: ActiveSession) => void,
): ChatStore["setActiveEngine"] {
  return (engine) => {
    const current = get().active;
    if (current && getConversationModeState().isTabCloseBlocked(
      sessionKey(current.engine, current.sessionId, current.workspacePath), current.workspacePath,
    )) return;
    writeStored(ENGINE_PREF_KEY, engine);
    // Plugins follow the active engine through `session://activated`; the
    // picker is one of the ways it changes. Only the retarget below actually
    // changes what the active tab runs (a tab with a real session keeps its
    // own engine, and a first turn still in flight is left alone), so that
    // is exactly what gets announced.
    const before = get();
    const beforeActive = before.active;
    if (before.nextChatModel && before.nextChatModel.engine !== engine) set({ nextChatModel: undefined });
    const retargets =
      !!beforeActive &&
      beforeActive.sessionId === null &&
      beforeActive.engine !== engine &&
      !before.bySession[
        sessionKey(beforeActive.engine, null, beforeActive.workspacePath)
      ]?.streaming;
    if (retargets && beforeActive) {
      const workspace = beforeActive.workspacePath;
      const source = sessionKey(beforeActive.engine, null, workspace);
      const target = sessionKey(engine, null, workspace);
      const original = before.bySession[source];
      if (original?.failedQueue?.length || before.bySession[target]?.failedQueue?.length ||
          original?.queue.length || before.bySession[target]?.queue.length ||
          before.bySession[target]?.streaming || before.drafts[target] ||
          !isEmptyAttachments(before.composerAttachments[target])) {
        if (original?.queue.length) {
          set({ bySession: { ...before.bySession, [source]: {
            ...original, interrupted: true, queue: original.queue.map(item => ({ ...item, manualOnly: true })),
          } } });
        }
        before.startNewChat(workspace, engine);
        return;
      }
    }
    set((s) => retargetPendingTab(s, engine));
    if (retargets) {
      const nextActive = get().active;
      if (nextActive) prewarmOmpSession(nextActive);
      emitSessionActivated(
        engine,
        null,
        sessionSelection(
          get(),
          engine,
          null,
          nextActive?.workspacePath ?? beforeActive.workspacePath,
        ),
      );
    }
  };
}

export function createTabActions(
  deps: TabDeps,
): TabHelpers &
  Pick<
    ChatStore,
    "startNewChat" | "closeTab" | "focusTab" | "moveTab" | "setActiveEngine"
  > {
  const { set, get } = deps;
  const { activateTab, prewarmOmpSession, stampActiveTab } = createTabActivation(deps);
  const { rememberClosedTab, ...cache } = createClosedTabCache(deps);

  /** Remove a tab; when it was active, fall back to its nearest neighbor. */
  function removeTab(
    engine: string,
    sessionId: string | null,
    workspacePath: string,
  ) {
    if (getConversationModeState().isTabCloseBlocked(sessionKey(engine, sessionId, workspacePath), workspacePath)) return;
    const s = get();
    const idx = s.openTabs.findIndex((t) =>
      sameTab(t, engine, sessionId, workspacePath),
    );
    if (idx < 0) return;
    const openTabs = s.openTabs.filter((_, i) => i !== idx);
    const key = sessionKey(engine, sessionId, workspacePath);
    const current = s.bySession[key] ?? EMPTY_SESSION;
    const queue = current.queue.map(item =>
      !item.source || item.source.workspacePath === workspacePath ? { ...item, manualOnly: true } : item,
    );
    const { engine: _engine, sessionId: _session, workspacePath: _workspace, ...selection } = s.openTabs[idx];
    const closedDraft = engine === "codex" && !sessionId &&
      (current.streaming || current.queue.length || current.failedQueue?.length ||
        s.drafts[key] || !isEmptyAttachments(s.composerAttachments[key]))
      ? selection : undefined;
    set({ openTabs, ...((queue.length || closedDraft || current.closedDraft) && {
      bySession: { ...s.bySession, [key]: { ...current, queue, closedDraft } },
    }) });
    rememberClosedTab(sessionKey(engine, sessionId, workspacePath));
    if (s.active && sameTab(s.active, engine, sessionId, workspacePath)) {
      // activateTab 会为这个被关掉的会话触发一次 sessionEnded。
      const next = openTabs[Math.min(idx, openTabs.length - 1)] ?? null;
      if (next?.sessionId) persistTabs(openTabs, next);
      activateTab(next);
      // A source conflict can refuse synchronous activation of the neighbor.
      // The closed tab has already emitted sessionEnded and must not stay active.
      if (get().active === s.active) {
        set({ active: null });
        persistTabs(get().openTabs, null);
        emitSessionActivated(null, null);
      }
    } else {
      if (sessionId) deps.sessionEnded?.(engine, sessionId, workspacePath);
      persistTabs(openTabs, s.active);
    }
  }

  return {
    activateTab,
    stampActiveTab,
    removeTab,
    ...cache,
    startNewChat: createNewChatAction(deps, prewarmOmpSession),
    setActiveEngine: createSetEngineAction(deps, prewarmOmpSession),
    closeTab: (engine, sessionId, workspacePath) => {
      if (getConversationModeState().isTabCloseBlocked(sessionKey(engine, sessionId, workspacePath), workspacePath)) return;
      dispatchSessionClosed(
        sessionLifecycleBase(get, { engine, sessionId, workspacePath }),
      );
      if (engine === "codebuddy" && sessionId) {
        void ipc.closeIdleCodeBuddy(sessionId).catch(() => {});
      }
      if (engine === "omp" && sessionId) {
        void ipc.closeOmpSession?.(sessionId)?.catch(() => {});
      }
      clearScopedContributions(set, engine, sessionId, workspacePath);
      removeTab(engine, sessionId, workspacePath);
    },
    focusTab: (engine, sessionId, workspacePath) => {
      // Reuse the stored tab so its per-tab model/effort overrides apply.
      const stored = get().openTabs.find((t) =>
        sameTab(t, engine, sessionId, workspacePath),
      );
      activateTab(stored ?? { engine, sessionId, workspacePath,
        ...(!sessionId && pendingSelection(get(), engine, workspacePath)),
      });
    },
    moveTab: (engine, sessionId, workspacePath, toIndex) => {
      const s = get();
      const from = s.openTabs.findIndex((t) =>
        sameTab(t, engine, sessionId, workspacePath),
      );
      if (from < 0) return;
      const openTabs = [...s.openTabs];
      const [tab] = openTabs.splice(from, 1);
      openTabs.splice(Math.max(0, Math.min(toIndex, openTabs.length)), 0, tab);
      set({ openTabs });
      persistTabs(openTabs, s.active);
    },
  };
}
