import { pendingInteractions } from "./pending-interactions";
import type { ChatStore } from "./store/types";

type MonitorStatus = "permission" | "question" | "plan" | "running";

/** Stable status values while reply text streams or pending cards settle. */
export function selectActiveMonitorStatuses({
  bySession, streamingByKey, pendingPlanReviewsByKey,
}: Pick<ChatStore, "bySession" | "streamingByKey"> & {
  pendingPlanReviewsByKey?: Record<string, unknown>;
}): Partial<Record<string, MonitorStatus>> {
  const statuses: Partial<Record<string, MonitorStatus>> = {};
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
