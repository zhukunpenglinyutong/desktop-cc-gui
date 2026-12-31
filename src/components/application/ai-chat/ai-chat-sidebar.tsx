"use client";

import type { ReactNode, Ref } from "react";
import { memo, useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { isWeb } from "@/lib/platform";
import { useWorktreeStore } from "@/features/worktree/store";
import FolderPlus from "lucide-react/dist/esm/icons/folder-plus";
import { WORKSPACE_DROP_TARGET_ATTR } from "./workspace-sortable-list";
import {
  ARCHIVED_SECTION_ID,
  useCollapsedGroups,
  useExpandedWorkspaces,
  useSearchPalette,
  useWorkspaceMenu,
  useBlankMenu,
  useThreadMenu,
} from "@/components/application/ai-chat/use-sidebar-state";
import { ArchivedSection, WorkspaceSection } from "@/components/application/ai-chat/workspace-sections";
import { SidebarBrandRow, SidebarContextMenus, SidebarDragStrip, SidebarFooter, SidebarPrimaryNav } from "@/components/application/ai-chat/sidebar-chrome";
import { SessionSearchPalette } from "@/components/application/ai-chat/session-search-palette";
import { SessionEngineFilterContext, useSessionEngineFilter } from "@/components/application/ai-chat/session-engine-filter";
import { SessionEngineFilterMenu } from "@/components/application/ai-chat/session-engine-filter-menu";
import type { AiChatRepo, AiChatRepoSection, ThreadAction, WorkspaceGroupHandler } from "@/components/application/ai-chat/sidebar-types";
import { cx } from "@/utils/cx";

export type { AiChatRepo, AiChatRepoSection, ThreadAction } from "@/components/application/ai-chat/sidebar-types";

/**
 * Board UI → "ai_chat" → Sidebar (node 4030:5910, 260×876), adapted to live
 * data: the repositories tree is fed workspaces → sessions, quick actions
 * drive the chat store, and the footer navigates to the app routes. Visual
 * recipe is unchanged from the template. Chrome (drag strip, nav rows,
 * footer, context menus) lives in sidebar-chrome.tsx.
 */

function WorkspaceSectionSwitcher({
  count,
  view,
  onChange,
  headerActions,
  onAddWorkspace,
}: {
  count: number;
  view: "workspaces" | "archived";
  onChange: (view: "workspaces" | "archived") => void;
  headerActions?: ReactNode;
  onAddWorkspace?: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="mb-2 flex min-w-0 shrink-0 flex-wrap items-center justify-between gap-1 border-b border-border-button-default/60 pb-2">
      <div role="tablist" aria-label={t("chat.workspaces")} className="flex w-max max-w-full items-stretch gap-0.5 rounded-lg bg-background-primary-default p-0.5">
        {([
          { id: "workspaces", label: t("chat.workspaces") },
          { id: "archived", label: t("chat.archivedWorkspaces", { count }) },
        ] as const).map((item) => (
          <button key={item.id} type="button" role="tab" id={`sidebar-${item.id}-tab`}
            {...{ [WORKSPACE_DROP_TARGET_ATTR]: item.id === "archived" ? ARCHIVED_SECTION_ID : "" }}
            aria-selected={view === item.id} aria-controls={`sidebar-${item.id}-panel`}
            tabIndex={view === item.id ? 0 : -1} onClick={() => onChange(item.id)}
            onKeyDown={(event) => {
              if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
              event.preventDefault();
              const next = item.id === "workspaces" ? "archived" : "workspaces";
              onChange(next);
              document.getElementById(`sidebar-${next}-tab`)?.focus();
            }}
            className={cx("min-h-6 rounded-md px-1 text-caption-1-medium outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring data-[drop-hover=true]:ring-1 data-[drop-hover=true]:ring-border-button-active", view === item.id ? "bg-background-secondary-hover text-text-primary shadow-xs data-[drop-hover=true]:bg-background-secondary-hover" : "text-text-tertiary hover:text-text-secondary data-[drop-hover=true]:bg-background-secondary-hover")}
          >
            {item.label}
          </button>
        ))}
      </div>
      {/* Keep the same header height in both views. Otherwise a wrapped
          toolbar disappearing can clamp the hidden list's scrollTop. */}
      <div
        className={cx("ml-auto flex shrink-0 items-center gap-0.5 empty:hidden", view === "archived" && "invisible")}
        {...(view === "archived" ? { inert: "" } : {})}
      >
        {headerActions}
        {!isWeb && (
          <button type="button" aria-label={t("chat.addWorkspace")} title={t("chat.addWorkspaceHint")} onClick={onAddWorkspace} className="flex size-7 cursor-pointer items-center justify-center rounded-full text-foreground-icon-secondary transition-colors duration-150 hover:bg-background-tertiary-hover/55 hover:text-foreground-icon-primary">
            <FolderPlus className="size-4" aria-hidden />
          </button>
        )}
      </div>
    </div>
  );
}

interface AiChatSidebarProps {
  repos?: AiChatRepo[];
  /** Grouped repo tree (工作区二级分类); omitted = flat `repos` list. */
  sections?: AiChatRepoSection[];
  /** Content above the workspace groups in the scroll area. */
  workspaceMonitor?: ReactNode;
  /** Archived workspaces for the bottom 已归档 section (labels only). */
  archivedRepos?: AiChatRepo[];
  className?: string;
  /** Sidebar width in px; the parent owns resizing. */
  width?: number;
  /** Ref to the root <aside> so the parent can mutate width mid-drag. */
  rootRef?: Ref<HTMLElement>;
  activeThreadId?: string;
  onThreadSelect?: (id: string) => void;
  onThreadAction?: (id: string, action: ThreadAction) => void;
  /** Thread context-menu action: copy the session id to the clipboard. */
  onCopyThreadId?: (id: string) => void;
  onAddWorkspace?: () => void;
  onRemoveWorkspace?: (id: string) => void;
  /** Workspace context-menu action: open the set-alias dialog for the row. */
  onWorkspaceAlias?: (id: string) => void;
  /** Workspace context-menu action: move the row into / out of 已归档. */
  onSetWorkspaceArchived?: (id: string, archived: boolean) => void;
  onSetWorkspacePinned?: (id: string, pinned: boolean) => void;
  /** Workspace context-menu / WORKTREES ＋: open the worktree create dialog. */
  onNewWorktree?: (id: string) => void;
  /** Worktree child-row menu「删除 Worktree…」: open the delete dialog. */
  onDeleteWorktree?: (id: string) => void;
  /** Per-row + button: start a new chat in that workspace. */
  onNewSessionInWorkspace?: (id: string) => void;
  /** Commit of a drag-handle reorder (ordered workspace ids). */
  onReorderWorkspaces?: (orderedIds: string[]) => void;
  /** Workspace row dropped onto a section container: group id, the archived
   *  sentinel (drop on 已归档), or null (ungrouped). */
  onDropWorkspaceToSection?: (workspaceId: string, targetSectionId: string | null) => void;
  /** Blank-area menu「新建分组」commit: returns a localized validation error
   *  (keeps the composer open), or null when the name was accepted. */
  onCreateGroup?: (name: string) => string | null;
  workspaceChoice?: "open" | "available";
  revealWorkspace?: { id: string } | null;
  onGroupAction?: WorkspaceGroupHandler;
  onNewSession?: () => void;
  /** 新建浏览器 nav entry (desktop only): open a browser tab. */
  onNewBrowser?: () => void;
  /** 插件 nav entry: open the native plugin hub center tab. */
  onOpenPlugins?: () => void;
  /** 任务工作台入口（原生中心页签；替换原「自动化」占位项）。 */
  onOpenMission?: () => void;
  onOpenSettings?: () => void;
  onClose?: () => void;
  flat?: boolean;
}

function useGroupActions({
  onCreateGroup,
  onDropWorkspaceToSection,
}: AiChatSidebarProps) {
  const { collapsedGroups, toggleGroup } = useCollapsedGroups();
  // Blank-area menu「新建分组」: the inline composer lives at the end of the
  // workspace section until the name commits or the edit is cancelled.
  const [creatingGroup, setCreatingGroup] = useState(false);
  const handleCreateGroupCommit = useCallback(
    (name: string): string | null => {
      const error = onCreateGroup?.(name) ?? null;
      if (!error) setCreatingGroup(false);
      return error;
    },
    [onCreateGroup],
  );
  const handleDropWorkspaceToSection = useCallback(
    (workspaceId: string, target: string | null) => {
      // Landing in a collapsed group expands it so the moved row is visible.
      if (target && target !== ARCHIVED_SECTION_ID && collapsedGroups.has(target)) {
        toggleGroup(target);
      }
      onDropWorkspaceToSection?.(workspaceId, target);
    },
    [collapsedGroups, toggleGroup, onDropWorkspaceToSection],
  );
  return {
    creatingGroup, setCreatingGroup, handleCreateGroupCommit,
    collapsedGroups, toggleGroup, handleDropWorkspaceToSection,
  };
}

function useSidebarTree(options: AiChatSidebarProps) {
  const {
    repos = [], sections, activeThreadId, onThreadAction, onCopyThreadId,
    onWorkspaceAlias, onSetWorkspaceArchived, onSetWorkspacePinned,
  } = options;
  const topLevelRepos = useMemo(
    () => (sections ? sections.flatMap((section) => section.repos) : repos),
    [sections, repos],
  );
  // Worktree 子行也进展开集/搜索面板的数据源：跟着父行扁平化。
  const allRepos = useMemo(
    () => topLevelRepos.flatMap((repo) => [repo, ...(repo.worktrees ?? [])]),
    [topLevelRepos],
  );
  // 排序和引擎筛选只作用于侧栏树（全局），⌘L 搜索面板与页签不受影响。
  const { filter: engineFilter, updateFilter } = useSessionEngineFilter();
  const { isRepoExpanded, toggleRepoExpanded } = useExpandedWorkspaces(allRepos, activeThreadId);
  const { workspaceMenu, closeWorkspaceMenu, openWorkspaceMenu, openArchivedMenu } =
    useWorkspaceMenu(onWorkspaceAlias, onSetWorkspaceArchived, onSetWorkspacePinned);
  const { blankMenu, openBlankMenu, closeBlankMenu } = useBlankMenu();
  const { threadMenu, openThreadMenu, closeThreadMenu } = useThreadMenu(
    onThreadAction,
    onCopyThreadId,
  );
  const groups = useGroupActions(options);
  return {
    repos, topLevelRepos, allRepos, engineFilter, updateFilter,
    isRepoExpanded, toggleRepoExpanded, workspaceMenu, closeWorkspaceMenu,
    openWorkspaceMenu, openArchivedMenu, blankMenu, openBlankMenu, closeBlankMenu,
    threadMenu, openThreadMenu, closeThreadMenu, ...groups,
  };
}

type SidebarTree = ReturnType<typeof useSidebarTree>;

function WorkspacePanels({ options, tree }: { options: AiChatSidebarProps; tree: SidebarTree }) {
  const {
    sections, workspaceMonitor, archivedRepos = [], activeThreadId, onThreadSelect,
    onNewSessionInWorkspace, onReorderWorkspaces, onThreadAction, onAddWorkspace,
    onRemoveWorkspace, onNewWorktree, onCreateGroup,
  } = options;
  const {
    repos, topLevelRepos, allRepos, engineFilter, updateFilter,
    isRepoExpanded, toggleRepoExpanded, openWorkspaceMenu, openArchivedMenu,
    openBlankMenu, openThreadMenu, creatingGroup, setCreatingGroup,
    handleCreateGroupCommit, collapsedGroups, toggleGroup, handleDropWorkspaceToSection,
  } = tree;
  const { t } = useTranslation();
  const [workspaceView, setWorkspaceView] = useState<"workspaces" | "archived">("workspaces");
  // Reveal once per explicit destination, including re-focusing a pending
  // draft. Do not undo a subsequent manual collapse on a catalog refresh.
  const revealed = useRef<typeof options.revealWorkspace>(null);
  const target = options.revealWorkspace;
  useLayoutEffect(() => {
    if (!target || target === revealed.current) return;
    const parent = topLevelRepos.find(repo => repo.id === target.id || repo.worktrees?.some(w => w.id === target.id));
    if (!parent) return;
    revealed.current = target;
    setWorkspaceView("workspaces");
    const section = sections?.find(s => s.repos.includes(parent));
    if (section?.id && collapsedGroups.has(section.id)) toggleGroup(section.id);
    if (!isRepoExpanded(parent)) toggleRepoExpanded(parent);
    const child = parent.worktrees?.find(w => w.id === target.id);
    if (child && parent.id) {
      const worktrees = useWorktreeStore.getState();
      if (worktrees.collapsedGroups[parent.id]) worktrees.toggleGroupCollapsed(parent.id);
      if (!isRepoExpanded(child)) toggleRepoExpanded(child);
    }
  }, [target, sections, topLevelRepos, collapsedGroups, toggleGroup, isRepoExpanded, toggleRepoExpanded]);
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <WorkspaceSectionSwitcher
        count={archivedRepos.length}
        view={workspaceView}
        onChange={setWorkspaceView}
        onAddWorkspace={onAddWorkspace}
        headerActions={
          <SessionEngineFilterMenu
            repos={topLevelRepos}
            filter={engineFilter}
            onChange={updateFilter}
          />
        }
      />
      <div className="relative flex min-h-0 flex-1 flex-col">
        <div
          role="tabpanel" id="sidebar-workspaces-panel" aria-labelledby="sidebar-workspaces-tab"
          aria-hidden={workspaceView !== "workspaces"}
          style={{ visibility: workspaceView === "workspaces" ? "visible" : "hidden", pointerEvents: workspaceView === "workspaces" ? "auto" : "none" }}
          className="absolute inset-0 flex min-h-0 flex-col gap-5 overflow-y-auto overscroll-contain scrollbar-none pb-12"
          onContextMenu={onCreateGroup ? openBlankMenu : undefined}
        >
          <>
            <SessionEngineFilterContext.Provider value={engineFilter}>
              <WorkspaceSection
                repos={repos}
                sections={sections}
                beforeTree={workspaceMonitor}
                collapsedGroups={collapsedGroups}
                isRepoExpanded={isRepoExpanded}
                onToggleRepo={toggleRepoExpanded}
                activeThreadId={activeThreadId}
                onThreadSelect={onThreadSelect}
                onThreadAction={onThreadAction}
                onThreadContextMenu={openThreadMenu}
                onRemoveWorkspace={onRemoveWorkspace}
                onNewSessionInWorkspace={onNewSessionInWorkspace}
                onNewWorktree={onNewWorktree}
                onReorderWorkspaces={onReorderWorkspaces}
                onToggleGroup={toggleGroup}
                onGroupAction={options.onGroupAction}
                onStartGroup={onCreateGroup ? () => setCreatingGroup(true) : undefined}
                onRepoContextMenu={openWorkspaceMenu}
                onDropWorkspaceToSection={handleDropWorkspaceToSection}
                creatingGroup={creatingGroup}
                onCreateGroup={onCreateGroup && handleCreateGroupCommit}
                onCreateGroupCancel={() => setCreatingGroup(false)}
              />
            </SessionEngineFilterContext.Provider>
            {allRepos.length === 0 && !sections?.length && !creatingGroup && (
              <p className="px-2 text-body-regular text-text-tertiary">{t("chat.noSessions")}</p>
            )}
          </>
        </div>
        <div role="tabpanel" id="sidebar-archived-panel" aria-labelledby="sidebar-archived-tab" aria-hidden={workspaceView !== "archived"} style={{ visibility: workspaceView === "archived" ? "visible" : "hidden", pointerEvents: workspaceView === "archived" ? "auto" : "none" }} className="absolute inset-0 flex min-h-0 flex-col overflow-y-auto overscroll-contain scrollbar-none pb-12">
          <ArchivedSection
            repos={archivedRepos}
            onRepoContextMenu={openArchivedMenu}
          />
        </div>
      </div>
    </div>
  );
}

export const AiChatSidebar = memo(function AiChatSidebar(options: AiChatSidebarProps = {}) {
  const {
    className, width = 260, rootRef, onThreadSelect, onNewSession, onNewBrowser,
    onOpenPlugins, onOpenMission, onThreadAction, onCopyThreadId, onWorkspaceAlias,
    onSetWorkspaceArchived, onSetWorkspacePinned, onNewWorktree, onDeleteWorktree,
    onCreateGroup, onOpenSettings, onClose, flat = false,
  } = options;
  const { searchOpen, openSearch, closeSearch } = useSearchPalette();
  const tree = useSidebarTree(options);
  const {
    allRepos, workspaceMenu, threadMenu, blankMenu, closeWorkspaceMenu,
    closeThreadMenu, closeBlankMenu, setCreatingGroup,
  } = tree;

  return (
    <aside
      ref={rootRef}
      style={{ width }}
      className={cx(
        "flex h-full shrink-0 flex-col overflow-hidden select-none",
        flat
          ? "bg-background-full"
          : "bg-background-secondary-default",
        className,
      )}
    >
      {!flat && <SidebarDragStrip onClose={onClose} onOpenSearch={openSearch} />}
      <div className="flex min-h-0 w-full flex-1 flex-col gap-3 px-3 pt-3 pb-2">
        {flat && <SidebarBrandRow onOpenSearch={openSearch} />}

        <SidebarPrimaryNav
          onNewSession={onNewSession}
          workspaceChoice={options.workspaceChoice}
          onNewBrowser={onNewBrowser}
          onOpenPlugins={onOpenPlugins}
          onOpenMission={onOpenMission}
        />

        <WorkspacePanels options={options} tree={tree} />
        <SidebarFooter onOpenSettings={onOpenSettings} />
      </div>

      <SessionSearchPalette
        open={searchOpen}
        repos={allRepos}
        onClose={closeSearch}
        onThreadSelect={onThreadSelect}
      />

      <SidebarContextMenus
        workspaceMenu={workspaceMenu}
        threadMenu={threadMenu}
        blankMenu={blankMenu}
        onCloseWorkspaceMenu={closeWorkspaceMenu}
        onCloseThreadMenu={closeThreadMenu}
        onCloseBlankMenu={closeBlankMenu}
        onCreateGroup={onCreateGroup ? () => setCreatingGroup(true) : undefined}
        onWorkspaceAlias={onWorkspaceAlias}
        onSetWorkspaceArchived={onSetWorkspaceArchived}
        onSetWorkspacePinned={onSetWorkspacePinned}
        onNewWorktree={onNewWorktree}
        onDeleteWorktree={onDeleteWorktree}
        onThreadAction={onThreadAction}
        onCopyThreadId={onCopyThreadId}
      />
    </aside>
  );
});
