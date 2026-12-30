import { pendingInteractions } from "./pending-interactions";
import { sessionTitle } from "@/lib/session-title";
import { parseDraftSessionKey, sessionKey, type ActiveSession } from "./store/persistence";
import type { ChatStore } from "./store/types";
import { catalogCollisionKeys, matchesHistorySource, sessionsByKey } from "./store/session-utils";

type MonitorStatus = "permission" | "question" | "plan" | "running";
export type StatusByKey = Partial<Record<string, MonitorStatus>>;

interface ActiveMonitorItem {
  key: string;
  engine: string;
  title: string;
  workspacePath: string;
  workspaceName: string;
  status: MonitorStatus;
  retrying: boolean;
}

export interface CompletedMonitorItem {
  key: string;
  engine: string;
  title: string;
  workspacePath: string;
  workspaceName: string;
  failed: boolean;
}

/** The status values stay shallow-equal while only message text is streaming. */
export function selectActiveMonitorStatuses({
  bySession,
  pendingPlanReviewsByKey,
  streamingByKey,
}: Pick<ChatStore, "bySession" | "pendingPlanReviewsByKey" | "streamingByKey">): StatusByKey {
  const statuses: StatusByKey = {};
  for (const key of Object.keys(streamingByKey)) statuses[key] = "running";
  for (const [key, session] of Object.entries(bySession)) {
    const { question, hasDirectoryGrant } = pendingInteractions(session.messages);
    const prompt = question?.message.question;
    if (prompt) statuses[key] = prompt.permission || prompt.kind === "permission" ? "permission" : "question";
    else if (hasDirectoryGrant) statuses[key] = "permission";
    else if (session.streaming) statuses[key] = "running";
  }
  for (const key of Object.keys(pendingPlanReviewsByKey)) statuses[key] = "plan";
  return statuses;
}

export function deriveActiveMonitorItems(
  { sessions, openTabs, pendingPlanReviewsByKey, retryingByKey }: Pick<ChatStore, "sessions" | "openTabs" | "pendingPlanReviewsByKey" | "retryingByKey">,
  statuses: StatusByKey,
  untitled = "",
): ActiveMonitorItem[] {
  const keys = Object.keys(statuses);
  if (!keys.length) return [];
  const items = new Map<string, ActiveMonitorItem>();
  const add = (key: string, { engine, workspacePath }: Pick<ActiveSession, "engine" | "workspacePath">, title: string) => {
    const status = statuses[key];
    if (!status) return;
    items.set(key, {
      key,
      engine,
      title,
      workspacePath,
      workspaceName: workspacePath.split(/[\\/]/).filter(Boolean).at(-1) ?? workspacePath,
      status,
      retrying: status === "running" && retryingByKey[key] === true,
    });
  };
  // Tabs bridge the gap before a new native session reaches the index.
  // Indexed metadata wins when present, including user-set titles.
  for (const tab of openTabs) add(sessionKey(tab.engine, tab.sessionId, tab.workspacePath), tab, "");
  const index = sessionsByKey(sessions);
  for (const key of keys) {
    const session = index.get(key);
    if (session) add(key, session, sessionTitle(session, untitled));
    if (items.has(key)) continue;
    // A first turn may still be running when its draft tab is closed.
    const draft = parseDraftSessionKey(key);
    if (draft) add(key, draft, "");
    else {
      const review = pendingPlanReviewsByKey[key]?.[0];
      if (review) add(key, review, "");
    }
  }

  // Distinct ids can collate equally (e.g. composed and decomposed é).
  // Only those ties need the original tabs → catalog → fallback order.
  function originalOrder(key: string) {
    const matches = (s: Pick<ActiveSession, "engine" | "sessionId" | "workspacePath">) =>
      sessionKey(s.engine, s.sessionId, s.workspacePath) === key;
    const tab = openTabs.findIndex(matches);
    if (tab >= 0) return tab;
    const row = sessions.findIndex(matches);
    return openTabs.length + (row < 0 ? sessions.length : row);
  }
  return [...items.values()].sort((a, b) =>
    Number(a.status === "running") - Number(b.status === "running") ||
    a.title.localeCompare(b.title) ||
    a.key.localeCompare(b.key) ||
    originalOrder(a.key) - originalOrder(b.key),
  );
}

/** Unread finished sessions (completed or failed) carry the sidebar's `unseen`
 *  flag; sessions back in an active state stay in ActiveMonitor. */
export function deriveCompletedMonitorItems(
  {
    sessions,
    openTabs = [],
    bySession = {},
    unseen,
    unseenErrors = {},
    workspaces = [],
    archivedWorkspaces = [],
    initialized = false,
  }: Pick<ChatStore, "sessions" | "unseen"> &
    Partial<
      Pick<
        ChatStore,
        "openTabs" | "bySession" | "unseenErrors" | "workspaces" | "archivedWorkspaces" | "initialized"
      >
    >,
  statuses: StatusByKey = {},
  untitled = "",
): CompletedMonitorItem[] {
  let hasUnseen = false;
  for (const key in unseen) {
    if (unseen[key]) {
      hasUnseen = true;
      break;
    }
  }
  if (!hasUnseen) return [];
  const enforceRegistered = initialized || workspaces.length > 0;
  const archivedIds = archivedWorkspaces.length > 0 ? new Set(archivedWorkspaces) : null;
  const archivedPaths = new Set<string>();
  const registeredPaths = new Set<string>();
  for (const w of workspaces) {
    registeredPaths.add(w.path);
    if (archivedIds?.has(w.id)) archivedPaths.add(w.path);
  }
  const collisions = catalogCollisionKeys(sessions);
  const openTabByKey = new Map<string, ActiveSession>();
  for (const tab of openTabs) {
    if (!tab.sessionId) continue;
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    if (!openTabByKey.has(key)) openTabByKey.set(key, tab);
  }
  const byKey = new Map<string, CompletedMonitorItem & { updatedAt: number }>();
  for (const s of sessions) {
    const key = sessionKey(s.engine, s.sessionId, s.workspacePath);
    if (!unseen[key] || statuses[key]) continue;
    // When multiple workspaces share one engine/sessionId, never guess by list
    // order: attribute the unread mark to the recorded historySource (or open
    // tab) that actually ran it.
    const source = bySession[key]?.historySource;
    if (source && !matchesHistorySource(s, source)) continue;
    if (!source && collisions.has(key)) {
      const tab = openTabByKey.get(key);
      if (tab && tab.workspacePath !== s.workspacePath) continue;
    }
    if (archivedPaths.has(s.workspacePath)) continue;
    if (enforceRegistered && !registeredPaths.has(s.workspacePath)) continue;
    if (byKey.has(key)) continue;
    byKey.set(key, {
      key,
      engine: s.engine,
      title: sessionTitle(s, untitled),
      workspacePath: s.workspacePath,
      workspaceName: s.workspacePath.split(/[\\/]/).filter(Boolean).at(-1) ?? s.workspacePath,
      failed: unseenErrors[key] === true,
      updatedAt: s.updatedAt ?? 0,
    });
  }
  // Open formal tabs bridge the gap before a new native session reaches the catalog.
  for (const tab of openTabs) {
    if (!tab.sessionId) continue;
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    if (!unseen[key] || statuses[key] || byKey.has(key)) continue;
    const source = bySession[key]?.historySource;
    if (source && source.workspacePath !== tab.workspacePath) continue;
    if (archivedPaths.has(tab.workspacePath)) continue;
    if (enforceRegistered && !registeredPaths.has(tab.workspacePath)) continue;
    byKey.set(key, {
      key,
      engine: tab.engine,
      title: untitled,
      workspacePath: tab.workspacePath,
      workspaceName: tab.workspacePath.split(/[\\/]/).filter(Boolean).at(-1) ?? tab.workspacePath,
      failed: unseenErrors[key] === true,
      updatedAt: 0,
    });
  }
  return [...byKey.values()]
    .sort((a, b) =>
      b.updatedAt - a.updatedAt ||
      a.title.localeCompare(b.title) ||
      a.key.localeCompare(b.key),
    )
    .map(({ updatedAt: _updatedAt, ...item }) => item);
}
