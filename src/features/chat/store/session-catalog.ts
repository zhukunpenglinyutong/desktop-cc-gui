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
import { updatePendingPlanReviews, withoutPendingPlanReviews } from "./plan-review";
import { dropComposerState } from "./attachments";
import { listExternalSessionMetas, setSessionSourcesChangedCallback } from "@/features/plugins/runtime/session-source";
import { dispatchSessionClosed } from "@/features/plugins/runtime/hooks";
import { clearScopedContributions, sessionLifecycleBase } from "./lifecycle";
import { mergeExternalSessions, preserveUnscannedSessions, visibleSessions } from "./session-utils";
import type { ChatStore } from "./types";
import type { StoreGet, StoreSet } from "./context";
import type { AppSettings, PlanReview } from "@/lib/ipc";
import type { SessionDeps } from "./sessions";

// Match the Windows host paths even when the UI runs in a remote browser.
export function windowsAgyWorkspace(tab: ActiveSession, sessions: SessionMeta[]) {
  if (tab.engine !== "agy" || !tab.sessionId || !/^[a-z]:[\\/]/i.test(tab.workspacePath)) {
    return tab.workspacePath;
  }
  const indexed = sessions.find(
    (row) => !row.remote && row.engine === "agy" && row.sessionId === tab.sessionId,
  );
  return indexed?.filePath && /^[a-z]:[\\/]/i.test(indexed.workspacePath)
    ? indexed.workspacePath
    : tab.workspacePath;
}

function syncWindowsAgyTab(tab: ActiveSession, sessions: SessionMeta[]): ActiveSession {
  const workspacePath = windowsAgyWorkspace(tab, sessions);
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

function restoreTabs(
  set: StoreSet,
  workspaces: Workspace[],
  sessions: SessionMeta[],
  allSessions: SessionMeta[],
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
  );
  set({ openTabs: restoredTabs });
  const savedActive = readPersistedActive();
  const persistedActive = savedActive && syncWindowsAgyTab(savedActive, sessions);
  const activeTab =
    persistedActive &&
    restoredTabs.some((t) =>
      sameTab(
        t,
        persistedActive.engine,
        persistedActive.sessionId,
        persistedActive.workspacePath,
      ),
    )
      ? persistedActive
      : (restoredTabs[0] ?? null);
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

function reconcileSessions(
  s: ChatStore,
  sessions: SessionMeta[],
  merged: SessionMeta[],
  archivedSessionKeys: Record<string, true>,
): Partial<ChatStore> {
  const visible = visibleSessions(
    withoutArchived(
      preserveUnscannedSessions(merged, s.sessions, s.bySession),
      archivedSessionKeys,
    ),
    s.engines,
  );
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
  for (const meta of merged) {
    const key = sessionKey(meta.engine, meta.sessionId, meta.workspacePath);
    const current = bySession[key];
    if (!current) continue;
    bySession[key] = {
      ...current,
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
      activeEffort: meta.effort ?? current.activeEffort,
      activeProvider: meta.provider ?? current.activeProvider,
    };
  }
  const survivingTabs = s.openTabs.filter(
    (tab) =>
      tab.sessionId === null ||
      !archivedSessionKeys[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)],
  );
  const syncedTabs = survivingTabs.map((tab) => syncWindowsAgyTab(tab, sessions));
  const openTabs = syncedTabs.some((tab, index) => tab !== survivingTabs[index])
    ? dedupeTabs(syncedTabs)
    : survivingTabs;
  const active =
    s.active?.sessionId &&
    archivedSessionKeys[
      sessionKey(s.active.engine, s.active.sessionId, s.active.workspacePath)
    ]
      ? (openTabs[0] ?? null)
      : s.active && syncWindowsAgyTab(s.active, sessions);
  persistTabs(openTabs, active);
  return {
    sessions: visible,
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
  private listRequest = 0;
  private appliedList = 0;
  private appliedEngines = 0;

  constructor(
    private readonly deps: SessionDeps,
    private readonly subscribe: (changedPlans: Set<string>) => () => void,
  ) {}

  readonly init: ChatStore["init"] = async () => {
    const { set, get, activateTab } = this.deps;
    if (get().initialized) return;
    const { thinkingAutoRevision, thinkingDefaultRevision } = get();
    set({ initialized: true });
    // Remember revisions changed live until the startup database snapshot is applied.
    const changedPlans = new Set<string>();
    const finishTracking = this.subscribe(changedPlans);
    const request = ++this.listRequest;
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
    const external = await listExternalSessionMetas();
    const stale = request < this.appliedList;
    const engines = request < this.appliedEngines ? get().engines : initialEngines;
    const sessions = stale ? get().sessions : initialSessions;
    const archivedSessionKeys = stale ? get().archivedSessionKeys : archivedKeyMap(archivedSessions);
    if (!stale) this.appliedList = request;
    const allSessions = withoutArchived(
      mergeExternalSessions(sessions, external, workspaces.map((w) => w.path)),
      archivedSessionKeys,
    );
    set({
      workspaces,
      workspaceDefaultEngines: settings?.workspaceDefaultEngines ?? {},
      sessions: visibleSessions(allSessions, engines),
      archivedSessionKeys,
      engines,
    });
    applyPendingPlans(this.deps, pendingPlans, changedPlans);
    finishTracking();
    ensureUsableEngine(get, engines);
    const activeTab = restoreTabs(set, workspaces, sessions, allSessions);
    applySettings(this.deps, settings, thinkingAutoRevision, thinkingDefaultRevision);
    await Promise.resolve(ipc.getCliConfig?.())
      .then((config) => {
        if (config && request >= this.appliedEngines) set({ providers: engineCurrents(config) });
      })
      .catch(() => {});
    if (activeTab) activateTab(activeTab);
  };

  readonly refreshSessions: ChatStore["refreshSessions"] = async () => {
    const { set, get, forgetClosedTab } = this.deps;
    const request = ++this.listRequest;
    const [sessions, external, archivedSessions] = await Promise.all([
      ipc.listSessions().catch(() => null),
      listExternalSessionMetas(),
      ipc.listArchivedSessions().catch(() => null),
    ]);
    if (!sessions || !archivedSessions || request < this.appliedList) return;
    this.appliedList = request;
    const archivedSessionKeys = archivedKeyMap(archivedSessions);
    const merged = withoutArchived(
      mergeExternalSessions(sessions, external, get().workspaces.map((w) => w.path)),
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
    set((s) => reconcileSessions(s, sessions, merged, archivedSessionKeys));
  };

  readonly refreshEngines: ChatStore["refreshEngines"] = async () => {
    const { set, get } = this.deps;
    const request = ++this.listRequest;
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
    if (useList) this.appliedList = request;
    set((s) => {
      const keys = useList
        ? archivedKeyMap(archivedSessions)
        : s.archivedSessionKeys;
      return {
        engines,
        archivedSessionKeys: keys,
        ...dropArchivedAttachments(s, keys),
        pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, Object.keys(keys)),
        ...(useList
          ? {
              sessions: visibleSessions(
                withoutArchived(
                  preserveUnscannedSessions(
                    mergeExternalSessions(
                      sessions,
                      external,
                      s.workspaces.map((w) => w.path),
                    ),
                    s.sessions,
                    s.bySession,
                  ),
                  keys,
                ),
                engines,
              ),
            }
          : {}),
        ...(config ? { providers: engineCurrents(config) } : {}),
      };
    });
    ensureUsableEngine(get, engines);
    // A newer list may have been filtered using the previous engine set.
    if (!useList && (previousEngines.length !== engines.length ||
      engines.some((e) => !previousEngines.some((old) => old.id === e.id && old.enabled === e.enabled)))) {
      await get().refreshSessions();
    }
  };
}
