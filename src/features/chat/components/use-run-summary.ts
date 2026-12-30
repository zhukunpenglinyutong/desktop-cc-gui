import { useEffect, useMemo, useRef } from "react";
import { useCoalescedValue } from "@/hooks/use-throttled";
import { useGitStore } from "@/features/git/store";
import type { GitStatus, Message } from "@/lib/ipc";
import { useChatStore } from "../store";
import { deriveAgentTaskSteps, deriveEditedFiles, deriveTodoList, sameSummaryHistory } from "./agent-task-steps";
import { createEditLineStatsBuilder, type EditLineStat } from "./edit-line-stats";

const EMPTY_MESSAGES: Message[] = [];

/** A status summary does not need a per-token cadence; see the coalescing
 *  note at the message subscriptions. */
const STRIP_REFRESH_MS = 250;

/** Same shape as the session-derived stat; the two sources are interchangeable
 * at the render layer. */
type FileStat = EditLineStat;

function normalizeSlashes(path: string): string {
  return path.replace(/\\/g, "/");
}

/** Line stats for the session-edited files. The session's own edit payloads
 * are authoritative: git status misses gitignored targets (`.omp/**`),
 * non-repo workspaces and files already committed mid-session, which is why
 * the pill used to show no numbers at all. Git status is the fallback for
 * files the transcript recorded without usable args. One file may appear in
 * several git status lists (staged + unstaged) — take the per-side max
 * instead of double-counting. `total` is null only when no file resolved a
 * stat from either source, so stats stay hidden rather than showing zeros. */
function collectFileStats(
  files: string[],
  sessionStats: Map<string, FileStat>,
  status: GitStatus | undefined,
): { perFile: Map<string, FileStat>; total: FileStat | null } {
  const perFile = new Map<string, FileStat>();
  const byRel = new Map<string, FileStat>();
  for (const entry of status
    ? [...status.staged, ...status.unstaged, ...status.untracked]
    : []) {
    const rel = normalizeSlashes(entry.path);
    const prev = byRel.get(rel);
    byRel.set(rel, {
      additions: Math.max(prev?.additions ?? 0, entry.additions ?? 0),
      deletions: Math.max(prev?.deletions ?? 0, entry.deletions ?? 0),
    });
  }
  const total: FileStat = { additions: 0, deletions: 0 };
  let matched = false;
  for (const file of files) {
    const stat = sessionStats.get(file) ?? byRel.get(normalizeSlashes(file));
    if (!stat) continue;
    matched = true;
    perFile.set(file, stat);
    total.additions += stat.additions;
    total.deletions += stat.deletions;
  }
  return { perFile, total: matched ? total : null };
}

export function useRunSummary(sessionKey: string, engine: string, workspacePath: string) {
  const liveMessages = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.messages ?? EMPTY_MESSAGES) : EMPTY_MESSAGES,
  );
  const liveSubagentHistory = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.subagentHistory ?? EMPTY_MESSAGES) : EMPTY_MESSAGES,
  );
  const streaming = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.streaming ?? false) : false,
  );
  // Every fold below walks the whole loaded session. Stream flushes replace
  // the array per frame, so the summary republishes at most four times a
  // second instead of re-reading a long transcript on every token.
  // Keyed by session: switching tabs shows the new session at once instead of
  // the previous session's summary for up to one refresh window.
  const messages = useCoalescedValue(
    liveMessages,
    STRIP_REFRESH_MS,
    sameSummaryHistory,
    sessionKey,
  );
  const subagentHistory = useCoalescedValue(
    liveSubagentHistory,
    STRIP_REFRESH_MS,
    sameSummaryHistory,
    sessionKey,
  );
  const allHistory = useMemo(
    () => (subagentHistory.length ? [...subagentHistory, ...messages] : messages),
    [subagentHistory, messages],
  );
  const steps = useMemo(
    () => deriveAgentTaskSteps(allHistory, streaming, engine),
    [allHistory, streaming, engine],
  );
  const files = useMemo(() => deriveEditedFiles(messages, workspacePath), [messages, workspacePath]);
  const todos = useMemo(() => deriveTodoList(allHistory), [allHistory]);
  const buildEditLineStats = useMemo(() => createEditLineStatsBuilder(workspacePath), [sessionKey, workspacePath]);
  const sessionStats = useMemo(() => buildEditLineStats(messages), [buildEditLineStats, messages]);

  // git line stats are the fallback for files the session recorded without an
  // edit payload; force-refresh only when THIS session's turn just settled
  // (streaming: true -> false). Tab switches stay on the git store's 30s TTL.
  const gitStatus = useGitStore((s) =>
    workspacePath ? s.statusByWorkspace[workspacePath] : undefined,
  );
  const refreshGit = useGitStore((s) => s.refresh);
  const prevTurnRef = useRef({ sessionKey, streaming });
  useEffect(() => {
    const prev = prevTurnRef.current;
    prevTurnRef.current = { sessionKey, streaming };
    if (!workspacePath || files.length === 0) return;
    const justSettled = prev.sessionKey === sessionKey && prev.streaming && !streaming;
    void refreshGit(workspacePath, justSettled).catch(() => undefined);
  }, [sessionKey, workspacePath, streaming, files.length, refreshGit]);
  const { perFile, total } = useMemo(
    () => collectFileStats(files, sessionStats, gitStatus),
    [files, sessionStats, gitStatus],
  );
  return { streaming, steps, todos, files, perFile, total, messages, workspacePath };
}

export type RunSummary = ReturnType<typeof useRunSummary>;
