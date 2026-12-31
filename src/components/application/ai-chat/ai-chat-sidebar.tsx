"use client";

import type { ReactNode, Ref } from "react";
import { memo, useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { isWeb } from "@/lib/platform";
import { useWorktreeStore } from "@/features/worktree/store";
import Archive from "lucide-react/dist/esm/icons/archive";
import ArrowLeft from "lucide-react/dist/esm/icons/arrow-left";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import ChevronsDownUp from "lucide-react/dist/esm/icons/chevrons-down-up";
import Undo2 from "lucide-react/dist/esm/icons/undo-2";
import FolderPlus from "lucide-react/dist/esm/icons/folder-plus";
import { WORKSPACE_DROP_TARGET_ATTR } from "./workspace-sortable-list";
import {
  ARCHIVED_SECTION_ID,
  useCollapsedGroups,
  useExpandedWorkspaces,
  useWorkspaceCollapseScroll,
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

const buttonBase = "flex cursor-pointer items-center outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-border-focus-ring motion-reduce:transition-none";
const toolbarButton = cx(
  buttonBase, "size-7 justify-center rounded-full text-foreground-icon-secondary disabled:cursor-default disabled:opacity-40",
  "enabled:hover:bg-background-tertiary-hover/55 enabled:hover:text-foreground-icon-primary",
);
const archiveButton = cx(
  buttonBase, "min-w-0 gap-2 rounded-lg px-2 text-body-2-medium text-text-primary/80 hover:bg-background-secondary-hover hover:text-text-primary",
);
const dropHighlight = "data-[drop-hover=true]:bg-background-secondary-hover data-[drop-hover=true]:ring-1 data-[drop-hover=true]:ring-border-button-active";

function WorkspaceToolbar({ tree, onToggleAll, onAddWorkspace }: {
  tree: SidebarTree;
  onToggleAll: () => void;
  onAddWorkspace?: () => void;
}) {
  const { t } = useTranslation();
  const { topLevelRepos, canRestore, canCollapse, engineFilter, updateFilter } = tree;
  const label = t(canRestore ? "chat.restoreExpandedWorkspaces" : "chat.collapseAllWorkspaces");
  const Icon = canRestore ? Undo2 : ChevronsDownUp;
  return (
    <div className="@container mb-2 shrink-0 border-b border-border-button-default/60 pb-2">
      <div className="flex flex-wrap items-center justify-between gap-y-1 @max-[205px]:-mx-1">
        <h2
          id="sidebar-workspaces-heading"
          {...{ [WORKSPACE_DROP_TARGET_ATTR]: "" }}
          className={cx(
            "flex min-h-7 items-center gap-1.5 rounded-lg pl-2 text-body-2-semibold text-text-primary/80",
            "@max-[205px]:gap-1 @max-[205px]:pl-1 @max-[205px]:text-caption-1-semibold",
            dropHighlight,
          )}
        >
          {t("chat.workspaces")} <span className="text-caption-2-medium text-text-tertiary tabular-nums">{topLevelRepos.length}</span>
        </h2>
        <div className="ml-auto flex shrink-0 items-center gap-0.5 @max-[205px]:gap-0">
          <button
            type="button"
            title={label}
            aria-label={label}
            aria-controls="sidebar-workspaces-panel"
            disabled={!canRestore && !canCollapse}
            onClick={onToggleAll}
            className={cx(toolbarButton, canRestore && "text-button-ghost-foreground")}
          >
            <Icon className="size-4" aria-hidden />
          </button>
          <SessionEngineFilterMenu repos={topLevelRepos} filter={engineFilter} onChange={updateFilter} />
          {!isWeb && (
            <button type="button" aria-label={t("chat.addWorkspace")} title={t("chat.addWorkspaceHint")} onClick={onAddWorkspace} className={toolbarButton}>
              <FolderPlus className="size-4" aria-hidden />
            </button>
          )}
        </div>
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
  // 排序和引擎筛选只作用于侧栏树（全局），⌘L 搜索面板与页签不受影响。
  const { filter: engineFilter, updateFilter } = useSessionEngineFilter();
  const expansion = useExpandedWorkspaces(topLevelRepos, activeThreadId);
  const { workspaceMenu, closeWorkspaceMenu, openWorkspaceMenu, openArchivedMenu } =
    useWorkspaceMenu(onWorkspaceAlias, onSetWorkspaceArchived, onSetWorkspacePinned);
  const { blankMenu, openBlankMenu, closeBlankMenu } = useBlankMenu();
  const { threadMenu, openThreadMenu, closeThreadMenu } = useThreadMenu(
    onThreadAction,
    onCopyThreadId,
  );
  const groups = useGroupActions(options);
  return {
    repos, topLevelRepos, engineFilter, updateFilter, ...expansion,
    workspaceMenu, closeWorkspaceMenu,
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
    repos, topLevelRepos, allRepos, engineFilter,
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

  const archived = workspaceView === "archived";
  const openArchive = useRef<HTMLButtonElement>(null);
  const goBack = useRef<HTMLButtonElement>(null);
  const focusAfterSwitch = useRef<HTMLButtonElement | null>(null);
  useLayoutEffect(() => {
    focusAfterSwitch.current?.focus({ preventScroll: true });
    focusAfterSwitch.current = null;
  }, [workspaceView]);

  const { list, handleToggleAll } = useWorkspaceCollapseScroll(tree, archived);

  return (
    <div className="relative min-h-0 flex-1">
      {/* Each view owns its fixed chrome. Hiding the archive entry must not
          resize the workspace scroller and clamp its position at the end. */}
      <div
        aria-hidden={archived}
        {...(archived ? { inert: "" } : {})}
        className={cx("absolute inset-0 flex flex-col", archived && "invisible pointer-events-none")}
      >
        <WorkspaceToolbar tree={tree} onToggleAll={handleToggleAll} onAddWorkspace={onAddWorkspace} />
        {/* Browser scroll anchoring competes with explicit undo and can
            follow the old row even after a wheel gesture cancelled it. */}
        <div
          id="sidebar-workspaces-panel" role="region" aria-labelledby="sidebar-workspaces-heading"
          ref={list}
          className="flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto overscroll-contain scrollbar-none pb-12 [overflow-anchor:none]"
          onContextMenu={onCreateGroup ? openBlankMenu : undefined}
        >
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
        </div>
        <div className="-mb-1.5 shrink-0 border-t border-separator-border pt-1.5">
          <button
            id="sidebar-open-archive" type="button" ref={openArchive}
            {...{ [WORKSPACE_DROP_TARGET_ATTR]: ARCHIVED_SECTION_ID }}
            aria-label={t("chat.archivedWorkspaces", { count: archivedRepos.length })}
            aria-controls="sidebar-archived-panel"
            onClick={() => {
              focusAfterSwitch.current = goBack.current;
              setWorkspaceView("archived");
            }}
            className={cx(archiveButton, "min-h-9 w-full", dropHighlight)}
          >
            <Archive className="size-4 shrink-0 text-foreground-icon-secondary" aria-hidden />
            {t("chat.archived")} <span className="ml-auto text-caption-2-medium text-text-tertiary tabular-nums">{archivedRepos.length}</span>
            <ChevronRight className="size-3.5 shrink-0 text-foreground-icon-secondary" aria-hidden />
          </button>
        </div>
      </div>
      <div
        aria-hidden={!archived}
        {...(!archived ? { inert: "" } : {})}
        className={cx("absolute inset-0 flex flex-col", !archived && "invisible pointer-events-none")}
      >
        <div className="mb-2 shrink-0 border-b border-border-button-default/60 pb-2">
          <button
            id="sidebar-back-to-workspaces" type="button" ref={goBack}
            aria-label={t("chat.backToWorkspaces")} title={t("chat.backToWorkspaces")}
            aria-controls="sidebar-workspaces-panel"
            onClick={() => {
              focusAfterSwitch.current = openArchive.current;
              setWorkspaceView("workspaces");
            }}
            className={cx(archiveButton, "min-h-7")}
          >
            <ArrowLeft className="size-4 shrink-0" aria-hidden />
            {t("chat.archived")} <span className="text-caption-2-medium text-text-tertiary tabular-nums">{archivedRepos.length}</span>
          </button>
        </div>
        <div
          id="sidebar-archived-panel" role="region"
          aria-label={t("chat.archivedWorkspaces", { count: archivedRepos.length })}
          className="min-h-0 flex-1 overflow-y-auto overscroll-contain scrollbar-none pb-12"
        >
          <ArchivedSection
            repos={archivedRepos}
            onRepoContextMenu={openArchivedMenu}
            onSetWorkspaceArchived={options.onSetWorkspaceArchived}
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
