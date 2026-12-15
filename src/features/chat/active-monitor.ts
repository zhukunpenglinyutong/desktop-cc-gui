import { pendingInteractions } from "./pending-interactions";
import { sessionTitle } from "@/lib/session-title";
import { parseDraftSessionKey, sessionKey, type ActiveSession } from "./store/persistence";
import type { ChatStore } from "./store/types";

type MonitorStatus = "permission" | "question" | "plan" | "running";
type StatusByKey = Partial<Record<string, MonitorStatus>>;

interface ActiveMonitorItem {
  key: string;
  engine: string;
  title: string;
  workspacePath: string;
  workspaceName: string;
  status: MonitorStatus;
  retrying: boolean;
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
  for (const key of Object.keys(pendingPlanReviewsByKey ?? {})) statuses[key] = "plan";
  return statuses;
}

export function deriveActiveMonitorItems(
  { sessions, openTabs, pendingPlanReviewsByKey, retryingByKey }: Pick<ChatStore, "sessions" | "openTabs" | "pendingPlanReviewsByKey" | "retryingByKey">,
  statuses: StatusByKey,
  untitled = "",
): ActiveMonitorItem[] {
  if (Object.keys(statuses).length === 0) return [];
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
  for (const session of sessions) {
    add(
      sessionKey(session.engine, session.sessionId, session.workspacePath),
      session,
      sessionTitle(session, untitled),
    );
  }
  // A first turn may still be running when its draft tab is closed.
  for (const key of Object.keys(statuses)) {
    if (items.has(key)) continue;
    const draft = parseDraftSessionKey(key);
    if (draft) add(key, draft, "");
    else {
      const review = pendingPlanReviewsByKey[key]?.[0];
      if (review) add(key, review, "");
    }
  }

  return [...items.values()].sort((a, b) =>
    Number(a.status === "running") - Number(b.status === "running") ||
    a.title.localeCompare(b.title) ||
    a.key.localeCompare(b.key),
  );
}
