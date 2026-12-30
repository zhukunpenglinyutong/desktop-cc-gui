import { catalogCollisionKeys, catalogThreadId, matchesHistorySource, sessionsByKey } from "./store/session-utils";
import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import type { AiChatRepo, AiChatRepoSection } from "@/components/application/ai-chat/ai-chat-sidebar";
import { worktreeMetaOf, type SessionMeta, type Workspace } from "@/lib/ipc";
import { sessionTitle } from "@/lib/session-title";
import { sessionKey, useChatStore, sortedWorkspaceGroups } from "./store";
import { useWorkspaceUIHooks, workspaceLabelSuffix } from "./workspace-ui-bridge";
import type { ChatStore } from "./store";
import type { AiChatThread } from "@/components/application/ai-chat/sidebar-types";
import type { TFunction } from "i18next";

type SidebarData = Pick<ChatStore,
  | "openTabs"
  | "workspaces"
  | "sessions"
  | "threadLimit"
  | "workspaceGroups"
  | "workspaceAliases"
  | "archivedWorkspaces"
  | "unseen"
  | "streamingByKey"
  | "retryingByKey"
>;

function bucket<T>(map: Map<string, T[]>, key: string) {
  const existing = map.get(key);
  if (existing) return existing;
  const created: T[] = [];
  map.set(key, created);
  return created;
}

// Only catalog, locale or membership changes rebuild this index. An opening
// scan may see just the header. Keep pinned, named and remote sessions.
function indexThreads(
  sessions: SessionMeta[], drafts: SidebarData["openTabs"], hidden: Set<string>, t: TFunction,
) {
  const rows = new Map<string, AiChatThread[]>();
  const positions = new Map<string, { path: string; index: number }[]>();
  const untitled = t("chat.untitledSession");
  for (const { engine, workspacePath } of drafts) {
    bucket(rows, workspacePath).push({
      id: sessionKey(engine, null, workspacePath), label: t("chat.newChat"), engine, time: "", isDraft: true,
    });
  }
  // Also the search palette's order. Alternative orders are local to the
  // sidebar lists, so they cannot change which matches make the search cap.
  const ordered = sessions.slice().sort((a, b) => {
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
    return (b.updatedAt ?? 0) - (a.updatedAt ?? 0);
  });
  const index = sessionsByKey(sessions);
  for (const session of ordered) {
    const { engine, sessionId, workspacePath, pinned, updatedAt } = session;
    const id = catalogThreadId(index, sessionKey(engine, sessionId, workspacePath), workspacePath);
    if (hidden.has(id)) continue;
    const threads = bucket(rows, workspacePath);
    bucket(positions, id).push({ path: workspacePath, index: threads.length });
    threads.push({
      id, engine, pinned, label: sessionTitle(session, untitled), time: updatedAt, createdAt: session.createdAt,
      streaming: false, retrying: false, unseen: false,
    });
  }
  return { rows, positions };
}

function isEmpty(s: SessionMeta) {
  return !s.remote && s.messageCount === 0 && !s.pinned && !sessionTitle(s, "") && !s.preview?.trim();
}

// Apply sparse activity to an immutable, idle catalog. A disappearing flag
// automatically restores the base row. Never patch a previous render's array.
function withActivity(
  { rows, positions }: ReturnType<typeof indexThreads>,
  { streamingByKey, retryingByKey, unseen }: SidebarData,
  owners: Map<string, string>,
) {
  const active = new Set([...Object.keys(streamingByKey), ...Object.keys(retryingByKey), ...Object.keys(unseen)]);
  const changed = new Map<string, AiChatThread[]>();
  for (const id of active) {
    const streaming = streamingByKey[id] === true;
    const retrying = retryingByKey[id] === true;
    if (!streaming && !retrying && !unseen[id]) continue;
    for (const { path, index } of positions.get(owners.get(id) ?? id) ?? []) {
      let threads = changed.get(path);
      if (!threads) {
        threads = rows.get(path)!.slice();
        changed.set(path, threads);
      }
      threads[index] = { ...threads[index], streaming, retrying, unseen: unseen[id] ?? false };
    }
  }
  return (path: string) => changed.get(path) ?? rows.get(path) ?? [];
}

function useThreads(data: SidebarData, t: TFunction, language: string) {
  const { sessions, openTabs, streamingByKey, retryingByKey, unseen } = data;
  // Opening a real session tab doesn't change the draft list or the catalog.
  const drafts = useShallow((tabs: SidebarData["openTabs"]) =>
    tabs.filter(tab => tab.sessionId === null),
  )(openTabs);
  const index = sessionsByKey(sessions);
  const collisions = catalogCollisionKeys(sessions);
  const empty = useMemo(() => new Set(sessions.filter(isEmpty).map(s =>
    catalogThreadId(index, sessionKey(s.engine, s.sessionId, s.workspacePath), s.workspacePath),
  )), [sessions, index]);
  // A live key can own at most one catalog row. Unattributed activity must
  // neither light up both rows nor reveal an unrelated empty local file.
  const owners = useChatStore(useShallow(s => {
    const result = new Map<string, string>();
    for (const key of collisions) {
      const source = s.bySession[key]?.historySource;
      if (!source) continue;
      const id = catalogThreadId(index, key, source.workspacePath);
      const row = index.get(id);
      if (row && matchesHistorySource(row, source)) result.set(key, id);
    }
    return result;
  }));
  // A stream flush should only examine the open histories, even if the
  // scanner found thousands of header-only files.
  const revealed = useChatStore(useShallow(s => empty.size ? [
    ...Object.keys(s.bySession).filter(key => s.bySession[key].messages.length),
    ...Object.keys(s.streamingByKey), ...Object.keys(s.retryingByKey),
  ].map(key => owners.get(key) ?? key).filter(key => empty.has(key)) : []));
  const catalog = useMemo(() => {
    const hidden = new Set(empty);
    for (const id of revealed) hidden.delete(id);
    return indexThreads(sessions, drafts, hidden, t);
  }, [sessions, drafts, empty, revealed, t, language]);
  return useMemo(() => withActivity(catalog, data, owners), [catalog, streamingByKey, retryingByKey, unseen, owners]);
}

function partitionWorkspaces(workspaces: Workspace[], groups: SidebarData["workspaceGroups"]) {
  const ids = new Set(workspaces.map(w => w.id));
  const parents: Workspace[] = [];
  const children = new Map<string, Workspace[]>();
  for (const w of workspaces) {
    // A worktree whose parent is archived or removed becomes a top-level row.
    if (w.parentId && ids.has(w.parentId)) bucket(children, w.parentId).push(w);
    else parents.push(w);
  }
  const ordered = [...parents.filter(w => w.pinned), ...parents.filter(w => !w.pinned)];
  const sections: AiChatRepoSection[] = sortedWorkspaceGroups(groups).map(({ id, name }) => ({
    id, name, repos: [],
  }));
  const byGroup = new Map(sections.map(section => [section.id, section.repos]));
  const ungrouped: AiChatRepo[] = [];
  return { ordered, children, sections, byGroup, ungrouped };
}

export function useChatSidebarRepos(
  data: SidebarData,
  t: TFunction,
  language: string,
) {
  const {
    workspaces, threadLimit, workspaceGroups, workspaceAliases,
    archivedWorkspaces,
  } = data;
  // Archived workspaces hide from the main tree; everything else (group
  // bucketing, ordering, aliases) works on the visible subset.
  const archivedIds = useMemo(() => new Set(archivedWorkspaces), [archivedWorkspaces]);
  // 订阅插件桥:插件 activate/热重载换 hooks 后,侧栏徽标随之重算。
  const uiHooks = useWorkspaceUIHooks();
  const visibleWorkspaces = useMemo(
    () => workspaces.filter((w) => !archivedIds.has(w.id)),
    [workspaces, archivedIds],
  );
  const archivedRepos = useMemo(() => workspaces.filter(w => archivedIds.has(w.id)).map(w => {
    const alias = workspaceAliases[w.id]?.trim();
    return { id: w.id, label: alias || w.name, originalLabel: alias ? w.name : undefined, threads: [] };
  }), [workspaces, archivedIds, workspaceAliases]);
  const threadsFor = useThreads(data, t, language);
  const tree = useMemo(() => {
    const { ordered, children, sections, byGroup, ungrouped } = partitionWorkspaces(
      visibleWorkspaces, workspaceGroups,
    );
    const buildRepo = (w: Workspace): AiChatRepo => {
      // Sidebar alias: a user-set name replaces the folder name in the
      // sidebar only; the original stays on the row tooltip.
      const alias = workspaceAliases[w.id]?.trim();
      const suffix = workspaceLabelSuffix(w.path);
      const meta = worktreeMetaOf(w);
      return {
        id: w.id,
        pinned: w.pinned,
        path: w.path,
        // Worktree 子行的主名是分支名（mockup 场景 1），目录名进 tooltip。
        label: alias || (meta?.branch ?? w.name),
        originalLabel: alias || meta ? w.name : undefined,
        labelSuffix: suffix ?? undefined,
        defaultOpen: false,
        threadLimit,
        worktree: meta ? {
          branch: meta.branch,
          prNumber: meta.prNumber ?? undefined,
          prTitle: typeof meta.prTitle === "string" ? meta.prTitle.trim() : undefined,
        } : undefined,
        worktrees: children.get(w.id)?.map(buildRepo),
        threads: threadsFor(w.path),
      };
    };
    // The one pinned-first traversal also orders each section. Keep empty
    // named groups and use the first nonempty section for initial expansion.
    const repos = ordered.map(w => {
      const repo = buildRepo(w);
      const group = w.groupId ? byGroup.get(w.groupId) : undefined;
      (group ?? ungrouped).push(repo);
      return repo;
    });
    if (ungrouped.length && sections.length) sections.unshift({ id: null, name: "", repos: ungrouped });
    const first = sections.find(section => section.repos.length)?.repos[0] ?? repos[0];
    if (first) first.defaultOpen = true;
    return { repos, sections: sections.length ? sections : undefined };
  }, [visibleWorkspaces, workspaceGroups, workspaceAliases, threadLimit, threadsFor, uiHooks]);
  return { ...tree, archivedRepos, archivedIds, visibleWorkspaces };
}
