import { restoreCodexPermission } from "./permissions";
import { normalizeOmpServiceTier } from "@/lib/omp-service-tier";
import { ipc, type EngineInfo, type SessionMeta, type Workspace } from "@/lib/ipc";
import type { EffortLevel } from "@/components/application/ai-chat/cli-menu";
import { engineCurrents } from "@/features/settings/providers";
import {
  dedupeTabs,
  persistTabs,
  readPersistedActive,
  readPersistedTabs,
  sameTab,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import { cancelRefreshCheck } from "./stream";
import { nextCatalogRevision } from "./selection-persistence";
import { updatePendingPlanReviews, withoutPendingPlanReviews } from "./plan-review";
import { dropComposerState } from "./attachments";
import { listExternalSessionMetas, setSessionSourcesChangedCallback } from "@/features/plugins/runtime/session-source";
import { dispatchSessionClosed } from "@/features/plugins/runtime/hooks";
import { clearScopedContributions, sessionLifecycleBase } from "./lifecycle";
import { matchesHistorySource, mergeExternalSessions, preserveUnscannedSessions, scannedHistorySource, visibleSessions } from "./session-utils";
import type { ChatStore } from "./types";
import type { StoreGet, StoreSet } from "./context";
import type { AppSettings, PlanReview } from "@/lib/ipc";
import type { SessionDeps } from "./sessions";

// Match the Windows host paths even when the UI runs in a remote browser.
export function windowsAgyWorkspace(tab: ActiveSession, sessions: SessionMeta[]) {
  if (tab.engine !== "agy" || !tab.sessionId || !/^[a-z]:[\\/]/i.test(tab.workspacePath)) {
    return tab.workspacePath;
  }
  const candidates = sessions.filter(
    (row) => row.engine === "agy" && row.sessionId === tab.sessionId,
  );
  const indexed = candidates.length === 1 && !candidates[0].remote ? candidates[0] : undefined;
  return indexed?.filePath && /^[a-z]:[\\/]/i.test(indexed.workspacePath)
    ? indexed.workspacePath
    : tab.workspacePath;
}

function syncWindowsAgyTab(tab: ActiveSession, sessions: SessionMeta[], bySession?: ChatStore["bySession"]): ActiveSession {
  const workspacePath = windowsAgyWorkspace(tab, sessions);
  const source = bySession?.[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)]?.historySource;
  if (source && source.workspacePath !== workspacePath) return tab;
  return workspacePath === tab.workspacePath ? tab : { ...tab, workspacePath };
}

function archivedKeyMap(sessions: SessionMeta[]): Record<string, true> {
  return Object.fromEntries(
    sessions.map((session) => [
      sessionKey(session.engine, session.sessionId, session.workspacePath),
      true as const,
    ]),
  );
}

// Refresh can return the same archive list repeatedly. Only new removals
// invalidate outstanding callbacks, otherwise polling would exhaust the log.
function dropArchivedAttachments(s: ChatStore, archived: Record<string, true>) {
  const removed = Object.keys(archived).filter(
    (key) => !s.archivedSessionKeys[key] || s.composerAttachments[key],
  );
  return removed.length ? dropComposerState(s, removed) : {};
}

function withoutArchived(
  sessions: SessionMeta[],
  archived: Record<string, true>,
): SessionMeta[] {
  return sessions.filter(
    (session) =>
      !archived[sessionKey(session.engine, session.sessionId, session.workspacePath)],
  );
}

/** Migrate the engine pref off a CLI that is gone or disabled in
 * settings. All CLIs disabled: leave the pref alone — the composer shows
 * the "no CLI enabled" placeholder instead of a misleading fallback. */
function ensureUsableEngine(get: StoreGet, engines: EngineInfo[]) {
  const usable = engines.filter((e) => e.enabled);
  if (usable.length === 0 || usable.some((e) => e.id === get().activeEngine))
    return;
  get().setActiveEngine(usable.find((e) => e.available)?.id ?? usable[0].id);
}

/** Keep only references to hidden remote rows alongside the sidebar. A manual
 * switch or closing the adjacent tab still needs the original history route. */
function catalogRows(rows: SessionMeta[], engines: EngineInfo[]) {
  const sessions = visibleSessions(rows, engines);
  const hiddenRemoteSessions = sessions.length === rows.length ? [] : rows.filter(
    (row) => row.remote && !engines.some((e) => e.enabled && e.id === row.engine),
  );
  return { sessions, hiddenRemoteSessions };
}

/** A source can miss a scan before an open tab has loaded any messages.
 * Preserve its last route outside the sidebar. A fresh row in a different
 * workspace with the same engine/session id cannot replace that route. */
function keepOpenRemoteRoutes(
  previous: ChatStore, openTabs: ActiveSession[], rows: SessionMeta[], hidden: SessionMeta[],
) {
  const missing = new Map<string, Set<string>>();
  for (const tab of openTabs) {
    if (!tab.sessionId) continue;
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    const paths = missing.get(key) ?? new Set();
    paths.add(tab.workspacePath);
    missing.set(key, paths);
  }
  if (!missing.size) return;
  function take(row: SessionMeta) {
    const key = sessionKey(row.engine, row.sessionId, row.workspacePath);
    const paths = missing.get(key);
    if (!paths?.delete(row.workspacePath)) return false;
    if (!paths.size) missing.delete(key);
    return true;
  }
  for (const row of rows) {
    take(row);
    if (!missing.size) return;
  }
  for (const source of [previous.hiddenRemoteSessions, previous.sessions]) {
    for (const row of source) {
      if (row.remote && take(row)) hidden.push(row);
    }
  }
}

/** Keep hidden tabs, but never start a disabled CLI or let an automatic
 * history read without a known source default to local. */
function automaticTab(
  { openTabs, engines, sessions, bySession }: Pick<ChatStore, "openTabs" | "engines" | "sessions" | "bySession">,
  preferred?: ActiveSession,
) {
  const enabled = new Set(engines.filter((e) => e.enabled).map((e) => e.id));
  const available = (tab: ActiveSession) => {
    if (engines.length && !enabled.has(tab.engine)) return false;
    if (tab.sessionId === null) return true;
    const state = bySession[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)];
    // A live conversation can precede the scan. Selection reuses its history.
    if (state?.loading || (state && !state.historyEvicted && state.messages.length)) return true;
    return sessions.some((row) => row.engine === tab.engine && row.sessionId === tab.sessionId &&
      (!row.remote || row.workspacePath === tab.workspacePath));
  };
  const saved = preferred && openTabs.find((tab) =>
    sameTab(tab, preferred.engine, preferred.sessionId, preferred.workspacePath),
  );
  return saved && available(saved) ? saved : openTabs.find(available) ?? null;
}

function restoreTabs(
  set: StoreSet,
  workspaces: Workspace[],
  sessions: SessionMeta[],
  allSessions: SessionMeta[],
) {
  // Restore persisted tabs; drop ones whose workspace/session is gone.
  const savedTabs = readPersistedTabs().map(restoreCodexPermission);
  const syncedTabs = savedTabs.map((tab) => syncWindowsAgyTab(tab, sessions));
  const restoredTabs = dedupeTabs(syncedTabs).filter(
    (t) =>
      workspaces.some((w) => w.path === t.workspacePath) &&
      (t.sessionId === null ||
        allSessions.some(
          (s) => s.engine === t.engine && s.sessionId === t.sessionId,
        )),
  );
  set({ openTabs: restoredTabs });
  const savedActive = readPersistedActive();
  const persistedActive = savedActive && syncWindowsAgyTab(savedActive, sessions);
  const activeTab = (persistedActive && restoredTabs.find((tab) =>
    sameTab(tab, persistedActive.engine, persistedActive.sessionId, persistedActive.workspacePath),
  )) ?? restoredTabs[0] ?? null;
  if (syncedTabs.some((tab, index) => tab !== savedTabs[index])) {
    persistTabs(restoredTabs, activeTab);
  }
  return activeTab;
}

function applySettings(
  { set, get }: SessionDeps,
  settings: AppSettings | null,
  thinkingAutoRevision: number,
  thinkingDefaultRevision: number,
) {
  // Hydrate the selection inputs (default models / current providers)
  // BEFORE the first activation: the retained session://activated payload
  // reads them via sessionSelection, and nothing re-emits after they
  // land — a plugin loading later would replay null provider/model
  // forever (until the user switches tabs or changes a pick).
  if (settings) {
    set({
      efforts: (settings.defaultEfforts ?? {}) as Record<
        string,
        EffortLevel
      >,
      ompServiceTier: normalizeOmpServiceTier(
        settings.ompOpenaiServiceTier,
      ),
      codexServiceTier: normalizeOmpServiceTier(
        settings.codexServiceTier,
      ),
      models: settings.defaultModels ?? {},
      threadLimit: settings.sidebarThreadLimit ?? 5,
      workspaceGroups: settings.workspaceGroups ?? [],
      workspaceAliases: settings.workspaceAliases ?? {},
      archivedWorkspaces: settings.archivedWorkspaces ?? [],
      sendShortcut: settings.composerSendShortcut ?? "enter",
      ...(get().thinkingAutoRevision === thinkingAutoRevision && {
        thinkingAutoCollapse: settings.thinkingAutoCollapse ?? true,
      }),
      ...(get().thinkingDefaultRevision === thinkingDefaultRevision && {
        thinkingDefaultCollapsed: settings.thinkingDefaultCollapsed ?? false,
      }),
      alwaysShowReplyDetails: settings.alwaysShowReplyDetails ?? false,
      wideLayout: settings.chatWideLayout ?? false,
    });
  }
}

function applyPendingPlans(
  { set, get }: SessionDeps,
  pendingPlans: PlanReview[],
  changedPlans: Set<string>,
) {
  const available = new Set(get().sessions.map((s) => sessionKey(s.engine, s.sessionId, s.workspacePath)));
  set((s) => {
    let index = s.pendingPlanReviewsByKey;
    for (const plan of pendingPlans) {
      const key = sessionKey(plan.engine, plan.sessionId, plan.workspacePath);
      if (available.has(key) && !s.archivedSessionKeys[key] && !changedPlans.has(plan.planId)) {
        index = updatePendingPlanReviews(index, key, [plan], null);
      }
    }
    return { pendingPlanReviewsByKey: index };
  });
}

function effortSnapshot(state: ChatStore) {
  const startedWith = state.bySession;
  // A list read that overlaps a local write can still return the previous effort.
  const pendingEfforts = new Set(Object.keys(startedWith).filter(key =>
    key.startsWith("codex/") && ipc.isSessionEffortPending?.("codex", key.slice("codex/".length)),
  ));
  return { startedWith, pendingEfforts };
}

function reconcileSessions(
  { startedWith, pendingEfforts }: ReturnType<typeof effortSnapshot>,
  s: ChatStore,
  request: number,
  merged: SessionMeta[],
  archivedSessionKeys: Record<string, true>,
  engines = s.engines,
) {
  const bySession = { ...s.bySession };
  const drafts = { ...s.drafts };
  const unseen = { ...s.unseen };
  const streamingByKey = { ...s.streamingByKey };
  const retryingByKey = { ...s.retryingByKey };
  for (const key of Object.keys(archivedSessionKeys)) {
    delete bySession[key];
    delete drafts[key];
    delete unseen[key];
    delete streamingByKey[key];
    delete retryingByKey[key];
  }
  for (const [index, meta] of merged.entries()) {
    const key = sessionKey(meta.engine, meta.sessionId, meta.workspacePath);
    const current = bySession[key];
    if (!current) continue;
    const historySource = scannedHistorySource(current.historySource, meta, merged, s.workspaces);
    if (historySource && !matchesHistorySource(meta, historySource)) continue;
    // A successful local selection can be newer than this scan even when
    // the sessions_changed read it triggered has yet to return.
    const provider = (current.providerChoice?.committed ?? 0) > request
      ? current.activeProvider : meta.provider;
    if (provider !== meta.provider) merged[index] = { ...meta, provider };
    const initial = startedWith[key];
    const keepEffort = meta.engine === "codex" && (
      pendingEfforts.has(key) || current.streaming || initial?.streaming ||
      initial?.activeEffort !== current.activeEffort || initial?.nextEffort !== current.nextEffort
    );
    bySession[key] = {
      ...current,
      historySource,
      // Saved selectors drive the next send, not the model already running.
      activeModel: current.streaming && current.activeModel
        ? current.activeModel
        : meta.model ?? current.activeModel,
      // The launch record follows the saved selector too, but keeps
      // what the running turn sent: the engine's reported name must
      // never become the next request (#1554).
      requestedModel:
        current.streaming && current.requestedModel
          ? current.requestedModel
          : meta.model ?? current.requestedModel,
      activeEffort: keepEffort ? current.activeEffort : meta.effort ?? current.activeEffort,
      nextEffort: meta.engine !== "codex" || !meta.effort || pendingEfforts.has(key) ? current.nextEffort
        : current.streaming && initial?.streaming && initial.nextEffort === current.nextEffort &&
          initial.activeEffort === current.activeEffort
          ? meta.effort : keepEffort ? current.nextEffort : undefined,
      activeProvider: provider ?? current.activeProvider,
    };
  }
  const survivingTabs = s.openTabs.filter(
    (tab) =>
      tab.sessionId === null ||
      !archivedSessionKeys[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)],
  );
  const syncedTabs = survivingTabs.map((tab) => syncWindowsAgyTab(tab, merged, bySession));
  const openTabs = syncedTabs.some((tab, index) => tab !== survivingTabs[index])
    ? dedupeTabs(syncedTabs)
    : survivingTabs;
  const rows = withoutArchived(
    preserveUnscannedSessions(merged, s.sessions, bySession), archivedSessionKeys,
  );
  const catalog = catalogRows(rows, engines);
  keepOpenRemoteRoutes(s, openTabs, rows, catalog.hiddenRemoteSessions);
  const activeArchived = !!s.active?.sessionId &&
    !!archivedSessionKeys[sessionKey(s.active.engine, s.active.sessionId, s.active.workspacePath)];
  const active = activeArchived
    ? automaticTab({ openTabs, engines, sessions: catalog.sessions, bySession })
    : s.active && syncWindowsAgyTab(s.active, merged, bySession);
  return {
    activeArchived,
    ...catalog,
    archivedSessionKeys,
    bySession,
    pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, Object.keys(archivedSessionKeys)),
    drafts,
    unseen,
    streamingByKey,
    retryingByKey,
    ...dropArchivedAttachments(s, archivedSessionKeys),
    openTabs,
    active,
  };
}

/** Catalog and engine snapshots share a request sequence. Failures never
 * advance an applied revision, and each successful lane advances independently. */
export class SessionCatalog {
  private appliedList = 0;
  private appliedEngines = 0;
  // Until restoreTabs reads storage, the empty tab strip is a placeholder.
  // Keep the latest scan only for that window. The sidebar omits disabled CLIs.
  private restoring: { sessions?: SessionMeta[] } | null = null;
  private latestExternal?: { request: number; rows: SessionMeta[] };

  constructor(
    private readonly deps: SessionDeps,
    private readonly subscribe: (changedPlans: Set<string>) => () => void,
  ) {}

  // Startup probes plugins after the workspace read. Its plugin result may
  // be newer than a refresh whose local scan is still in flight, or vice versa.
  private acceptExternal(request: number, rows: SessionMeta[]) {
    if (this.latestExternal && request < this.latestExternal.request) return this.latestExternal.rows;
    // After startup the local and external reads start together. The first
    // later refresh retires the startup snapshot and its outstanding readers.
    this.latestExternal = this.restoring ? { request, rows } : undefined;
    return rows;
  }

  readonly init: ChatStore["init"] = async () => {
    const { set, get, activateTab } = this.deps;
    if (get().initialized) return;
    this.restoring = {};
    const { thinkingAutoRevision, thinkingDefaultRevision } = get();
    set({ initialized: true });
    // Remember revisions changed live until the startup database snapshot is applied.
    const changedPlans = new Set<string>();
    const finishTracking = this.subscribe(changedPlans);
    const request = nextCatalogRevision();
    const [workspaces, initialSessions, archivedSessions, initialEngines, settings, pendingPlans] = await Promise.all([
      ipc.listWorkspaces().catch(() => [] as Workspace[]),
      ipc.listSessions().catch(() => [] as SessionMeta[]),
      ipc.listArchivedSessions().catch(() => [] as SessionMeta[]),
      ipc.listEngines().catch(() => [] as EngineInfo[]),
      ipc.getAppSettings().catch(() => null),
      ipc.listPendingPlanReviews().catch(() => []),
    ]);
    // Plugin session sources (remote/容器内 CLI) merge under the local
    // scan so WSL 等远端会话进侧栏,且重启时已开标签不至于因“会话表无
    // 此会话”被清掉。
    setSessionSourcesChangedCallback(() => void get().refreshSessions());
    const sourceRequest = nextCatalogRevision();
    const external = this.acceptExternal(sourceRequest, await listExternalSessionMetas());
    const stale = request < this.appliedList;
    const engines = request < this.appliedEngines ? get().engines : initialEngines;
    const sessions = this.restoring.sessions ?? initialSessions;
    const archivedSessionKeys = stale ? get().archivedSessionKeys : archivedKeyMap(archivedSessions);
    if (!stale) this.appliedList = request;
    const merged = mergeExternalSessions(sessions, external, workspaces.map((w) => w.path));
    const allSessions = withoutArchived(
      stale ? preserveUnscannedSessions(merged, get().sessions, get().bySession) : merged,
      archivedSessionKeys,
    );
    set({
      workspaces,
      workspaceDefaultEngines: settings?.workspaceDefaultEngines ?? {},
      ...catalogRows(allSessions, engines),
      archivedSessionKeys,
      engines,
    });
    applyPendingPlans(this.deps, pendingPlans, changedPlans);
    finishTracking();
    ensureUsableEngine(get, engines);
    const activeTab = restoreTabs(set, workspaces, sessions, allSessions);
    this.restoring = null;
    applySettings(this.deps, settings, thinkingAutoRevision, thinkingDefaultRevision);
    await Promise.resolve(ipc.getCliConfig?.())
      .then((config) => {
        if (config && request >= this.appliedEngines) set({ providers: engineCurrents(config) });
      })
      .catch(() => {});
    // A tab may have been archived or the user may have switched during the read.
    const current = get();
    if (activeTab && !current.active) activateTab(automaticTab(current, activeTab));
  };

  readonly refreshSessions: ChatStore["refreshSessions"] = async () => {
    const request = nextCatalogRevision();
    const efforts = effortSnapshot(this.deps.get());
    const [sessions, external, archivedSessions] = await Promise.all([
      ipc.listSessions().catch(() => null),
      listExternalSessionMetas(),
      ipc.listArchivedSessions().catch(() => null),
    ]);
    if (!sessions || !archivedSessions || request < this.appliedList) return;
    this.applyList(efforts, request, sessions, external, archivedSessions);
  };

  // A successful engine refresh can supersede an in-flight session refresh.
  // Whoever accepts the catalog must retire archived tabs and their state too.
  private applyList(
    efforts: ReturnType<typeof effortSnapshot>,
    request: number,
    sessions: SessionMeta[],
    external: SessionMeta[],
    archivedSessions: SessionMeta[],
    engineUpdate?: Pick<ChatStore, "engines"> & Partial<Pick<ChatStore, "providers">>,
  ) {
    const { get, set, forgetClosedTab } = this.deps;
    this.appliedList = request;
    if (this.restoring) this.restoring.sessions = sessions;
    const sources = this.acceptExternal(request, external);
    const archivedSessionKeys = archivedKeyMap(archivedSessions);
    const merged = withoutArchived(
      mergeExternalSessions(sessions, sources, get().workspaces.map((w) => w.path)),
      archivedSessionKeys,
    );
    for (const session of archivedSessions) {
      const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
      this.deps.cancelPreparing(t => t.engine === session.engine && t.sessionId === session.sessionId);
      cancelRefreshCheck(key);
      if (!get().archivedSessionKeys[key]) forgetClosedTab(key);
      clearScopedContributions(set, session.engine, session.sessionId, session.workspacePath);
      const tab = get().openTabs.find((candidate) =>
        sameTab(candidate, session.engine, session.sessionId, session.workspacePath),
      );
      if (tab) dispatchSessionClosed(sessionLifecycleBase(get, tab));
    }
    const { activeArchived, ...next } = reconcileSessions(
      efforts, get(), request, merged, archivedSessionKeys, engineUpdate?.engines,
    );
    if (!this.restoring) persistTabs(next.openTabs, next.active);
    set({ ...engineUpdate, ...next });
    // A restored tab may never have loaded. Activate it through the same path
    // as a manual close, unless a synchronous subscriber already switched.
    if (activeArchived && get().active === next.active) this.deps.activateTab(next.active);
  }

  readonly refreshEngines: ChatStore["refreshEngines"] = async () => {
    const { set, get } = this.deps;
    const request = nextCatalogRevision();
    const efforts = effortSnapshot(get());
    const [engines, sessions, external, archivedSessions, config] = await Promise.all([
      ipc.listEngines().catch(() => null),
      ipc.listSessions().catch(() => null),
      listExternalSessionMetas(),
      ipc.listArchivedSessions().catch(() => null),
      ipc.getCliConfig?.().catch(() => null) ?? Promise.resolve(null),
    ]);
    if (!engines || request < this.appliedEngines) return;
    this.appliedEngines = request;
    const useList = request >= this.appliedList && sessions && archivedSessions;
    const previousEngines = get().engines;
    const update = { engines, ...(config ? { providers: engineCurrents(config) } : {}) };
    if (useList) this.applyList(efforts, request, sessions, external, archivedSessions, update);
    else set(update);
    ensureUsableEngine(get, engines);
    // A newer list may have been filtered using the previous engine set.
    if (!useList && (previousEngines.length !== engines.length ||
      engines.some((e) => !previousEngines.some((old) => old.id === e.id && old.enabled === e.enabled)))) {
      await get().refreshSessions();
    }
  };
}
