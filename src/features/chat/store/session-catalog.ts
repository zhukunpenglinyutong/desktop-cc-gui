import { defaultProviderUpdates } from "./preferences";
import { canonicalProvider, isRemoteWorkspace, outstandingModelPick } from "./selection";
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
import { forgetBinding, nextCatalogRevision, pickedAfter } from "./selection-persistence";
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
  bySession: ChatStore["bySession"],
  request: number,
) {
  // Restore persisted tabs; drop ones whose workspace/session is gone.
  const savedTabs = readPersistedTabs();
  const syncedTabs = savedTabs.map((tab) => syncWindowsAgyTab(tab, sessions));
  const restoredTabs = dedupeTabs(syncedTabs).filter(
    (t) =>
      workspaces.some((w) => w.path === t.workspacePath) &&
      (t.sessionId === null ||
        allSessions.some(
          (s) => s.engine === t.engine && s.sessionId === t.sessionId,
        )),
  ).map((tab) => {
    if (tab.sessionId === null || tab.model === undefined) return tab;
    const meta = allSessions.find((item) =>
      sameTab(tab, item.engine, item.sessionId, item.workspacePath),
    );
    const pick = bySession[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)]?.localModelPick;
    if (pick?.model === tab.model && pickedAfter(pick, request) &&
        (meta?.provider == null || canonicalProvider(meta.provider) === canonicalProvider(pick.provider))) return tab;
    // A restored model is safe only when it belongs to the persisted
    // provider; null means the new provider has no explicit model.
    if (meta?.provider != null && (meta.model == null ||
        (tab.provider != null && tab.provider !== meta.provider))) {
      return { ...tab, model: undefined };
    }
    if (meta?.provider != null && meta.model != null && tab.model !== meta.model) {
      return { ...tab, model: undefined };
    }
    return tab;
  });
  set({ openTabs: restoredTabs });
  const savedActive = readPersistedActive();
  const persistedActive = savedActive && syncWindowsAgyTab(savedActive, sessions);
  const restoredActive = persistedActive && restoredTabs.find((tab) =>
    sameTab(tab, persistedActive.engine, persistedActive.sessionId, persistedActive.workspacePath),
  );
  const activeTab = restoredActive ?? restoredTabs[0] ?? null;
  if (restoredTabs.length !== savedTabs.length ||
      restoredTabs.some((tab, index) => tab !== savedTabs[index])) {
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

function reconcileSessions(
  s: ChatStore,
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
  const selectable: SessionMeta[] = [];
  for (const meta of merged) {
    const key = sessionKey(meta.engine, meta.sessionId, meta.workspacePath);
    const current = bySession[key];
    if (!current) continue;
    const historySource = scannedHistorySource(current.historySource, meta, merged, s.workspaces);
    if (historySource && !matchesHistorySource(meta, historySource)) continue;
    bySession[key] = { ...current, historySource };
    selectable.push(meta);
  }
  const reconcileTab = reconcileSessionSelections(s, selectable, bySession);
  const survivingTabs = s.openTabs.filter(
    (tab) =>
      tab.sessionId === null ||
      !archivedSessionKeys[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)],
  );
  const syncedTabs = survivingTabs.map((tab) => reconcileTab(syncWindowsAgyTab(tab, merged, bySession)));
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
    : s.active && reconcileTab(syncWindowsAgyTab(s.active, merged, bySession));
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
    const { thinkingAutoRevision, thinkingDefaultRevision, sessions: atStart } = get();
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
    const merged = preserveNewerSelections(
      mergeExternalSessions(sessions, external, workspaces.map((w) => w.path)), get(), atStart, this.appliedList,
    );
    for (const key of Object.keys(archivedSessionKeys)) forgetBinding(key);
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
    const activeTab = restoreTabs(set, workspaces, sessions, allSessions, get().bySession, this.appliedList);
    this.restoring = null;
    applySettings(this.deps, settings, thinkingAutoRevision, thinkingDefaultRevision);
    const { providerRevisions } = get();
    await Promise.resolve(ipc.getCliConfig?.())
      .then((config) => {
        if (config && request >= this.appliedEngines) set({ providers: refreshedProviders(get(), engineCurrents(config), providerRevisions) });
      })
      .catch(() => {});
    // A tab may have been archived or the user may have switched during the read.
    const current = get();
    if (activeTab && !current.active) activateTab(automaticTab(current, activeTab));
  };

  readonly refreshSessions: ChatStore["refreshSessions"] = async () => {
    const request = nextCatalogRevision();
    const atStart = this.deps.get().sessions;
    const [sessions, external, archivedSessions] = await Promise.all([
      ipc.listSessions().catch(() => null),
      listExternalSessionMetas(),
      ipc.listArchivedSessions().catch(() => null),
    ]);
    if (!sessions || !archivedSessions || request < this.appliedList) return;
    this.applyList(request, sessions, external, archivedSessions, atStart);
  };

  // A successful engine refresh can supersede an in-flight session refresh.
  // Whoever accepts the catalog must retire archived tabs and their state too.
  private applyList(
    request: number,
    sessions: SessionMeta[],
    external: SessionMeta[],
    archivedSessions: SessionMeta[],
    atStart: SessionMeta[],
    changed?: Set<string>,
    engineUpdate?: Pick<ChatStore, "engines"> & Partial<Pick<ChatStore, "providers">>,
  ) {
    const { get, set, forgetClosedTab } = this.deps;
    this.appliedList = request;
    if (this.restoring) this.restoring.sessions = sessions;
    const sources = this.acceptExternal(request, external);
    const archivedSessionKeys = archivedKeyMap(archivedSessions);
    const merged = withoutArchived(
      preserveNewerSelections(mergeExternalSessions(sessions, sources, get().workspaces.map((w) => w.path)), get(), atStart, request),
      archivedSessionKeys,
    );
    for (const session of archivedSessions) {
      const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
      cancelRefreshCheck(key);
      if (!get().archivedSessionKeys[key]) forgetClosedTab(key);
      clearScopedContributions(set, session.engine, session.sessionId, session.workspacePath);
      const tab = get().openTabs.find((candidate) =>
        sameTab(candidate, session.engine, session.sessionId, session.workspacePath),
      );
      if (tab) dispatchSessionClosed(sessionLifecycleBase(get, tab));
    }
    const { activeArchived, ...next } = reconcileSessions(
      { ...get(), ...engineUpdate }, merged, archivedSessionKeys, engineUpdate?.engines,
    );
    if (!this.restoring) persistTabs(next.openTabs, next.active);
    const defaults = changed?.size && engineUpdate?.providers
      ? defaultProviderUpdates({ ...get(), ...next }, engineUpdate.providers, changed) : {};
    set({ ...engineUpdate, ...next, ...defaults });
    // A restored tab may never have loaded. Activate it through the same path
    // as a manual close, unless a synchronous subscriber already switched.
    if (activeArchived && get().active === next.active) this.deps.activateTab(next.active);
  }

  readonly refreshEngines: ChatStore["refreshEngines"] = async () => {
    const { set, get } = this.deps;
    const request = nextCatalogRevision();
    const { sessions: atStart, providerRevisions } = get();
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
    const s = get();
    const providers = config ? refreshedProviders(s, engineCurrents(config), providerRevisions) : s.providers;
    const changed = new Set(Object.keys(providers).filter(engine => s.providers[engine] !== undefined &&
      canonicalProvider(providers[engine]) !== canonicalProvider(s.providers[engine])));
    const update = { engines, providers };
    if (useList) this.applyList(request, sessions, external, archivedSessions, atStart, changed, update);
    else set({ ...update, ...(changed.size ? defaultProviderUpdates(get(), providers, changed) : {}) });
    ensureUsableEngine(get, engines);
    // A newer list may have been filtered using the previous engine set.
    if (!useList && (previousEngines.length !== engines.length ||
      engines.some((e) => !previousEngines.some((old) => old.id === e.id && old.enabled === e.enabled)))) {
      await get().refreshSessions();
    }
  };
}

/** Config reads are ordered by request id. A successful local edit also
 * invalidates earlier reads for that engine, even after an A → B → A edit. */
function refreshedProviders(
  state: ChatStore,
  providers: ChatStore["providers"],
  atStart: ChatStore["providerRevisions"],
) {
  for (const engine of Object.keys(providers)) {
    if (atStart[engine] !== state.providerRevisions[engine]) providers[engine] = state.providers[engine];
  }
  return providers;
}

/** A scan can observe a write for the previous turn before a newer local
 * pick. Keep its transcript edits, but don't advance that pick's baseline. */
function preserveNewerSelections(rows: SessionMeta[], state: ChatStore, atStart: SessionMeta[], request: number) {
  const previous = state.sessions;
  const keyOf = (row: SessionMeta) => sessionKey(row.engine, row.sessionId, row.workspacePath);
  const saved = new Map(previous.map(row => [keyOf(row), row]));
  const initial = previous === atStart ? undefined : new Map(atStart.map(row => [keyOf(row), row.provider ?? null]));
  return rows.map(row => {
    const key = keyOf(row);
    const prior = saved.get(key);
    const current = state.bySession[key];
    // Native keys can be reused across history sources. Never copy a
    // selector or its clock from the other workspace into this row.
    if ((prior && prior.workspacePath !== row.workspacePath) ||
        (current?.historySource && current.historySource.workspacePath !== row.workspacePath)) return row;
    if ((current?.providerChoice?.committed ?? 0) > request) {
      return { ...row, provider: current.activeProvider, model: prior?.model ?? current.requestedModel, modelStamp: prior?.modelStamp };
    }
    if (row.provider != null) forgetBinding(key);
    const pick = current?.localModelPick;
    if (pick && pickedAfter(pick, request) &&
        (row.provider == null || canonicalProvider(row.provider) === canonicalProvider(pick.provider))) {
      return { ...row, provider: row.provider ?? prior?.provider, model: pick.baseModel, modelStamp: pick.baseStamp };
    }
    if (initial && prior?.provider != null && prior.provider !== row.provider &&
        initial.get(key) === (row.provider ?? null)) {
      return { ...row, provider: prior.provider, model: prior.model, modelStamp: prior.modelStamp };
    }
    if (prior?.modelStamp == null || prior.modelStamp === row.modelStamp ||
        canonicalProvider(prior.provider) !== canonicalProvider(row.provider) ||
        (row.modelStamp != null && BigInt(prior.modelStamp) <= BigInt(row.modelStamp))) return row;
    return { ...row, model: prior.model, modelStamp: prior.modelStamp };
  });
}

/** Both list refresh paths supply next-turn selections. Keep a live request
 * intact, but retire its tab override as soon as persistence takes over. */
function reconcileSessionSelections(
  state: ChatStore,
  sessions: SessionMeta[],
  bySession: ChatStore["bySession"],
) {
  const clearTabModels = new Set<string>();
  for (const meta of sessions) {
    const key = sessionKey(meta.engine, meta.sessionId, meta.workspacePath);
    const current = bySession[key];
    if (!current) continue;
    const provider = meta.provider ?? current.activeProvider ??
      (current.localModelPick && !isRemoteWorkspace(state, meta.workspacePath) ? state.providers[meta.engine] : undefined);
    const pick = outstandingModelPick(current.localModelPick, provider, meta);
    const changed = current.activeProvider != null &&
      canonicalProvider(current.activeProvider) !== canonicalProvider(provider);
    const retired = current.localModelPick && !pick;
    if (changed || retired || (!pick && meta.model != null && current.requestedModel != null &&
        meta.model !== current.requestedModel)) clearTabModels.add(key);
    const model = meta.model ?? (changed || retired ? "" : undefined);
    bySession[key] = {
      ...current,
      localModelPick: pick,
      activeEffort: meta.effort ?? current.activeEffort,
      ...(!current.streaming ? {
        activeProvider: meta.provider ?? current.activeProvider,
        activeModel: pick ? current.activeModel : model ?? current.activeModel,
        requestedModel: pick?.model ?? model ?? current.requestedModel,
        ...(changed ? { reportedModel: null } : {}),
      } : {}),
    };
  }
  return (tab: ActiveSession) => tab.model !== undefined &&
    clearTabModels.has(sessionKey(tab.engine, tab.sessionId, tab.workspacePath))
    ? { ...tab, model: undefined } : tab;
}
