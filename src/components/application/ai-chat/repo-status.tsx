"use client";

import { useTranslation } from "react-i18next";
import type { AiChatRepo } from "@/components/application/ai-chat/sidebar-types";
import { cx } from "@/utils/cx";
import { threadMatchesEngines } from "@/components/application/ai-chat/session-engine-filter";

/** Sidebar rows and tabs share activity dots. An unread tab notice has
 * lower priority than a running turn or unseen activity. */
export function ThreadStatusDot({
  streaming,
  retrying,
  unseen,
  unread,
}: {
  streaming: boolean;
  retrying?: boolean;
  unseen?: boolean;
  unread?: string;
}) {
  const { t } = useTranslation();
  if (streaming) {
    const label = t("chat.sessionRunning");
    return (
      <span
        className={cx(
          "sidebar-thread-status sidebar-thread-status-processing",
          retrying && "sidebar-thread-status-retrying",
        )}
        role="status"
        aria-label={label}
        title={label}
      />
    );
  }
  if (unseen) {
    const label = t("chat.sessionUnseen");
    return (
      <span
        className="sidebar-thread-status sidebar-thread-status-unseen"
        aria-label={label}
        title={label}
      />
    );
  }
  if (unread) {
    return (
      <span
        className="size-1.5 shrink-0 rounded-full bg-accent-500"
        role="status"
        aria-label={unread}
        title={unread}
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
