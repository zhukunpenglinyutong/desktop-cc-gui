import { useCallback, useEffect, useLayoutEffect, useRef } from "react";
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
import { reportWorkspaceError, useNewChatActions } from "./use-new-chat-actions";
import { recentPointerAnchor } from "@/lib/pointer-anchor";
import { matchesHistorySource, sessionsByKey } from "./store/session-utils";
import { resolveExportTarget } from "./export-target";
import { parseDraftSessionKey, sessionKey, useChatStore } from "./store";
import { claudeResumeCommand } from "./claude-resume-command";
import { captureCenterSelection, dismissCenterSurfaces } from "./center-surfaces";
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
  activeTabKey?: string | null;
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
      reorderWorkspaces: s.reorderWorkspaces,
      setWorkspacePinned: s.setWorkspacePinned,
      pinSession: s.pinSession,
      archiveSession: s.archiveSession,
      setWorkspaceArchived: s.setWorkspaceArchived,
      assignWorkspaceGroup: s.assignWorkspaceGroup,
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
  navigation: React.MutableRefObject<number>,
) {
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
    (id: string) => {
      navigation.current++;
      // Selecting a conversation brings the chat surface back; other center
      // surfaces step aside (their tabs stay in the strip).
      dismissCenterSurfaces("keepSplit");
      const row = thread(id);
      if (row === null) return;
      const session = row ?? sessionFromThreadId(id) ??
        useChatStore.getState().pendingPlanReviewsByKey[id]?.[0];
      if (!session) return;
      if (session.sessionId === null) {
        focusTab(session.engine, null, session.workspacePath);
      } else {
        void selectSession(session.engine, session.sessionId, session.workspacePath);
      }
      collapseSidebarOnMobile();
    },
    [thread, selectSession, focusTab, collapseSidebarOnMobile, navigation],
  );

  const refresh = useCallback(
    (session: SessionMeta) => {
      // reloadSession refuses a session the host still runs, and settles
      // one whose run is already gone before it re-reads the history.
      // Leave the current view (and B's unread marker) alone until the
      // refresh is accepted: a refused or failed check must not switch.
      const request = ++navigation.current;
      const sameSurface = captureCenterSelection();
      void reloadSession(session, {
        onAccepted: () => {
          if (request !== navigation.current || !sameSurface()) return;
          dismissCenterSurfaces("keepSplit");
          void selectSession(session.engine, session.sessionId, session.workspacePath);
        },
      });
    },
    [reloadSession, selectSession, navigation],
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

function useWorkspaceActions(
  { workspaces }: SidebarData,
  { setWorkspaceArchived, setWorkspacePinned, reorderWorkspaces, assignWorkspaceGroup }: SidebarActions,
  setDialog: SidebarOptions["setDialog"],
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
        void assignWorkspaceGroup(workspaceId, targetSectionId).catch(reportWorkspaceError);
      }
    },
    [handleSetWorkspaceArchived, assignWorkspaceGroup],
  );


  return {
    handleRemoveWorkspace,
    handleWorkspaceAlias,
    handleSetWorkspaceArchived,
    handleSetWorkspacePinned,
    handleReorderWorkspaces,
    handleDropWorkspaceToSection,
    handleNewWorktree,
    handleDeleteWorktree,
  };
}

function useCenterActions(collapseSidebarOnMobile: () => void, cancelPendingNavigation: () => void) {
  // Sidebar 新建浏览器 nav entry: open a fresh browser tab in the center
  // strip. Other center surfaces step aside (same mutual exclusion as
  // handleTabSelect) — otherwise an active plugin hub/workbench keeps the
  // center in place while the strip already highlights the new tab.
  const handleNewBrowser = useCallback(() => {
    cancelPendingNavigation();
    dismissCenterSurfaces();
    useBrowserStore.getState().openTab();
    collapseSidebarOnMobile();
  }, [collapseSidebarOnMobile, cancelPendingNavigation]);
  // Sidebar 任务工作台 nav entry（原生）：打开中心页签的工作台，其他
  // 中心面（浏览器/文件/插件页/差异）暂时让位；数据留在 mission store。
  const handleOpenMission = useCallback(() => {
    cancelPendingNavigation();
    dismissCenterSurfaces();
    useMissionStore.getState().openWorkbench();
    collapseSidebarOnMobile();
  }, [collapseSidebarOnMobile, cancelPendingNavigation]);
  // Sidebar 插件 nav entry（原生）：打开插件中心中心页签（市场 + 已安装管理）。
  const handleOpenPlugins = useCallback(() => {
    cancelPendingNavigation();
    dismissCenterSurfaces();
    usePluginHubStore.getState().openHub();
    collapseSidebarOnMobile();
  }, [collapseSidebarOnMobile, cancelPendingNavigation]);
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
  // Reopening the same draft is a new selection even when its tab key
  // stays the same. Older refreshes and directory dialogs must yield to it.
  const navigation = useRef(0);
  const cancelPendingNavigation = useCallback(() => { navigation.current++; }, []);
  useEffect(() => cancelPendingNavigation, [cancelPendingNavigation]);
  useLayoutEffect(() => {
    const unchanged = captureCenterSelection();
    return () => {
      // Adopting a native session ID changes the tab key without navigation.
      if (!unchanged()) cancelPendingNavigation();
    };
  }, [options.activeTabKey, cancelPendingNavigation]);
  const threads = useThreadActions(options, actions, t, navigation);
  const workspaces = useWorkspaceActions(data, actions, options.setDialog);
  const create = useNewChatActions(options, tree.sections, tree.firstWorkspaceId, navigation);
  const center = useCenterActions(options.collapseSidebarOnMobile, cancelPendingNavigation);

  return {
    active: data.active,
    workspaces: data.workspaces,
    startNewChat: actions.startNewChat,
    repos: tree.repos,
    sections: tree.sections,
    archivedRepos: tree.archivedRepos,
    cancelPendingNavigation,
    ...threads,
    ...workspaces,
    ...create,
    ...center,
  };
}
