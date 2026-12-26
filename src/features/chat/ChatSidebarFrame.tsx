import { memo, useCallback } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router-dom";
import {
  AiChatSidebar,
  type AiChatRepo,
  type AiChatRepoSection,
  type ThreadAction,
} from "@/components/application/ai-chat/ai-chat-sidebar";
import { cx } from "@/utils/cx";
import { sessionKey, type ActiveSession } from "./store";
import { ChatActiveMonitor } from "./ChatActiveMonitor";
import { WIDTH_LIMITS, type WidthRange } from "./panel-layout";

/** Left edge: the session sidebar, its full-height resize strip, and the
 * mobile drawer backdrop. Below the md breakpoint the sidebar floats over
 * the chat as a drawer instead of squishing the layout. */
export const ChatSidebarFrame = memo(function ChatSidebarFrame({
  active,
  collapsed,
  width,
  dragging,
  sidebarRef,
  resizerRef,
  resizeRange = WIDTH_LIMITS.sidebar,
  onResizeStart,
  onResizeKeyDown,
  onClose,
  repos,
  sections,
  onThreadSelect,
  onThreadAction,
  onCopyThreadId,
  onAddWorkspace,
  onRemoveWorkspace,
  onWorkspaceAlias,
  onSetWorkspaceArchived,
  onSetWorkspacePinned,
  onNewWorktree,
  onDeleteWorktree,
  onNewSessionInWorkspace,
  onNewSession,
  onNewBrowser,
  onOpenPlugins,
  onOpenMission,
  onReorderWorkspaces,
  onDropWorkspaceToSection,
  onCreateGroup,
  archivedRepos,
}: {
  active: ActiveSession | null;
  collapsed: boolean;
  width: number;
  dragging: "sidebar" | "panel" | null;
  sidebarRef: React.RefObject<HTMLElement>;
  resizerRef: React.RefObject<HTMLDivElement>;
  resizeRange?: WidthRange;
  onResizeStart: React.PointerEventHandler<HTMLDivElement>;
  onResizeKeyDown?: React.KeyboardEventHandler<HTMLDivElement>;
  onClose: () => void;
  repos: AiChatRepo[];
  /** Grouped repo tree (工作区二级分类); undefined = flat list. */
  sections?: AiChatRepoSection[];
  onThreadSelect: (id: string) => void;
  onThreadAction: (id: string, action: ThreadAction) => void;
  onCopyThreadId: (id: string) => void;
  onAddWorkspace: () => void;
  onRemoveWorkspace: (workspaceId: string) => void;
  onWorkspaceAlias: (workspaceId: string) => void;
  onSetWorkspaceArchived: (workspaceId: string, archived: boolean) => void;
  onSetWorkspacePinned: (workspaceId: string, pinned: boolean) => void;
  /** 右键菜单/WORKTREES ＋：打开 worktree 创建对话框。 */
  onNewWorktree: (workspaceId: string) => void;
  /** worktree 子行右键菜单：打开删除确认。 */
  onDeleteWorktree: (workspaceId: string) => void;
  onNewSessionInWorkspace: (workspaceId: string) => void;
  onNewSession: () => void;
  /** 新建浏览器 nav entry (desktop only; omitted in web-access mode). */
  onNewBrowser?: () => void;
  /** 插件入口（原生插件中心中心页签）。 */
  onOpenPlugins?: () => void;
  /** 任务工作台入口（原生中心页签）。 */
  onOpenMission?: () => void;
  onReorderWorkspaces: (orderedIds: string[]) => void;
  /** Workspace row dropped onto a group / 已归档 / ungrouped container. */
  onDropWorkspaceToSection: (workspaceId: string, targetSectionId: string | null) => void;
  /** Blank-area menu「新建分组」commit: localized validation error or null. */
  onCreateGroup: (name: string) => string | null;
  /** Archived workspaces for the sidebar's bottom 已归档 section. */
  archivedRepos: AiChatRepo[];
}) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const handleOpenSettings = useCallback(() => navigate("/settings"), [navigate]);
  const activeThreadId = active ? sessionKey(active.engine, active.sessionId, active.workspacePath) : undefined;
  return (
    <>
      <AiChatSidebar
        width={collapsed ? 0 : width}
        rootRef={sidebarRef}
        className={cx(
          // Width transition for collapse/expand; disabled mid-drag since
          // resizes mutate style.width imperatively per pointermove.
          !dragging &&
            "transition-[width] duration-200 ease-out motion-reduce:transition-none",
          // On phones the sidebar floats over the chat as a drawer instead of
          // squishing the layout. Absolute positioning bypasses ChatPage's
          // padding, so the drawer needs its own top safe-area inset.
          "max-md:absolute max-md:top-[env(safe-area-inset-top)] max-md:bottom-0 max-md:left-0 max-md:z-40 max-md:shadow-2xl",
        )}
        repos={repos}
        sections={sections}
        activeThreadId={activeThreadId}
        workspaceMonitor={<ChatActiveMonitor activeThreadId={activeThreadId} onThreadSelect={onThreadSelect} />}
        onThreadSelect={onThreadSelect}
        onThreadAction={onThreadAction}
        onCopyThreadId={onCopyThreadId}
        onAddWorkspace={onAddWorkspace}
        onRemoveWorkspace={onRemoveWorkspace}
        onWorkspaceAlias={onWorkspaceAlias}
        onSetWorkspaceArchived={onSetWorkspaceArchived}
        onSetWorkspacePinned={onSetWorkspacePinned}
        onNewWorktree={onNewWorktree}
        onDeleteWorktree={onDeleteWorktree}
        archivedRepos={archivedRepos}
        onNewSessionInWorkspace={onNewSessionInWorkspace}
        onNewSession={onNewSession}
        onNewBrowser={onNewBrowser}
        onOpenPlugins={onOpenPlugins}
        onOpenMission={onOpenMission}
        onReorderWorkspaces={onReorderWorkspaces}
        onDropWorkspaceToSection={onDropWorkspaceToSection}
        onCreateGroup={onCreateGroup}
        onOpenSettings={handleOpenSettings}
        onClose={onClose}
      />
      {/* Sidebar resize strip: full height, straddling the border. */}
      {!collapsed && (
        <div
          ref={resizerRef}
          role="separator"
          tabIndex={onResizeKeyDown ? 0 : undefined}
          aria-orientation="vertical"
          aria-valuemin={resizeRange.min}
          aria-valuemax={resizeRange.max}
          aria-valuenow={width}
          aria-label={t("chat.resizeSidebar")}
          title={t("chat.resizeSidebar")}
          onPointerDown={onResizeStart}
          onKeyDown={onResizeKeyDown}
          className="group absolute inset-y-0 z-30 w-2 -translate-x-1/2 cursor-col-resize touch-none outline-none max-md:hidden"
          style={{ left: width }}
        >
          <span
            className={cx(
              "absolute inset-y-3 left-1/2 w-0.5 -translate-x-1/2 rounded-full bg-border-focus-ring/65 opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100",
              dragging === "sidebar" && "opacity-100",
            )}
          />
        </div>
      )}
      {/* Mobile drawer backdrop: tap outside the sidebar to close it. */}
      {!collapsed && (
        <div
          aria-hidden
          onClick={onClose}
          className="absolute inset-0 z-30 bg-black/40 md:hidden"
        />
      )}
    </>
  );
});
