import { useCallback, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import type { ComposerInputHandle } from "@/components/application/ai-chat/ai-chat-composer";
import { useBrowserStore } from "@/features/browser/store";
import { useFilesStore } from "@/features/files/store";
import { useMissionStore } from "@/features/mission/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import type { ThreadAction } from "@/components/application/ai-chat/ai-chat-sidebar";
import { ARCHIVED_SECTION_ID } from "@/components/application/ai-chat/use-sidebar-state";
import { copyText } from "@/lib/clipboard";
import { errorText } from "@/lib/errors";
import { isCompressedCodexSession } from "@/lib/session-file";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { isWeb, pickDirectories } from "@/lib/platform";
import { recentPointerAnchor } from "@/lib/pointer-anchor";
import { catalogThreadId, matchesHistorySource, sessionsByKey } from "./store/session-utils";
import { resolveExportTarget } from "./export-target";
import { parseDraftSessionKey, sessionKey, useChatStore } from "./store";
import { claudeResumeCommand } from "./claude-resume-command";
import { captureCenterSelection, dismissCenterSurfaces } from "./center-surfaces";
import { focusComposerWhenVisible } from "./focus-composer";
import { sessionFromThreadId } from "./split/store";
import type { ChatPageDialog } from "./ChatPageDialogs";
import type { TFunction } from "i18next";
import { useChatSidebarRepos } from "./use-chat-sidebar-repos";

/** Absolute path of the file holding a session's history. Remote rows give
 *  the path inside their environment; OpenCode db rows carry a virtual
 *  `<db>\u001f<sessionId>` address (Rust `opencode_db_session_path`) whose
 *  real file is the shared database. */
export function sessionFileLocation(session: SessionMeta): string {
  if (session.remote) return session.remotePath ?? "";
  return session.filePath.split("\u001f")[0] ?? "";
}

interface SidebarOptions {
  sessionById: ReadonlyMap<string, SessionMeta>;
  collapseSidebarOnMobile: () => void;
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
  setDialog: (dialog: ChatPageDialog) => void;
}

function useSidebarData() {
  return useChatStore(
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
      streamingByKey: s.streamingByKey,
      retryingByKey: s.retryingByKey,
    })),
  );
}

function useSidebarActions() {
  // Store actions are stable references — one shallow subscription for all.
  return useChatStore(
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
}

type SidebarActions = ReturnType<typeof useSidebarActions>;
type SidebarData = ReturnType<typeof useSidebarData>;

function openSessionFile(session: SessionMeta, t: TFunction) {
  if (session.engine === "agy") return;
  if (isCompressedCodexSession(session)) {
    useChatStore.setState({ actionError: t("chat.sessionEditCompressed") });
    return;
  }
  const key = sessionKey(session.engine, session.sessionId, session.workspacePath);
  const state = useChatStore.getState();
  if (state.streamingByKey[key] || state.bySession[key]?.streaming) {
    useChatStore.setState({ actionError: t("chat.sessionEditRunning") });
    return;
  }
  void useFilesStore.getState().openSessionFile(session);
}

function copyClaudeResume(session: SessionMeta, t: TFunction) {
  const command = claudeResumeCommand(session.engine, session.sessionId);
  if (command) {
    void copyText(command).then((copied) => {
      if (!copied) useChatStore.setState({ actionError: t("chat.copyClaudeResumeFailed") });
    });
  }
}

function revealSession(session: SessionMeta, t: TFunction) {
  if (session.remote) {
    useChatStore.setState({ actionError: t("chat.sessionRevealRemote") });
    return;
  }
  ipc.revealInFileManager(sessionFileLocation(session)).catch((error: unknown) => {
    useChatStore.setState({ actionError: t("chat.sessionRevealFailed", { error: errorText(error) }) });
  });
}

function useThreadActions(
  { sessionById, setDialog, collapseSidebarOnMobile }: SidebarOptions,
  { pinSession, archiveSession, reloadSession, selectSession, closeTab, focusTab }: SidebarActions,
  t: TFunction,
) {
  // A later selection or refresh supersedes a pending sidebar jump. The
  // requested history can still refresh in the background.
  const navigation = useRef(0);
  useEffect(() => () => { navigation.current++; }, []);
  const thread = useCallback((id: string) => {
    const rows = useChatStore.getState().sessions;
    const current = sessionsByKey(rows).get(id);
    const rendered = sessionById.get(id);
    if ((rendered && (!current || !matchesHistorySource(current, rendered))) ||
        (current && rows.filter((s) => s.engine === current.engine && s.sessionId === current.sessionId &&
          s.workspacePath === current.workspacePath).length !== 1) ||
        (!current && rows.some((s) => sessionKey(s.engine, s.sessionId, s.workspacePath) === id))) {
      useChatStore.setState({ actionError: t("chat.exportMarkdown.sourceError") });
      return null;
    }
    return current;
  }, [sessionById, t]);
  const handleThreadSelect = useCallback(
    (id: string, workspacePath?: string) => {
      navigation.current++;
      // Selecting a conversation brings the chat surface back; other center
      // surfaces step aside (their tabs stay in the strip).
      dismissCenterSurfaces();
      const state = useChatStore.getState();
      const lookupId =
        workspacePath !== undefined
          ? catalogThreadId(sessionsByKey(state.sessions), id, workspacePath)
          : id;
      const row = thread(lookupId);
      if (row === null) return;
      const matchedTab =
        !row && workspacePath !== undefined
          ? state.openTabs.find(
              (t) =>
                sessionKey(t.engine, t.sessionId, t.workspacePath) === id &&
                t.workspacePath === workspacePath,
            )
          : undefined;
      const session =
        row ??
        matchedTab ??
        sessionFromThreadId(id) ??
        state.pendingPlanReviewsByKey[id]?.[0];
      if (!session) return;
      const targetWorkspace = workspacePath ?? session.workspacePath;
      if (session.sessionId === null) {
        focusTab(session.engine, null, targetWorkspace);
      } else {
        void selectSession(session.engine, session.sessionId, targetWorkspace);
      }
      collapseSidebarOnMobile();
    },
    [thread, selectSession, focusTab, collapseSidebarOnMobile],
  );

  const refresh = useCallback(
    (session: SessionMeta) => {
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
    },
    [reloadSession, selectSession],
  );

  const handleThreadAction = useCallback(
    (id: string, action: ThreadAction) => {
      const session = action === "copyClaudeResume" || action === "copyPath" || action === "reveal"
        ? sessionById.get(id) : thread(id);
      if (session) {
        if (["archive", "delete", "pin", "rename", "refresh", "edit"].includes(action) &&
            useChatStore.getState().sessions.some((row) => row.engine === session.engine &&
              row.sessionId === session.sessionId && row.workspacePath !== session.workspacePath)) {
          useChatStore.setState({ actionError: t("chat.exportMarkdown.sourceError") });
          return;
        }
        if (action === "pin") {
          void pinSession(session.engine, session.sessionId, !session.pinned);
        } else if (action === "rename") {
          setDialog({ kind: "rename", session });
        } else if (action === "copyClaudeResume") {
          copyClaudeResume(session, t);
        } else if (action === "copyPath") {
          void copyText(sessionFileLocation(session));
        } else if (action === "reveal") {
          revealSession(session, t);
        } else if (action === "edit") {
          openSessionFile(session, t);
        } else if (action === "exportMarkdown") {
          const resolved = resolveExportTarget(session, useChatStore.getState());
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
          refresh(session);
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
    [thread, sessionById, pinSession, archiveSession, refresh, setDialog, closeTab, t],
  );
  // 右键菜单「复制 ID」:写入原生会话 uuid(CLI --resume 可用的那个),与
  // 文件树「复制路径」一致——静默写剪贴板,失败不打扰。
  const handleCopyThreadId = useCallback(
    (id: string) => {
      const session = thread(id);
      if (!session) return;
      void copyText(session.sessionId);
    },
    [thread],
  );
  return { handleThreadSelect, handleThreadAction, handleCopyThreadId };
}

function useCreateGroup(
  workspaceGroups: SidebarData["workspaceGroups"],
  createWorkspaceGroup: SidebarActions["createWorkspaceGroup"],
  t: TFunction,
) {
  // Sidebar blank-area menu「新建分组」: validate like the settings page
  // (the store re-checks as the source of truth), then create. The composer
  // stays open on a validation error via the returned message.
  return useCallback(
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
}

function useWorkspaceActions(
  { workspaces, workspaceGroups }: SidebarData,
  { setWorkspaceArchived, setWorkspacePinned, reorderWorkspaces, assignWorkspaceGroup, createWorkspaceGroup }: SidebarActions,
  setDialog: SidebarOptions["setDialog"],
  t: TFunction,
) {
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

  const handleCreateGroup = useCreateGroup(workspaceGroups, createWorkspaceGroup, t);

  return {
    handleRemoveWorkspace,
    handleWorkspaceAlias,
    handleSetWorkspaceArchived,
    handleSetWorkspacePinned,
    handleReorderWorkspaces,
    handleDropWorkspaceToSection,
    handleCreateGroup,
    handleNewWorktree,
    handleDeleteWorktree,
  };
}

function useNewChatActions(
  { active, workspaces }: SidebarData,
  { startNewChat, addWorkspaces }: SidebarActions,
  { visibleWorkspaces, archivedIds }: ReturnType<typeof useChatSidebarRepos>,
  { composerInputRef, collapseSidebarOnMobile }: SidebarOptions,
  t: TFunction,
) {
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
  return { handleAddWorkspace, handleNewSession, handleNewSessionInWorkspace };
}

function useCenterActions(collapseSidebarOnMobile: () => void) {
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
  return { handleNewBrowser, handleOpenPlugins, handleOpenMission };
}

/** Sidebar data and actions: the workspace/thread repo list plus thread
 * selection, pin/rename/delete dispatch, workspace add/remove/reorder, and
 * the new-chat entries. */
export function useChatSidebar(options: SidebarOptions) {
  const { t, i18n } = useTranslation();
  const data = useSidebarData();
  const actions = useSidebarActions();
  const tree = useChatSidebarRepos(data, t, i18n.language);
  const threads = useThreadActions(options, actions, t);
  const workspaces = useWorkspaceActions(data, actions, options.setDialog, t);
  const create = useNewChatActions(data, actions, tree, options, t);
  const center = useCenterActions(options.collapseSidebarOnMobile);

  return {
    active: data.active,
    workspaces: data.workspaces,
    startNewChat: actions.startNewChat,
    repos: tree.repos,
    sections: tree.sections,
    archivedRepos: tree.archivedRepos,
    ...threads,
    ...workspaces,
    ...create,
    ...center,
  };
}
