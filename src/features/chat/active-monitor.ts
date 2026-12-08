import type { Message } from "@/lib/ipc";
import { parseDraftSessionKey, sessionKey, type ActiveSession } from "./store/persistence";
import { isPlanReviewPending } from "./store/plan-review";
import type { SessionState } from "./store/stream";
import type { ChatStore } from "./store/types";

type AwaitingStatus = "permission" | "question" | "plan";
type MonitorStatus = AwaitingStatus | "running";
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

function awaitingStatus(messages: Message[], resume: string | null): AwaitingStatus | undefined {
  let pendingGrant = false;
  let pendingQuestion: "permission" | "question" | undefined;
  for (const message of messages) {
    if (isPlanReviewPending(message.planReview, resume)) return "plan";
    if (message.role === "question" && message.question?.status === "pending") {
      if (message.question.permission) pendingQuestion = "permission";
      else pendingQuestion ??= "question";
    }
    if (message.role === "grant" && message.grant?.status === "pending") pendingGrant = true;
  }
  // The composer shows plan reviews first, then interactive requests. A grant
  // card stays actionable even if the CLI carried on with the turn.
  return pendingQuestion ?? (pendingGrant ? "permission" : undefined);
}

// Histories are immutable. Only scan the changed history on a stream flush,
// and release its cache entry when the history itself is collected.
const awaitingByHistory = new WeakMap<
  Message[],
  { resume: string | null; status: AwaitingStatus | undefined }
>();

function cachedAwaitingStatus({ messages, planReviewResume }: SessionState) {
  const cached = awaitingByHistory.get(messages);
  if (cached && cached.resume === planReviewResume) return cached.status;
  const status = awaitingStatus(messages, planReviewResume);
  awaitingByHistory.set(messages, { resume: planReviewResume, status });
  return status;
}

/** The status values stay shallow-equal while only message text is streaming. */
export function selectActiveMonitorStatuses({
  bySession,
  streamingByKey,
}: Pick<ChatStore, "bySession" | "streamingByKey">): StatusByKey {
  const statuses: StatusByKey = {};
  for (const key of Object.keys(streamingByKey)) statuses[key] = "running";
  for (const [key, session] of Object.entries(bySession)) {
    const awaiting = cachedAwaitingStatus(session);
    if (awaiting) statuses[key] = awaiting;
    else if (session.streaming) statuses[key] = "running";
  }
  return statuses;
}

export function deriveActiveMonitorItems(
  { sessions, openTabs, retryingByKey }: Pick<ChatStore, "sessions" | "openTabs" | "retryingByKey">,
  statuses: StatusByKey,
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
      session.customTitle || session.title,
    );
  }
  // A first turn may still be running when its draft tab is closed.
  for (const key of Object.keys(statuses)) {
    if (items.has(key)) continue;
    const draft = parseDraftSessionKey(key);
    if (draft) add(key, draft, "");
  }

  return [...items.values()].sort((a, b) =>
    Number(a.status === "running") - Number(b.status === "running") ||
    a.title.localeCompare(b.title) ||
    a.key.localeCompare(b.key),
  );
}
