"use client";

import type { MouseEvent as ReactMouseEvent, ReactNode } from "react";
import { useId, useState } from "react";
import { useTranslation } from "react-i18next";
import ArchiveRestore from "lucide-react/dist/esm/icons/archive-restore";
import { isWeb } from "@/lib/platform";
import FolderInput from "lucide-react/dist/esm/icons/folder-input";
import FolderPlus from "lucide-react/dist/esm/icons/folder-plus";
import Layers from "lucide-react/dist/esm/icons/layers";
import MessageSquarePlus from "lucide-react/dist/esm/icons/message-square-plus";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import Plus from "lucide-react/dist/esm/icons/plus";
import Trash2 from "lucide-react/dist/esm/icons/trash-2";
import { ContextMenu, type ContextMenuEntry } from "@/components/context-menu";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import FolderSymlink from "lucide-react/dist/esm/icons/folder-symlink";
import { WORKSPACE_DROP_TARGET_ATTR, WorkspaceSortableList } from "@/components/application/ai-chat/workspace-sortable-list";
import { Input } from "@/components/base/input/input";
import { RepoItem, SidebarDisclosure } from "@/components/application/ai-chat/repo-tree";
import type { AiChatRepo, AiChatRepoSection, ThreadAction, WorkspaceGroupHandler, WorkspaceGroupAction } from "@/components/application/ai-chat/sidebar-types";
import { cx } from "@/utils/cx";

/** Drop-target container chrome: the drag layer marks the hovered section
 *  with data-drop-hover; group/ungrouped all share the look. */
const dropTargetClasses = cx(
  "flex w-full flex-col rounded-2lg transition-colors duration-150",
  "data-[drop-hover=true]:bg-background-secondary-hover data-[drop-hover=true]:ring-1 data-[drop-hover=true]:ring-border-button-active",
);

/** Workspace group header (› name): click toggles the group's
 *  repo list; collapsed state is owned (and persisted) by the sidebar. */
function GroupHeaderRow({
  section,
  canMove,
  onAction,
  collapsed,
  onToggle,
}: {
  section: AiChatRepoSection;
  canMove: boolean;
  onAction?: WorkspaceGroupHandler;
  collapsed: boolean;
  onToggle: () => void;
}) {
  const { t } = useTranslation();
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  const entries: ContextMenuEntry[] = [];
  if (menu && onAction && section.id) {
    const entry = (id: WorkspaceGroupAction, label: string, Icon: typeof Plus) =>
      entries.push({ id, label, icon: <Icon className="size-4" />, danger: id === "delete",
        onSelect: () => onAction(section.id!, id) });
    if (!isWeb || section.repos.length) entry("newSession", t("chat.newSession"), MessageSquarePlus);
    if (!isWeb) entry("add", t("chat.addWorkspace"), FolderPlus);
    if (canMove) entry("move", t("chat.moveIntoGroup"), FolderInput);
    entry("rename", t("settings.renameGroup"), Pencil);
    entry("delete", t("chat.deleteGroup"), Trash2);
  }
  return (
    <>
      <button
        type="button"
        aria-expanded={!collapsed}
        onClick={onToggle}
        aria-haspopup={onAction ? "menu" : undefined}
        onContextMenu={event => {
          event.preventDefault();
          event.stopPropagation();
          if (onAction) setMenu({ x: event.clientX, y: event.clientY });
        }}
        className="flex min-h-8 w-full cursor-pointer items-center gap-1 rounded-2lg px-1 transition-colors duration-150 ease hover:bg-background-secondary-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring"
      >
        <Layers className="mr-1 size-4 shrink-0 text-foreground-icon-secondary" aria-hidden />
        <span className="min-w-0 truncate text-left text-body-2-medium text-text-primary">
          {section.name}
        </span>
        <span className="mr-auto ml-1 text-caption-2-regular text-text-tertiary">{section.repos.length}</span>
        <ChevronRight
          className={cx(
            "size-3.5 shrink-0 text-foreground-icon-secondary transition-transform duration-200 ease-out motion-reduce:transition-none",
            !collapsed && "rotate-90",
          )}
          aria-hidden
        />
      </button>
      {menu && entries.length > 0 && (
        <ContextMenu {...menu} ariaLabel={section.name} entries={entries} onClose={() => setMenu(null)} />
      )}
    </>
  );
}

/** Inline composer for creating a group straight from the sidebar (blank-area
 *  right-click → 新建分组). Enter commits — validation errors stay inline and
 *  keep the row open; Escape or leaving the field cancels. Same rules as the
 *  settings page's GroupNameEditor, minus the confirm button the narrow
 *  sidebar row has no room for. */
function GroupComposerRow({
  placeholder,
  onCommit,
  onCancel,
}: {
  placeholder: string;
  /** Returns a localized validation error, or null when the name was accepted. */
  onCommit: (name: string) => string | null;
  onCancel: () => void;
}) {
  const [value, setValue] = useState("");
  const [hint, setHint] = useState<string | null>(null);
  return (
    <div className="flex w-full items-center gap-1 rounded-2lg px-1 py-[5px]">
      <ChevronRight className="size-3.5 shrink-0 text-foreground-icon-secondary" aria-hidden />
      <Input
        autoFocus
        size="small"
        className="min-w-0 flex-1"
        placeholder={placeholder}
        isInvalid={Boolean(hint)}
        hint={hint ?? undefined}
        value={value}
        onChange={(v) => {
          setValue(v);
          if (hint) setHint(null);
        }}
        onKeyDown={(e) => {
          // Enter/Escape during IME composition (e.g. picking a Chinese
          // candidate) belong to the IME — never submit or cancel.
          if (e.nativeEvent.isComposing) return;
          if (e.key === "Enter") {
            e.preventDefault();
            setHint(onCommit(value));
          } else if (e.key === "Escape") {
            e.preventDefault();
            onCancel();
          }
        }}
        onBlur={onCancel}
      />
    </div>
  );
}

/** Archived rows retain the shared context menu alongside a direct way back. */
function ArchivedRepoRow({
  repo,
  onContextMenu,
  onUnarchive,
}: {
  repo: AiChatRepo;
  onContextMenu?: (event: ReactMouseEvent<HTMLElement>) => void;
  onUnarchive?: () => void;
}) {
  const { t } = useTranslation();
  const nameId = useId();
  return (
    <div
      onContextMenu={onContextMenu}
      className="flex w-full cursor-default items-center gap-2 rounded-2lg px-2 py-1.5 transition-colors duration-150 hover:bg-background-secondary-hover motion-reduce:transition-none"
    >
      <span className="flex size-6 shrink-0 items-center justify-center" aria-hidden>
        <FolderSymlink className="size-4 text-foreground-icon-tertiary" />
      </span>
      <span
        id={nameId}
        title={repo.originalLabel}
        className="min-w-0 flex-1 truncate text-body-2-medium whitespace-nowrap text-text-tertiary"
      >
        {repo.label}
      </span>
      {onUnarchive && (
        <button
          type="button"
          aria-label={t("chat.unarchiveWorkspace")}
          aria-describedby={nameId}
          title={t("chat.unarchiveWorkspace")}
          onClick={onUnarchive}
          className="flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg text-foreground-icon-secondary outline-none transition-colors duration-150 hover:bg-background-tertiary-hover/55 hover:text-foreground-icon-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring motion-reduce:transition-none"
        >
          <ArchiveRestore aria-hidden className="size-4" />
        </button>
      )}
    </div>
  );
}

export function ArchivedSection({
  repos,
  onRepoContextMenu,
  onSetWorkspaceArchived,
}: {
  repos: AiChatRepo[];
  onRepoContextMenu?: (event: ReactMouseEvent<HTMLElement>, workspaceId: string) => void;
  onSetWorkspaceArchived?: (id: string, archived: boolean) => void;
}) {
  const { t } = useTranslation();
  if (!repos.length) {
    return <p className="px-2 text-body-2-regular text-text-tertiary">{t("chat.noArchivedWorkspaces")}</p>;
  }
  return (
    <div className="flex w-full flex-col gap-1">
      {repos.map((repo) => (
        <ArchivedRepoRow
          key={repo.id ?? repo.label}
          repo={repo}
          onUnarchive={onSetWorkspaceArchived && repo.id ? () => onSetWorkspaceArchived(repo.id!, false) : undefined}
          onContextMenu={
            onRepoContextMenu && repo.id
              ? (event) => onRepoContextMenu(event, repo.id!)
              : undefined
          }
        />
      ))}
    </div>
  );
}

interface WorkspaceSectionProps {
  repos: AiChatRepo[];
  /** Grouped repo tree; absent/empty = legacy flat list. */
  sections?: AiChatRepoSection[];
  collapsedGroups: Set<string>;
  /** Sidebar-owned so expansion survives restarts. */
  isRepoExpanded: (repo: AiChatRepo) => boolean;
  onToggleRepo: (repo: AiChatRepo) => void;
  activeThreadId?: string;
  onThreadSelect?: (id: string) => void;
  onThreadAction?: (id: string, action: ThreadAction) => void;
  /** Right-click on a thread row (thread context menu). */
  onThreadContextMenu?: (event: ReactMouseEvent<HTMLElement>, threadId: string) => void;
  onRemoveWorkspace?: (id: string) => void;
  onNewSessionInWorkspace?: (id: string) => void;
  /** WORKTREES group ＋ / context-menu entry: open the create dialog. */
  onNewWorktree?: (workspaceId: string) => void;
  onReorderWorkspaces?: (orderedIds: string[]) => void;
  onToggleGroup?: (groupId: string) => void;
  onGroupAction?: WorkspaceGroupHandler;
  onStartGroup?: () => void;
  /** Right-click on a repo header row (workspace context menu). */
  onRepoContextMenu?: (event: ReactMouseEvent<HTMLElement>, workspaceId: string) => void;
  /** Drop of a workspace row onto a section container (group id, the
   *  archived sentinel, or null = ungrouped). */
  onDropWorkspaceToSection?: (workspaceId: string, targetSectionId: string | null) => void;
  /** Blank-area menu「新建分组」is pending: render the inline name composer
   *  at the end of the section. */
  creatingGroup?: boolean;
  /** Composer commit: returns a localized validation error to keep the row
   *  open, or null when the name was accepted. */
  onCreateGroup?: (name: string) => string | null;
  onCreateGroupCancel?: () => void;
  beforeTree?: ReactNode;
}

function sectionOrderAfterDrop(
  sections: AiChatRepoSection[] | undefined,
  sectionId: string | null,
  repos: AiChatRepo[],
  pinned: AiChatRepo[],
  regular: AiChatRepo[],
  isPinned: boolean,
  orderedIds: string[],
) {
  // Rebuild the global order: other sections keep theirs, the
  // dragged section takes the new one.
  const sectionOrder = isPinned
    ? [...orderedIds, ...regular.map((repo) => repo.id)]
    : [...pinned.map((repo) => repo.id), ...orderedIds];
  const all = (sections ?? [{ id: null, name: "", repos }]).flatMap(
    (section) =>
      section.id === sectionId
        ? sectionOrder
        : section.repos.map((repo) => repo.id),
  );
  return all.filter((id): id is string => Boolean(id));
}

function WorkspaceRows({
  repos,
  sectionId,
  groupCollapsed = false,
  options,
}: {
  repos: AiChatRepo[];
  sectionId: string | null;
  /** The owning group is collapsed: row headers stay mounted (avatar identity,
   *  see the keepMounted disclosure) while their thread lists fold shut, so
   *  pagination is still recycled like any other collapsed region. */
  groupCollapsed?: boolean;
  options: WorkspaceSectionProps;
}) {
  const {
    sections, isRepoExpanded, onToggleRepo, activeThreadId, onThreadSelect,
    onThreadAction, onThreadContextMenu, onRemoveWorkspace, onNewSessionInWorkspace,
    onNewWorktree, onReorderWorkspaces, onRepoContextMenu, onDropWorkspaceToSection,
  } = options;
  const pinned = repos.filter((repo) => repo.pinned);
  const regular = repos.filter((repo) => !repo.pinned);
  const renderPart = (items: AiChatRepo[], isPinned: boolean) => items.length > 0 && (
    <WorkspaceSortableList
      key={isPinned ? "pinned" : "regular"}
      items={items}
      sectionId={sectionId}
      onDropToSection={onDropWorkspaceToSection}
      onReorder={
        onReorderWorkspaces
          ? (orderedIds) => onReorderWorkspaces(
              sectionOrderAfterDrop(sections, sectionId, repos, pinned, regular, isPinned, orderedIds),
            )
          : undefined
      }
      className={`flex w-full flex-col gap-1${!isPinned && pinned.length > 0 ? " mt-1" : ""}`}
      renderItem={(repo, drag) => (
        <RepoItem
          repo={repo}
          open={!groupCollapsed && isRepoExpanded(repo)}
          onToggleOpen={() => onToggleRepo(repo)}
          activeThreadId={activeThreadId}
          onThreadSelect={onThreadSelect}
          onThreadAction={onThreadAction}
          onThreadContextMenu={onThreadContextMenu}
          onRemove={onRemoveWorkspace}
          onNewSession={onNewSessionInWorkspace}
          onNewWorktree={onNewWorktree}
          onRepoContextMenu={onRepoContextMenu}
          isRepoExpanded={isRepoExpanded}
          onToggleRepo={onToggleRepo}
          onContextMenu={
            onRepoContextMenu && repo.id
              ? (event) => onRepoContextMenu(event, repo.id!)
              : undefined
          }
          isDragging={drag?.isDragging ?? false}
          dragHandleProps={drag?.dragHandleProps ?? null}
        />
      )}
    />
  );
  return <>{renderPart(pinned, true)}{renderPart(regular, false)}</>;
}

/** Sortable workspace tree under the sidebar toolbar.
 *  With workspace groups configured, repos render under collapsible group
 *  headers (工作区二级分类); otherwise the flat list renders unchanged. */
export function WorkspaceSection(props: WorkspaceSectionProps) {
  const {
    repos, sections, collapsedGroups, onToggleGroup, creatingGroup = false,
    onCreateGroup, onCreateGroupCancel, beforeTree,
  } = props;
  const { t } = useTranslation();
  const hasGroups = Boolean(sections?.some((section) => section.id !== null));

  return (
    <div className="flex w-full flex-col gap-2.5">
      {beforeTree}
      {!hasGroups && (
        <div {...{ [WORKSPACE_DROP_TARGET_ATTR]: "" }} className={dropTargetClasses}>
          <WorkspaceRows repos={repos} sectionId={null} options={props} />
        </div>
      )}
      {hasGroups &&
        sections!.map((section) =>
          section.id === null ? (
            <div key="ungrouped" {...{ [WORKSPACE_DROP_TARGET_ATTR]: "" }} className={dropTargetClasses}>
              <SidebarDisclosure expanded keepMounted>
                <WorkspaceRows repos={section.repos} sectionId={null} options={props} />
              </SidebarDisclosure>
            </div>
          ) : (
            // Empty groups stay visible: the sidebar is where groups are
            // created now, so a fresh group must show up before it has
            // members.
            <div key={section.id} {...{ [WORKSPACE_DROP_TARGET_ATTR]: section.id }} className={dropTargetClasses}>
              <GroupHeaderRow
                section={section}
                canMove={sections!.some(other => other.id !== section.id && other.repos.some(r => !r.worktree))}
                onAction={props.onGroupAction}
                collapsed={collapsedGroups.has(section.id)}
                onToggle={() => onToggleGroup?.(section.id!)}
              />
              {/* keepMounted: a collapsed group keeps its rows in the DOM so
                  re-expanding does not recreate the row avatars (a fresh
                  `<img>` flashes the folder glyph before its first paint).
                  Thread lists still fold shut inside the hidden rows. */}
              <SidebarDisclosure
                expanded={!collapsedGroups.has(section.id)}
                className="pl-3"
                keepMounted
              >
                {!section.repos.length && (
                  <div className="my-1 flex flex-col items-start gap-1 border-l border-border-button-default py-1 pl-3 text-caption-1-regular text-text-tertiary">
                    {t("chat.emptyGroup")}
                    {!isWeb && props.onGroupAction && (
                      <button type="button" className="flex cursor-pointer items-center gap-1.5 rounded-md py-1 text-button-ghost-foreground hover:underline"
                        onClick={() => props.onGroupAction?.(section.id!, "add")}>
                        <FolderPlus className="size-3.5" aria-hidden />{t("chat.addWorkspace")}
                      </button>
                    )}
                  </div>
                )}
                <WorkspaceRows
                  repos={section.repos}
                  sectionId={section.id}
                  groupCollapsed={collapsedGroups.has(section.id)}
                  options={props}
                />
              </SidebarDisclosure>
            </div>
          ),
        )}
      {!creatingGroup && props.onStartGroup && (
        <button type="button" onClick={props.onStartGroup}
          className="flex min-h-8 w-full cursor-pointer items-center gap-2 rounded-2lg px-1 text-caption-1-medium text-text-tertiary transition-colors duration-150 hover:bg-background-secondary-hover motion-reduce:transition-none">
          <Plus className="size-4" aria-hidden />{t("chat.newGroup")}
        </button>
      )}
      {creatingGroup && onCreateGroup && (
        <GroupComposerRow
          placeholder={t("settings.newGroupPlaceholder")}
          onCommit={onCreateGroup}
          onCancel={onCreateGroupCancel ?? (() => {})}
        />
      )}
    </div>
  );
}
