"use client";

import { useTranslation } from "react-i18next";
import type { AiChatRepo } from "@/components/application/ai-chat/sidebar-types";
import { cx } from "@/utils/cx";
import { threadMatchesEngines } from "@/components/application/ai-chat/session-engine-filter";

/** Streaming/unseen status dot on a thread row; renders nothing when the
 *  thread is neither streaming nor waiting to be seen. */
export function ThreadStatusDot({
  streaming,
  retrying,
  unseen,
}: {
  streaming: boolean;
  retrying: boolean;
  unseen: boolean;
}) {
  const { t } = useTranslation();
  if (streaming) {
    return (
      <span
        className={cx(
          "sidebar-thread-status sidebar-thread-status-processing",
          retrying && "sidebar-thread-status-retrying",
        )}
        role="status"
        aria-label={t("chat.sessionRunning")}
        title={t("chat.sessionRunning")}
      />
    );
  }
  if (unseen) {
    return (
      <span
        className="sidebar-thread-status sidebar-thread-status-unseen"
        aria-label={t("chat.sessionUnseen")}
        title={t("chat.sessionUnseen")}
      />
    );
  }
  return null;
}

/** Aggregate run state of every session a workspace owns, worktree
 *  descendants included: breathing when any turn streams, static when every
 *  streaming turn is in provider backoff. */
export function aggregateRunState(repo: AiChatRepo): { running: boolean; retrying: boolean } {
  let running = false;
  let allRetrying = true;
  const visit = (node: AiChatRepo) => {
    for (const thread of node.threads) {
      if (!thread.streaming) continue;
      running = true;
      if (!thread.retrying) allRetrying = false;
    }
    node.worktrees?.forEach(visit);
  };
  visit(repo);
  return { running, retrying: running && allRetrying };
}

/** Any session of the workspace or its worktree descendants passes the
 *  engine filter: a parent whose matches all live in worktrees stays lit. */
export function hasEngineMatch(repo: AiChatRepo, hidden: readonly string[]): boolean {
  return (
    repo.threads.some((thread) => threadMatchesEngines(thread, hidden)) ||
    (repo.worktrees ?? []).some((child) => hasEngineMatch(child, hidden))
  );
}
