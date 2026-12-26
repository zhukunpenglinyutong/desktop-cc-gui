import { useCallback, useEffect, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import type { ComposerInputHandle } from "@/components/application/ai-chat/ai-chat-composer";
import { useBrowserStore } from "@/features/browser/store";
import { useFilesStore } from "@/features/files/store";
import { useMissionStore } from "@/features/mission/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import type { AiChatRepo, AiChatRepoSection, ThreadAction } from "@/components/application/ai-chat/ai-chat-sidebar";
import { ARCHIVED_SECTION_ID } from "@/components/application/ai-chat/use-sidebar-state";
import { copyText } from "@/lib/clipboard";
import { errorText } from "@/lib/errors";
import { ipc, worktreeMetaOf, type SessionMeta, type Workspace } from "@/lib/ipc";
import { isWeb, pickDirectories } from "@/lib/platform";
import { recentPointerAnchor } from "@/lib/pointer-anchor";
import { sessionTitle } from "@/lib/session-title";
import { resolveExportTargetByIdentity } from "./export-target";
import { parseDraftSessionKey, sessionKey, useChatStore, sortedWorkspaceGroups } from "./store";
import { claudeResumeCommand } from "./claude-resume-command";
import { captureCenterSelection, dismissCenterSurfaces } from "./center-surfaces";
import { focusComposerWhenVisible } from "./focus-composer";
import { sessionFromThreadId } from "./split/store";
import { relativeTime } from "./time";
import { useWorkspaceUIHooks, workspaceLabelSuffix } from "./workspace-ui-bridge";
import type { ChatPageDialog } from "./ChatPageDialogs";

/** Absolute path of the file holding a session's history. Remote rows give
 *  the path inside their environment; OpenCode db rows carry a virtual
 *  `<db>\u001f<sessionId>` address (Rust `opencode_db_session_path`) whose
 *  real file is the shared database. */
export function sessionFileLocation(session: SessionMeta): string {
  if (session.remote) return session.remotePath ?? "";
  return session.filePath.split("\u001f")[0] ?? "";
}

/** Sidebar data and actions: the workspace/thread repo list plus thread
 * selection, pin/rename/delete dispatch, workspace add/remove/reorder, and
 * the new-chat entries. */
export function useChatSidebar({
  sessionById,
  threadStreaming,
  threadRetrying,
  collapseSidebarOnMobile,
  composerInputRef,
  setDialog,
}: {
  sessionById: Map<string, SessionMeta>;
  threadStreaming: boolean[];
  threadRetrying: boolean[];
  collapseSidebarOnMobile: () => void;
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
  setDialog: (dialog: ChatPageDialog) => void;
}) {
  const { t, i18n } = useTranslation();
  const { active, openTabs, workspaces, sessions, threadLimit, workspaceGroups, workspaceAliases, archivedWorkspaces, unseen } = useChatStore(
    useShallow((s) => ({
      active: s.active,
      openTabs: s.openTabs,
      workspaces: s.workspaces,
      sessions: s.sessions,
      threadLimit: s.threadLimit,
      workspaceGroups: s.workspaceGroups,
      workspaceAliases: s.workspaceAliases,
      archivedWorkspaces: s.archivedWorkspaces,
      unseen: s.unseen,
    })),
  );
  // Store actions are stable references — one shallow subscription for all.
  const { selectSession, reloadSession, startNewChat, addWorkspaces, reorderWorkspaces, setWorkspacePinned, pinSession, archiveSession, setWorkspaceArchived, assignWorkspaceGroup, createWorkspaceGroup, focusTab, closeTab } =
    useChatStore(
      useShallow((s) => ({
        selectSession: s.selectSession,
        reloadSession: s.reloadSession,
        startNewChat: s.startNewChat,
        addWorkspaces: s.addWorkspaces,
        reorderWorkspaces: s.reorderWorkspaces,
        setWorkspacePinned: s.setWorkspacePinned,
        pinSession: s.pinSession,
        archiveSession: s.archiveSession,
        setWorkspaceArchived: s.setWorkspaceArchived,
        assignWorkspaceGroup: s.assignWorkspaceGroup,
        createWorkspaceGroup: s.createWorkspaceGroup,
        focusTab: s.focusTab,
        closeTab: s.closeTab,
      })),
    );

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
  const { parentWorkspaces, childrenByParent } = useMemo(() => {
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
  }, [visibleWorkspaces]);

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
  const repos: AiChatRepo[] = useMemo(() => {
    const groups = sortedWorkspaceGroups(workspaceGroups);
    const groupIds = new Set(groups.map((group) => group.id));
    const firstWorkspace = parentWorkspaces.find((w) => !w.groupId || !groupIds.has(w.groupId))
      ?? groups.map((group) => parentWorkspaces.find((w) => w.groupId === group.id)).find(Boolean)
      ?? parentWorkspaces[0];
    const untitled = t("chat.untitledSession");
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
        worktree: meta ? { branch: meta.branch, prNumber: meta.prNumber ?? undefined } : undefined,
        worktrees: children?.map((c) => buildRepo(c, false)),
        threads: [
          ...draftTabs.flatMap((tab) => {
            if (tab.workspacePath !== w.path) return [];
            return [
              {
                id: sessionKey(tab.engine, null, tab.workspacePath),
                label: t("chat.newChat"),
                engine: tab.engine,
                time: "",
                isDraft: true,
              },
            ];
          }),
          ...sorted.flatMap((s) => {
            if (s.workspacePath !== w.path) return [];
            return [
              {
                id: `${s.engine}/${s.sessionId}`,
                label: sessionTitle(s, untitled),
                engine: s.engine,
                time: relativeTime(s.updatedAt),
                pinned: s.pinned,
                streaming: streamingById.get(`${s.engine}/${s.sessionId}`) ?? false,
                retrying: retryingById.get(`${s.engine}/${s.sessionId}`) ?? false,
                unseen: unseen[`${s.engine}/${s.sessionId}`] ?? false,
              },
            ];
          }),
        ],
      };
    };
    return parentWorkspaces.map((w) => buildRepo(w, w.id === firstWorkspace?.id));
  }, [parentWorkspaces, childrenByParent, workspaceGroups, workspaceAliases, sessions, emptyKeys, populatedKeys, draftTabs, threadLimit, threadStreaming, threadRetrying, unseen, i18n.language, uiHooks, t]);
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

  /** 「添加工作区」：选目录并登记（对话框支持一次多选多个文件夹，逐个登记，
   *  单个失败不影响其余）。返回首个登记成功的路径（取消 / web 模式 / 全部失败
   *  返回 null），调用方据此接下一步——「新建会话」在没有工作区时要接着把会话
   *  开出来，否则用户点的是新会话，拿到的只有一次选目录。登记失败时 store 已经
   *  把错误放进错误条，这里只负责不继续往下走。 */
  const handleAddWorkspace = useCallback(async (): Promise<string | null> => {
    // 移动端/网页访问模式没有目录选择器，侧栏也不渲染添加入口。
    if (isWeb) return null;
    try {
      const paths = await pickDirectories(t("chat.addWorkspace"));
      if (paths.length === 0) return null;
      const added = await addWorkspaces(paths);
      return added[0] ?? null;
    } catch {
      return null;
    }
  }, [t, addWorkspaces]);

  // A later selection or refresh supersedes a pending sidebar jump. The
  // requested history can still refresh in the background.
  const navigation = useRef(0);
  useEffect(() => () => { navigation.current++; }, []);
  const handleThreadSelect = useCallback(
    (id: string) => {
      navigation.current++;
      // Selecting a conversation brings the chat surface back; other center
      // surfaces step aside (their tabs stay in the strip).
      dismissCenterSurfaces();
      const session = sessionById.get(id) ?? sessionFromThreadId(id) ??
        useChatStore.getState().pendingPlanReviewsByKey[id]?.[0];
      if (!session) return;
      if (session.sessionId === null) {
        focusTab(session.engine, null, session.workspacePath);
      } else {
        void selectSession(session.engine, session.sessionId, session.workspacePath);
      }
      collapseSidebarOnMobile();
    },
    [sessionById, selectSession, focusTab, collapseSidebarOnMobile],
  );

  const handleThreadAction = useCallback(
    (id: string, action: ThreadAction) => {
      const session = sessionById.get(id);
      if (session) {
        if (action === "pin") {
          void pinSession(session.engine, session.sessionId, !session.pinned);
        } else if (action === "rename") {
          setDialog({ kind: "rename", session });
        } else if (action === "copyClaudeResume") {
          const command = claudeResumeCommand(session.engine, session.sessionId);
          if (command) {
            void copyText(command).then((copied) => {
              if (!copied) useChatStore.setState({ actionError: t("chat.copyClaudeResumeFailed") });
            });
          }
        } else if (action === "copyPath") {
          void copyText(sessionFileLocation(session));
        } else if (action === "reveal") {
          if (session.remote) {
            useChatStore.setState({ actionError: t("chat.sessionRevealRemote") });
            return;
          }
          ipc.revealInFileManager(sessionFileLocation(session)).catch((error: unknown) => {
            useChatStore.setState({ actionError: t("chat.sessionRevealFailed", { error: errorText(error) }) });
          });
        } else if (action === "edit") {
          if (session.engine === "agy") return;
          const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
          const state = useChatStore.getState();
          if (state.streamingByKey[key] || state.bySession[key]?.streaming) {
            useChatStore.setState({ actionError: t("chat.sessionEditRunning") });
            return;
          }
          void useFilesStore.getState().openSessionFile(session);
        } else if (action === "exportMarkdown") {
          const resolved = resolveExportTargetByIdentity(
            { engine: session.engine, sessionId: session.sessionId },
            useChatStore.getState(),
          );
          if (resolved.status === "invalid") {
            useChatStore.setState({ actionError: t("chat.exportMarkdown.sourceError") });
            return;
          }
          if (resolved.status === "empty") {
            useChatStore.setState({ actionError: t("chat.exportMarkdown.noSessionHint") });
            return;
          }
          setDialog({ kind: "exportMarkdown", session: resolved.session });
        } else if (action === "refresh") {
          // reloadSession refuses a session the host still runs, and settles
          // one whose run is already gone before it re-reads the history.
          // Leave the current view (and B's unread marker) alone until the
          // refresh is accepted: a refused or failed check must not switch.
          const request = ++navigation.current;
          const selected = useChatStore.getState().active;
          const sameSurface = captureCenterSelection();
          void reloadSession(session, {
            onAccepted: () => {
              if (request !== navigation.current || useChatStore.getState().active !== selected || !sameSurface()) return;
              dismissCenterSurfaces();
              void selectSession(session.engine, session.sessionId, session.workspacePath);
            },
          });
        } else if (action === "archive") {
          void archiveSession(session);
        } else if (action === "delete") {
          setDialog({ kind: "delete", session, anchor: recentPointerAnchor() ?? undefined });
        }
        return;
      }
      const draft = parseDraftSessionKey(id);
      if (draft && action === "delete") {
        closeTab(draft.engine, null, draft.workspacePath);
      }
    },
    [sessionById, pinSession, archiveSession, reloadSession, selectSession, setDialog, closeTab, t],
  );
  // 右键菜单「复制 ID」:写入原生会话 uuid(CLI --resume 可用的那个),与
  // 文件树「复制路径」一致——静默写剪贴板,失败不打扰。
  const handleCopyThreadId = useCallback(
    (id: string) => {
      const session = sessionById.get(id);
      if (!session) return;
      void copyText(session.sessionId);
    },
    [sessionById],
  );
  const handleRemoveWorkspace = useCallback(
    (workspaceId: string) => {
      setDialog({ kind: "removeWorkspace", workspaceId });
    },
    [setDialog],
  );
  const handleWorkspaceAlias = useCallback(
    (workspaceId: string) => {
      setDialog({ kind: "workspaceAlias", workspaceId });
    },
    [setDialog],
  );
  const handleSetWorkspaceArchived = useCallback(
    (workspaceId: string, archived: boolean) => {
      // 归档带 worktree 子项的父行 → 级联确认（一并归档/仅父行由用户选）；
      // 取消归档或无子项时直接执行。
      if (
        archived &&
        workspaces.some((w) => w.parentId === workspaceId)
      ) {
        setDialog({ kind: "archiveWorkspace", workspaceId });
        return;
      }
      void setWorkspaceArchived(workspaceId, archived);
    },
    [workspaces, setWorkspaceArchived, setDialog],
  );
  const handleSetWorkspacePinned = useCallback(
    (workspaceId: string, pinned: boolean) => {
      void setWorkspacePinned(workspaceId, pinned);
    },
    [setWorkspacePinned],
  );
  // 右键菜单/WORKTREES 分组 ＋：打开创建对话框（目标是该工作区所在仓库——
  // worktree 行上触发时落到它的父工作区）。
  const handleNewWorktree = useCallback(
    (workspaceId: string) => {
      const workspace = workspaces.find((w) => w.id === workspaceId);
      const parentId = workspace?.parentId ?? workspaceId;
      setDialog({ kind: "createWorktree", workspaceId: parentId });
    },
    [workspaces, setDialog],
  );
  const handleDeleteWorktree = useCallback(
    (workspaceId: string) => {
      setDialog({ kind: "deleteWorktree", workspaceId });
    },
    [setDialog],
  );

  // Sidebar 新建会话 nav entry: new chat in the active workspace (fallback:
  // first visible workspace; archived ones never pick up new chats, and no
  // workspace yet → add one first).
  const handleNewSession = useCallback(async () => {
    const workspace =
      workspaces.find((w) => w.path === active?.workspacePath && !archivedIds.has(w.id)) ??
      visibleWorkspaces[0];
    // 还没有任何工作区：先登记目录（「新建会话」的前置步骤），再照常把会话
    // 开出来。用户点的是「新建会话」，只弹一次目录选择器会让他以为没生效——
    // 输入框依旧是灰的，还得再点一次同一个按钮。登记失败/取消 → null，不建
    // 任何标签页。范式与 worktree 创建完成后的做法一致
    // （worktree/store.ts: refreshWorkspaces().then(startNewChat)）。
    const targetPath = workspace?.path ?? (await handleAddWorkspace());
    if (!targetPath) return;
    // Surfaces clear only once the chat opens; cancelling the engine dialog keeps them.
    startNewChat(targetPath, undefined, dismissCenterSurfaces);
    // 中心面可能刚从别处（插件中心/浏览器）切回来，那时直接 focus() 会被
    // 浏览器忽略（隐藏元素），交给等可见的助手。
    focusComposerWhenVisible(composerInputRef);
    collapseSidebarOnMobile();
  }, [workspaces, visibleWorkspaces, archivedIds, active?.workspacePath, startNewChat, handleAddWorkspace, collapseSidebarOnMobile, composerInputRef]);

  // Workspace row + button: start (or re-focus) the pending new chat in that
  // workspace.
  const handleNewSessionInWorkspace = useCallback(
    (workspaceId: string) => {
      const workspace = workspaces.find((w) => w.id === workspaceId);
      if (!workspace) return;
      startNewChat(workspace.path, undefined, dismissCenterSurfaces);
      focusComposerWhenVisible(composerInputRef);
      collapseSidebarOnMobile();
    },
    [workspaces, startNewChat, collapseSidebarOnMobile, composerInputRef],
  );
  // Sidebar 新建浏览器 nav entry: open a fresh browser tab in the center
  // strip. Other center surfaces step aside (same mutual exclusion as
  // handleTabSelect) — otherwise an active plugin hub/workbench keeps the
  // center in place while the strip already highlights the new tab.
  const handleNewBrowser = useCallback(() => {
    dismissCenterSurfaces();
    useBrowserStore.getState().openTab();
    collapseSidebarOnMobile();
  }, [collapseSidebarOnMobile]);
  // Sidebar 任务工作台 nav entry（原生）：打开中心页签的工作台，其他
  // 中心面（浏览器/文件/插件页/差异）暂时让位；数据留在 mission store。
  const handleOpenMission = useCallback(() => {
    dismissCenterSurfaces();
    useMissionStore.getState().openWorkbench();
    collapseSidebarOnMobile();
  }, [collapseSidebarOnMobile]);
  // Sidebar 插件 nav entry（原生）：打开插件中心中心页签（市场 + 已安装管理）。
  const handleOpenPlugins = useCallback(() => {
    dismissCenterSurfaces();
    usePluginHubStore.getState().openHub();
    collapseSidebarOnMobile();
  }, [collapseSidebarOnMobile]);
  const handleReorderWorkspaces = useCallback(
    (orderedIds: string[]) => void reorderWorkspaces(orderedIds),
    [reorderWorkspaces],
  );
  // Sidebar drag-and-drop: a workspace row released over a section container
  // moves there — group assignment, ungroup (null), or archive (已归档
  // sentinel, the row keeps its groupId so unarchiving restores it).
  const handleDropWorkspaceToSection = useCallback(
    (workspaceId: string, targetSectionId: string | null) => {
      if (targetSectionId === ARCHIVED_SECTION_ID) {
        handleSetWorkspaceArchived(workspaceId, true);
      } else {
        void assignWorkspaceGroup(workspaceId, targetSectionId);
      }
    },
    [handleSetWorkspaceArchived, assignWorkspaceGroup],
  );

  // Sidebar blank-area menu「新建分组」: validate like the settings page
  // (the store re-checks as the source of truth), then create. The composer
  // stays open on a validation error via the returned message.
  const handleCreateGroup = useCallback(
    (name: string): string | null => {
      const trimmed = name.trim();
      if (!trimmed) return t("settings.groupNameRequired");
      if (workspaceGroups.some((g) => g.name === trimmed)) {
        return t("settings.groupNameDuplicate");
      }
      void createWorkspaceGroup(trimmed).catch((error: unknown) =>
        console.error("[chat] createWorkspaceGroup failed", error),
      );
      return null;
    },
    [workspaceGroups, createWorkspaceGroup, t],
  );

  return {
    active,
    workspaces,
    startNewChat,
    repos,
    sections,
    archivedRepos,
    handleAddWorkspace,
    handleThreadSelect,
    handleThreadAction,
    handleCopyThreadId,
    handleRemoveWorkspace,
    handleWorkspaceAlias,
    handleSetWorkspaceArchived,
    handleSetWorkspacePinned,
    handleNewSession,
    handleNewSessionInWorkspace,
    handleNewBrowser,
    handleOpenPlugins,
    handleOpenMission,
    handleReorderWorkspaces,
    handleDropWorkspaceToSection,
    handleCreateGroup,
    handleNewWorktree,
    handleDeleteWorktree,
  };
}
