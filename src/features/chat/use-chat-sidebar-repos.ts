import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import type { AiChatRepo, AiChatRepoSection } from "@/components/application/ai-chat/ai-chat-sidebar";
import { worktreeMetaOf, type SessionMeta, type Workspace } from "@/lib/ipc";
import { sessionTitle } from "@/lib/session-title";
import { sessionKey, useChatStore, sortedWorkspaceGroups } from "./store";
import { relativeTime } from "./time";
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
>;

function partitionWorkspaces(visibleWorkspaces: Workspace[]) {
  const visibleIds = new Set(visibleWorkspaces.map((w) => w.id));
  const parents: Workspace[] = [];
  const children = new Map<string, Workspace[]>();
  for (const w of visibleWorkspaces) {
    if (w.parentId && visibleIds.has(w.parentId)) {
      const list = children.get(w.parentId) ?? [];
      list.push(w);
      children.set(w.parentId, list);
    } else {
      parents.push(w);
    }
  }
  return {
    parentWorkspaces: [...parents.filter((w) => w.pinned), ...parents.filter((w) => !w.pinned)],
    childrenByParent: children,
  };
}

function useDraftTabs(openTabs: SidebarData["openTabs"]) {
  // Sidebar repos only render pending (sessionId === null) tabs from openTabs.
  // Key them by a primitive string so opening, reordering, or switching real
  // session tabs never invalidates the sidebar's repo/session tree memo.
  const draftTabsKey = useMemo(
    () =>
      openTabs
        .filter((tab) => tab.sessionId === null)
        .map((tab) => `${tab.engine}\0${tab.workspacePath}`)
        .join("\n"),
    [openTabs],
  );
  const draftTabs = useMemo(
    () =>
      draftTabsKey
        ? draftTabsKey.split("\n").map((entry) => {
            const sep = entry.indexOf("\0");
            return { engine: entry.slice(0, sep), workspacePath: entry.slice(sep + 1) };
          })
        : [],
    [draftTabsKey],
  );
  return draftTabs;
}

function useEmptySessions(sessions: SessionMeta[]) {
  // A scan can see just the transcript header before the first turn lands.
  // Remote sources don't report counts. Keep named forks and pinned entries.
  const emptyKeys = useMemo(() => new Set(
    sessions
      .filter((s) => !s.remote && s.messageCount === 0 && !s.pinned && !sessionTitle(s, "") && !s.preview?.trim())
      .map((s) => sessionKey(s.engine, s.sessionId, s.workspacePath)),
  ), [sessions]);
  // Check only cached conversations on stream updates. Changes to the message
  // text must not invalidate the whole sidebar.
  const populatedKeys = useChatStore(useShallow((state) =>
    emptyKeys.size === 0 ? [] : Object.keys(state.bySession).filter(
      (key) => emptyKeys.has(key) && state.bySession[key].messages.length > 0,
    ),
  ));
  return { emptyKeys, populatedKeys };
}

function sessionIndex(
  sessions: SessionMeta[],
  threadStreaming: boolean[],
  threadRetrying: boolean[],
  emptyKeys: Set<string>,
  populatedKeys: string[],
) {
  const hidden = new Set(emptyKeys);
  for (const key of populatedKeys) hidden.delete(key);
  const sorted = sessions.filter((s, i) =>
    threadStreaming[i] || threadRetrying[i] || !hidden.has(sessionKey(s.engine, s.sessionId, s.workspacePath)),
  ).sort((a, b) => {
    if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
    return (b.updatedAt ?? 0) - (a.updatedAt ?? 0);
  });
  const streamingById = new Map<string, boolean>();
  const retryingById = new Map<string, boolean>();
  sessions.forEach((s, i) => {
    if (threadStreaming[i]) streamingById.set(`${s.engine}/${s.sessionId}`, true);
    if (threadRetrying[i]) retryingById.set(`${s.engine}/${s.sessionId}`, true);
  });
  return { sorted, streamingById, retryingById };
}

// Build buckets in display order. A parent with many sibling worktrees should
// not scan every session again for each of those rows.
function indexByPath<T extends { workspacePath: string }>(items: T[]) {
  const result = new Map<string, T[]>();
  for (const item of items) {
    const rows = result.get(item.workspacePath);
    if (rows) rows.push(item);
    else result.set(item.workspacePath, [item]);
  }
  return result;
}

function workspaceThreads(
  index: ReturnType<typeof sessionIndex>,
  draftTabs: ReturnType<typeof useDraftTabs>,
  unseen: SidebarData["unseen"],
  t: TFunction,
) {
  const drafts = indexByPath(draftTabs);
  const sessions = indexByPath(index.sorted);
  const untitled = t("chat.untitledSession");
  return (path: string): AiChatThread[] => [
    ...(drafts.get(path) ?? []).map((tab) => ({
      id: sessionKey(tab.engine, null, tab.workspacePath),
      label: t("chat.newChat"),
      engine: tab.engine,
      time: "",
      isDraft: true,
    })),
    ...(sessions.get(path) ?? []).map((s) => {
      const id = `${s.engine}/${s.sessionId}`;
      return {
        id,
        label: sessionTitle(s, untitled),
        engine: s.engine,
        time: relativeTime(s.updatedAt),
        pinned: s.pinned,
        streaming: index.streamingById.get(id) ?? false,
        retrying: index.retryingById.get(id) ?? false,
        unseen: unseen[id] ?? false,
      };
    }),
  ];
}

function useWorkspaceSections(
  repos: AiChatRepo[],
  parentWorkspaces: Workspace[],
  workspaceGroups: SidebarData["workspaceGroups"],
) {
  // 工作区二级分类: bucket repos by their workspace's group assignment.
  // Ungrouped repos come first (no header), then groups in settings order.
  // Empty groups stay in the tree — the sidebar renders them like populated
  // ones so a freshly created group is visible before it has members.
  const sections: AiChatRepoSection[] | undefined = useMemo(() => {
    const groups = sortedWorkspaceGroups(workspaceGroups);
    if (groups.length === 0) return undefined;
    const groupIds = new Set(groups.map((g) => g.id));
    const ungrouped: AiChatRepo[] = [];
    const byGroup = new Map<string, AiChatRepo[]>();
    parentWorkspaces.forEach((w, index) => {
      const repo = repos[index];
      if (!repo) return;
      const groupId = w.groupId;
      if (groupId && groupIds.has(groupId)) {
        const list = byGroup.get(groupId) ?? [];
        list.push(repo);
        byGroup.set(groupId, list);
      } else {
        ungrouped.push(repo);
      }
    });
    const result: AiChatRepoSection[] = [];
    const pinnedFirst = (items: AiChatRepo[]) => [...items.filter((r) => r.pinned), ...items.filter((r) => !r.pinned)];
    if (ungrouped.length > 0) result.push({ id: null, name: "", repos: pinnedFirst(ungrouped) });
    groups.forEach((group) => {
      result.push({ id: group.id, name: group.name, repos: pinnedFirst(byGroup.get(group.id) ?? []) });
    });
    return result.some((s) => s.id !== null) ? result : undefined;
  }, [repos, parentWorkspaces, workspaceGroups]);
  return sections;
}

function useArchivedRepos(
  workspaces: Workspace[],
  archivedIds: Set<string>,
  workspaceAliases: SidebarData["workspaceAliases"],
) {
  // 已归档 section: archived workspaces in sidebar order, labels resolved
  // with the same alias rule as the main tree. Threads stay hidden — the
  // section exists to unarchive, not to browse.
  const archivedRepos: AiChatRepo[] = useMemo(() => {
    const result: AiChatRepo[] = [];
    for (const w of workspaces) {
      if (!archivedIds.has(w.id)) continue;
      const alias = workspaceAliases[w.id]?.trim();
      result.push({
        id: w.id,
        label: alias || w.name,
        originalLabel: alias ? w.name : undefined,
        threads: [],
      });
    }
    return result;
  }, [workspaces, archivedIds, workspaceAliases]);
  return archivedRepos;
}

export function useChatSidebarRepos(
  data: SidebarData,
  threadStreaming: boolean[],
  threadRetrying: boolean[],
  t: TFunction,
  language: string,
) {
  const {
    openTabs, workspaces, sessions, threadLimit, workspaceGroups, workspaceAliases,
    archivedWorkspaces, unseen,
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
  // Worktree 子工作区：父行在可见集里就挂到父行下，父不可见（已归档/
  // 被移除后残留）时降级为普通顶层行，不丢入口。
  const { parentWorkspaces, childrenByParent } = useMemo(
    () => partitionWorkspaces(visibleWorkspaces),
    [visibleWorkspaces],
  );
  const draftTabs = useDraftTabs(openTabs);
  const { emptyKeys, populatedKeys } = useEmptySessions(sessions);
  const repos: AiChatRepo[] = useMemo(() => {
    const groups = sortedWorkspaceGroups(workspaceGroups);
    const groupIds = new Set(groups.map((group) => group.id));
    const firstWorkspace = parentWorkspaces.find((w) => !w.groupId || !groupIds.has(w.groupId))
      ?? groups.map((group) => parentWorkspaces.find((w) => w.groupId === group.id)).find(Boolean)
      ?? parentWorkspaces[0];
    const index = sessionIndex(sessions, threadStreaming, threadRetrying, emptyKeys, populatedKeys);
    const threadsFor = workspaceThreads(index, draftTabs, unseen, t);
    const buildRepo = (w: Workspace, defaultOpen: boolean): AiChatRepo => {
      // Sidebar alias: a user-set name replaces the folder name in the
      // sidebar only; the original stays on the row tooltip.
      const alias = workspaceAliases[w.id]?.trim();
      const suffix = workspaceLabelSuffix(w.path);
      const meta = worktreeMetaOf(w);
      const children = childrenByParent.get(w.id);
      return {
        id: w.id,
        pinned: w.pinned,
        path: w.path,
        // Worktree 子行的主名是分支名（mockup 场景 1），目录名进 tooltip。
        label: alias || (meta?.branch ?? w.name),
        originalLabel: alias || meta ? w.name : undefined,
        labelSuffix: suffix ?? undefined,
        defaultOpen,
        threadLimit,
        worktree: meta ? {
          branch: meta.branch,
          prNumber: meta.prNumber ?? undefined,
          prTitle: typeof meta.prTitle === "string" ? meta.prTitle.trim() : undefined,
        } : undefined,
        worktrees: children?.map((c) => buildRepo(c, false)),
        threads: threadsFor(w.path),
      };
    };
    return parentWorkspaces.map((w) => buildRepo(w, w.id === firstWorkspace?.id));
  }, [
    parentWorkspaces, childrenByParent, workspaceGroups, workspaceAliases,
    sessions, emptyKeys, populatedKeys, draftTabs, threadLimit,
    threadStreaming, threadRetrying, unseen, language, uiHooks, t,
  ]);
  const sections = useWorkspaceSections(repos, parentWorkspaces, workspaceGroups);
  const archivedRepos = useArchivedRepos(workspaces, archivedIds, workspaceAliases);
  return { repos, sections, archivedRepos, archivedIds, visibleWorkspaces };
}
