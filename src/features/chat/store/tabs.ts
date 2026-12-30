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
  type SessionState,
} from "./stream";
import { effectivePermission } from "./permissions";
import { clearSelectedBot, getSelectedBot, restoreSelectedBot, retargetSelectedBot } from "@/features/bots/selected-bot";
import { botById } from "@/features/bots/bot-store";
import { engineSupportsMemory } from "@/features/bots/memory";
import { dropComposerState, isEmptyAttachments, moveComposerState, resolveAttachmentKey, retargetComposerState } from "./attachments";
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
  invalidateQueuePreparation?: (key: string) => void;
  /** 离开一个会话（关标签 / 切走）时的钩子：后台复盘用它补一次收尾
   *  （features/bots/memory-review.ts）。 */
  sessionEnded?: (engine: string, sessionId: string, workspacePath: string) => void;
}

/** Private tab helpers other action groups use (lifecycle closes tabs on
 * archive/delete, workspaces drop the reopen cache of a removed root). */
export interface TabHelpers {
  /** Install a rewind in its source slot. A null update vetoes the whole close. */
  replaceTab: (
    source: ActiveSession,
    replacement: ActiveSession,
    update: (state: ChatStore) => Partial<ChatStore> | null,
  ) => boolean;
  /** Revisit closed tabs after asynchronous history reads and turn settlement. */
  onClosedTabChange: (state: ChatStore, prev: ChatStore) => void;
  /** Activate a tab: existing sessions lazy-load via selectSession, pending chats just set. */
  activateTab: (tab: ActiveSession | null) => void;
  /** Stamp a per-tab composer override (model/effort) onto the active tab. */
  stampActiveTab: (patch: Partial<ActiveSession>) => void;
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
    const selectedBot = getSelectedBot(tab.workspacePath, tab.sessionId, tab.engine);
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

  /** Stamp a per-tab composer override (model/effort) onto the active tab, so
   * the picker follows each session across tab switches. Persists with the
   * tab list; no-op without an active tab. */
  function stampActiveTab(patch: Partial<ActiveSession>) {
    set((s) => {
      const current = s.active;
      if (!current) return {};
      const active: ActiveSession = { ...current, ...patch };
      const openTabs = s.openTabs.map((t) =>
        sameTab(t, current.engine, current.sessionId, current.workspacePath)
          ? active
          : t,
      );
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
  return state.streamingByKey[key] || state.bySession[key]?.streaming;
}

function tabKey(tab: ActiveSession) {
  return sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
}

// Parking an existing draft shortens the strip just like closing a tab.
// Tell split reconciliation which slot actually changed, only for this
// committed array. Nothing extra is persisted or retained after eviction.
const replacements = new WeakMap<ActiveSession[], { sourceKey: string; target: ActiveSession }>();
export function tabReplacementFor(tabs: ActiveSession[]) {
  return replacements.get(tabs);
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
        if (cards.length || hasUnsentInput(s, cached)) {
          bySession[cached] = {
            ...EMPTY_SESSION, messages: cards, historyEvicted: true,
            historySource: current.historySource,
            settledRunIds: current.settledRunIds,
            queue: current.queue, interrupted: current.interrupted,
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

function clearUnsentRewind(state: ChatStore, key: string, native = false): Partial<ChatStore> {
  const current = state.bySession[key];
  if (running(state, key) || !(current?.rewindAttachments || current?.continuation)) return {};
  const bySession = { ...state.bySession };
  if (native) {
    const { rewindAttachments: _rewindAttachments, continuation: _continuation, ...history } = current;
    bySession[key] = history;
  } else {
    delete bySession[key];
  }
  const drafts = { ...state.drafts };
  delete drafts[key];
  return { bySession, drafts, ...dropComposerState(state, [key]) };
}

function closeTabState(state: ChatStore, tab: ActiveSession): Partial<ChatStore> {
  const key = tabKey(tab);
  const rewind = clearUnsentRewind(state, key, tab.sessionId !== null);
  // A pending slot is immediately reusable. Retire uploads even for ordinary
  // drafts, whose already saved images survive closing the tab.
  const retireUploads = tab.sessionId === null && !rewind.bySession;
  const preview = state.pendingRevert;
  return {
    ...rewind,
    ...(retireUploads && { composerAttachmentMoves: dropComposerState(state, [key]).composerAttachmentMoves }),
    ...(preview && sameTab(tab, preview.engine, preview.sessionId, preview.workspacePath) &&
      { pendingRevert: null, revertPreview: null }),
  };
}

function openPendingTab(
  current: ChatStore,
  workspacePath: string,
  engine: string,
  usesWorkspaceEngine: boolean,
  pendingKey: string,
  restore: (draft: ChatStore["parkedPendingChats"][string]) => void,
): Partial<ChatStore> {
  const existing = current.openTabs.find(
    (t) =>
      t.sessionId === null &&
      t.engine === engine &&
      t.workspacePath === workspacePath,
  );
        const clean = existing ? {} : clearUnsentRewind(current, pendingKey);
        const s = { ...current, ...clean };
        const saved = existing ? undefined : s.parkedPendingChats[pendingKey];
        const tab: ActiveSession = existing ?? saved?.tab ?? {
    engine,
    sessionId: null,
    workspacePath,
  };
  const openTabs = existing ? s.openTabs : [...s.openTabs, tab];
  const newKey = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
  const source = s.active;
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
        if (saved) {
          restore(saved);
          const parkedPendingChats = { ...s.parkedPendingChats };
          delete parkedPendingChats[pendingKey];
          return {
            ...clean, openTabs, active: tab, activeEngine: engine, unavailableNewChat: null, pendingRuntimeSwitch,
            parkedPendingChats,
            drafts: saved.draft ? { ...s.drafts, [pendingKey]: saved.draft } : s.drafts,
            composerAttachments: saved.attachments ? { ...s.composerAttachments, [pendingKey]: saved.attachments } : s.composerAttachments,
          };
        }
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
          return { ...clean, openTabs, active: tab, activeEngine: engine, unavailableNewChat: null, pendingRuntimeSwitch, ...attachments };
  }
  const drafts = { ...s.drafts, [newKey]: unbound };
  delete drafts[UNBOUND_DRAFT_KEY];
        return { ...clean, openTabs, active: tab, activeEngine: engine, unavailableNewChat: null, pendingRuntimeSwitch, drafts, ...attachments };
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
      const pendingKey = sessionKey(engine, null, workspacePath);
      let restoredDraft: typeof state.parkedPendingChats[string] | undefined;
      if (state.forkingByKey[pendingKey]) return;
    if (engine !== state.activeEngine) writeStored(ENGINE_PREF_KEY, engine);
    // Before activation: callers clear center surfaces and the /new draft here.
    onOpened?.();
    // One pending chat per workspace+engine: re-focus it instead of
    // piling up empty "new" tabs.
    const previous = get().active;
    set((s) => openPendingTab(s, workspacePath, engine, usesWorkspaceEngine, pendingKey, (saved) => { restoredDraft = saved; }));
    if (restoredDraft) restoreSelectedBot(workspacePath, null, restoredDraft.selectedBot?.read() ?? null, engine);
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

function createSetEngineAction(
  { get, set }: TabDeps,
  prewarmOmpSession: (tab: ActiveSession) => void,
  activateTab: TabHelpers["activateTab"],
): ChatStore["setActiveEngine"] {
  return (engine) => {
    const s = get();
    const active = s.active;
    if (active) {
      const currentKey = tabKey(active);
      const destinationKey = sessionKey(engine, null, active.workspacePath);
      if (s.forkingByKey[currentKey] || s.forkingByKey[destinationKey]
        || getConversationModeState().isTabCloseBlocked(currentKey, active.workspacePath)) return;
    }
    writeStored(ENGINE_PREF_KEY, engine);
    // Established sessions and first turns awaiting an id keep their engine.
    if (!active || active.sessionId !== null || active.engine === engine || running(s, tabKey(active))) {
      set({ activeEngine: engine });
      return;
    }

    const { workspacePath } = active;
    const from = tabKey(active);
    const to = sessionKey(engine, null, workspacePath);
    const existing = s.openTabs.find((tab) => sameTab(tab, engine, null, workspacePath));
    const destination = s.bySession[to];
    // A pending draft owns all of its state, including an assistant or
    // rewind context with no visible text. Switching to it is only focus.
    const occupied = s.drafts[to] || destination?.continuation || destination?.rewindAttachments ||
      !isEmptyAttachments(s.composerAttachments[to]) || getSelectedBot(workspacePath, null, engine) ||
      running(s, to) || destination?.queue.length || destination?.messages.length;
    if (occupied) {
      activateTab(existing ?? { engine, sessionId: null, workspacePath });
      return;
    }
    if (!existing && s.parkedPendingChats[to]) {
      s.startNewChat(workspacePath, engine);
      return;
    }

    // An existing empty destination retains its own tab overrides. A new
    // tab starts with the destination engine's defaults.
    const nextActive = existing ?? { engine, sessionId: null, workspacePath };
    const openTabs = existing
      ? s.openTabs.filter((tab) => tabKey(tab) !== from)
      : s.openTabs.map((tab) => tabKey(tab) === from ? nextActive : tab);
    const bySession = { ...s.bySession };
    const source = bySession[from];
    if (source) bySession[to] = retargetSession(source);
    delete bySession[from];
    const drafts = { ...s.drafts };
    if (drafts[from] !== undefined) drafts[to] = drafts[from];
    delete drafts[from];

    persistTabs(openTabs, nextActive);
    set({
      activeEngine: engine, openTabs, active: nextActive, bySession, drafts,
      ...retargetComposerState(s, from, to),
      pendingPlanReviewsByKey: movePendingPlanReviews(s.pendingPlanReviewsByKey, from, to),
      streamingByKey: moveSessionFlag(s.streamingByKey, from, to),
      retryingByKey: moveSessionFlag(s.retryingByKey, from, to),
      pendingRuntimeSwitch: {
        sourceEngine: active.engine, targetEngine: engine,
        sourceSessionId: null, targetSessionId: null, workspacePath,
      },
    });
    retargetSelectedBot(workspacePath, active.engine, engine);
    prewarmOmpSession(nextActive);
    emitSessionActivated(engine, null, sessionSelection(get(), engine, null, workspacePath));
  };
}

/** History is shared with the original conversation. Clear engine-specific
 * hints only on the migrated copies: effort can fall back to any older row. */
function retargetSession(source: SessionState): SessionState {
  return {
    ...source,
    activeModel: null,
    requestedModel: null,
    reportedModel: null,
    activeProvider: null,
    activeEffort: null,
    responseCheck: null,
    messages: source.messages.map((row) =>
      row.effort || row.model ? { ...row, effort: null, model: null } : row,
    ),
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

  function notifyClose({ engine, sessionId, workspacePath }: ActiveSession) {
    deps.invalidateQueuePreparation?.(sessionKey(engine, sessionId, workspacePath));
    dispatchSessionClosed(sessionLifecycleBase(get, { engine, sessionId, workspacePath }));
    if (engine === "codebuddy" && sessionId) {
      void ipc.closeIdleCodeBuddy(sessionId).catch(() => {});
    }
    if (engine === "omp" && sessionId) {
      void ipc.closeOmpSession?.(sessionId)?.catch(() => {});
    }
    clearScopedContributions(set, engine, sessionId, workspacePath);
  }

  function finishClose(tab: ActiveSession, cleanup: Partial<ChatStore>) {
    if (cleanup.bySession) clearSelectedBot(tab.workspacePath, tab.sessionId, tab.engine);
    if (tab.sessionId !== null || !cleanup.bySession) rememberClosedTab(tabKey(tab));
  }

  const replaceTab: TabHelpers["replaceTab"] = (source, replacement, update) => {
    if (getConversationModeState().isTabCloseBlocked(tabKey(source), source.workspacePath)) return false;
    const matches = (tab: ActiveSession) => sameTab(tab, source.engine, source.sessionId, source.workspacePath);
    let closed: Partial<ChatStore> | undefined;
    let replaced = false;
    set((s) => {
      const present = s.openTabs.some(matches);
      const cleanup = present ? closeTabState(s, source) : {};
      const next = update({ ...s, ...cleanup });
      if (!next) return s;
      // A summary can park an ordinary pending tab. Keep the source's
      // position, even when that pending tab preceded it in the strip.
      const tabs = s.openTabs.filter((tab) => tabKey(tab) !== tabKey(replacement));
      const openTabs = present
        ? tabs.map((tab) => matches(tab) ? replacement : tab)
        : [...tabs, replacement];
      if (present) replacements.set(openTabs, { sourceKey: tabKey(source), target: replacement });
      const active = !present || !s.active || matches(s.active) || tabKey(s.active) === tabKey(replacement)
        ? replacement : s.active;
      persistTabs(openTabs, active);
      if (present) closed = cleanup;
      replaced = true;
      return {
        ...cleanup, ...next, openTabs, active,
        activeEngine: active === replacement ? replacement.engine : s.activeEngine,
      };
    });
    if (closed) {
      notifyClose(source);
      if (source.sessionId) deps.sessionEnded?.(source.engine, source.sessionId, source.workspacePath);
      finishClose(source, closed);
    }
    return replaced;
  };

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
    const tab = s.openTabs[idx];
    const cleanup = closeTabState(s, tab);
    set({ openTabs, ...cleanup });
    finishClose(tab, cleanup);
    if (s.active && sameTab(s.active, engine, sessionId, workspacePath)) {
      // activateTab 会为这个被关掉的会话触发一次 sessionEnded。
      activateTab(openTabs[Math.min(idx, openTabs.length - 1)] ?? null);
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
    replaceTab,
    ...cache,
    startNewChat: createNewChatAction(deps, prewarmOmpSession),
    setActiveEngine: createSetEngineAction(deps, prewarmOmpSession, activateTab),
    closeTab: (engine, sessionId, workspacePath) => {
      if (getConversationModeState().isTabCloseBlocked(sessionKey(engine, sessionId, workspacePath), workspacePath)) return;
      notifyClose({ engine, sessionId, workspacePath });
      removeTab(engine, sessionId, workspacePath);
    },
    focusTab: (engine, sessionId, workspacePath) => {
      // Reuse the stored tab so its per-tab model/effort overrides apply.
      const stored = get().openTabs.find((t) =>
        sameTab(t, engine, sessionId, workspacePath),
      );
      activateTab(stored ?? { engine, sessionId, workspacePath });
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
