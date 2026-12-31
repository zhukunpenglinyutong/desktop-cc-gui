"use client";

import type { MouseEvent as ReactMouseEvent, PointerEvent as ReactPointerEvent } from "react";
import { useCallback, useRef } from "react";
import { useTranslation } from "react-i18next";
import FolderOpen from "lucide-react/dist/esm/icons/folder-open";
import FolderSymlink from "lucide-react/dist/esm/icons/folder-symlink";
import MessageSquarePlus from "lucide-react/dist/esm/icons/message-square-plus";
import Menu from "lucide-react/dist/esm/icons/menu";
import Pin from "lucide-react/dist/esm/icons/pin";
import Plus from "lucide-react/dist/esm/icons/plus";
import X from "lucide-react/dist/esm/icons/x";
import { WorkspaceAvatar } from "@/components/application/ai-chat/workspace-avatar";
import type { AiChatRepo, ThreadAction } from "@/components/application/ai-chat/sidebar-types";
import { cx } from "@/utils/cx";
import { threadMatchesEngines, useSessionEngineFilterView } from "@/components/application/ai-chat/session-engine-filter";
import { RepoThreadList } from "./repo-thread-list";
import { WorktreeGroup } from "./repo-worktrees";
import { ThreadStatusDot, aggregateRunState, hasEngineMatch } from "./repo-status";

export { SidebarDisclosure } from "./sidebar-disclosure";

/** Immediate drag entry attached to a repo row's grip handle. */
interface DragHandleProps {
  onPointerDown: (event: ReactPointerEvent) => void;
}

interface RepoHeaderProps {
  repo: AiChatRepo;
  expanded: boolean;
  isDragging: boolean;
  dragHandleProps: DragHandleProps | null;
  hasHoverActions: boolean;
  /** Pointer-down position on the merged folder/grip button: a press that
   *  travels past the threshold is a reorder drag, so its trailing click must
   *  not toggle the row. */
  dragDownPos: { current: { x: number; y: number } | null };
  onToggleOpen: () => void;
  onNewSession?: (id: string) => void;
  onRemove?: (id: string) => void;
  onContextMenu?: (event: ReactMouseEvent<HTMLElement>) => void;
}

function RepoDragHandle({
  repo, expanded, isDragging, dragHandleProps, dragDownPos, onToggleOpen, dimmed,
}: RepoHeaderProps & { dimmed: boolean }) {
  const { t } = useTranslation();
  const Icon = expanded ? FolderOpen : FolderSymlink;
  const collapseLabel = expanded ? t("chat.collapseWorkspace") : t("chat.expandWorkspace");
  return (
    <button
      type="button"
      aria-label={collapseLabel}
      title={dragHandleProps ? t("chat.dragToReorder") : collapseLabel}
      onPointerDown={(event) => {
        if (!dragHandleProps) return;
        event.stopPropagation();
        dragDownPos.current = { x: event.clientX, y: event.clientY };
        dragHandleProps.onPointerDown(event);
      }}
      onClick={(event) => {
        event.stopPropagation();
        if (dragDownPos.current) {
          const dx = Math.abs(event.clientX - dragDownPos.current.x);
          const dy = Math.abs(event.clientY - dragDownPos.current.y);
          dragDownPos.current = null;
          if (dx + dy > 4) return;
        }
        onToggleOpen();
      }}
      className={cx(
        "relative -m-0.5 size-6 shrink-0 cursor-pointer rounded-md transition-colors duration-150 hover:bg-background-tertiary-hover/55",
        dragHandleProps && "group-hover:cursor-grab",
        isDragging && "cursor-grabbing",
      )}
    >
      {/* One slot, two affordances: the repo's GitHub owner avatar when its
          origin remote has one (else the folder glyph); on row hover it
          fades out and the reorder grip fades in (when reorder is
          enabled). Plain click toggles collapse; press-and-move drags. */}
      <span
        className={cx(
          "absolute inset-0 flex items-center justify-center transition-opacity duration-150",
          dimmed && "opacity-50",
          dragHandleProps && "group-hover:opacity-0",
        )}
        aria-hidden
      >
        <WorkspaceAvatar
          path={repo.path}
          fallback={<Icon className="size-4 text-foreground-icon-secondary" />}
        />
      </span>
      {dragHandleProps && (
        <span
          className="absolute inset-0 flex items-center justify-center opacity-0 transition-opacity duration-150 group-hover:opacity-100"
          aria-hidden
        >
          <Menu className="size-4 text-foreground-icon-secondary group-hover:text-foreground-icon-primary" />
        </span>
      )}
    </button>
  );
}

function RepoHoverActions({
  repo, onNewSession, onRemove,
}: Pick<RepoHeaderProps, "repo" | "onNewSession" | "onRemove">) {
  const { t } = useTranslation();
  return (
    <span className="ml-auto hidden shrink-0 items-center gap-1.5 group-hover:inline-flex">
      {repo.id && onNewSession && (
        <button
          type="button"
          aria-label={t("chat.newSession")}
          title={t("chat.newSession")}
          onClick={(event) => {
            event.stopPropagation();
            onNewSession(repo.id!);
          }}
          className="cursor-pointer text-foreground-icon-secondary hover:text-foreground-icon-primary"
        >
          <Plus className="size-4" aria-hidden />
        </button>
      )}
      {repo.id && onRemove && (
        <button
          type="button"
          aria-label={t("chat.removeWorkspace")}
          title={t("chat.removeWorkspace")}
          onClick={(event) => {
            event.stopPropagation();
            onRemove(repo.id!);
          }}
          className="cursor-pointer text-foreground-icon-secondary hover:text-foreground-icon-primary"
        >
          <X className="size-4" aria-hidden />
        </button>
      )}
    </span>
  );
}

/** The repo row itself: merged folder/reorder-grip button, label, hover
 *  actions (new session / remove) and the thread count chip. Right-click
 *  bubbles to the workspace context menu via `onContextMenu`. */
function RepoHeaderRow(props: RepoHeaderProps) {
  const { repo, expanded, hasHoverActions, onToggleOpen, onContextMenu } = props;
  const { t } = useTranslation();
  // 工作区行透传名下所有会话（含 worktree 子工作区）的运行状态：任意线程
  // 流式中即在前方显示同一个呼吸点；全部在退避重试时降为静态点。
  const { running, retrying } = aggregateRunState(repo);
  // 引擎筛选生效时计数显示「匹配 / 总数」，没有匹配会话的工作区变暗但不隐藏
  // （仍可右键、新建会话）。运行状态点仍按全部会话聚合，不漏掉被筛掉的运行会话。
  const { hidden } = useSessionEngineFilterView();
  const filtering = hidden.length > 0;
  const matched = filtering
    ? repo.threads.filter((thread) => threadMatchesEngines(thread, hidden)).length
    : repo.threads.length;
  const dimmed = filtering && !hasEngineMatch(repo, hidden);
  return (
    <div
      onContextMenu={onContextMenu}
      className="group flex w-full cursor-pointer items-center gap-2 rounded-2lg p-2 transition-colors duration-150 ease hover:bg-background-secondary-hover"
    >
      <RepoDragHandle {...props} dimmed={dimmed} />
      {/* Row body toggles as its own button, keeping the folder/drag handle
          and hover actions as sibling controls instead of nested ones. */}
      <button
        type="button"
        aria-expanded={expanded}
        onClick={onToggleOpen}
        className="flex min-w-0 flex-1 cursor-pointer items-center text-left"
      >
        <ThreadStatusDot streaming={running} retrying={retrying} unseen={false} />
        <span
          title={repo.originalLabel}
          className={cx(
            "truncate text-body-2-medium whitespace-nowrap text-text-secondary",
            running && "ml-1.5",
            dimmed && "opacity-50",
          )}
        >
          {repo.label}
        </span>
        {repo.pinned && (
          <>
            <Pin className="ml-1 size-3 shrink-0 text-foreground-icon-secondary" aria-hidden />
            {/* The glyph is decorative; screen readers hear the state as part
                of the row button's name. */}
            <span className="sr-only">{t("chat.workspacePinned")}</span>
          </>
        )}
        {repo.labelSuffix && (
          <span className="ws-label-badge ml-1.5 shrink-0">
            {repo.labelSuffix}
          </span>
        )}
      </button>
      {hasHoverActions && <RepoHoverActions {...props} />}
      <span
        className={cx(
          "text-caption-2-medium text-text-tertiary tabular-nums",
          hasHoverActions ? "group-hover:hidden" : "ml-auto",
        )}
      >
        {matched}
        {filtering && <span className="opacity-60">/{repo.threads.length}</span>}
      </span>
    </div>
  );
}

interface RepoItemProps {
  repo: AiChatRepo;
  /** Expanded state, owned by the sidebar so it can persist across restarts. */
  open: boolean;
  onToggleOpen?: () => void;
  activeThreadId?: string;
  onThreadSelect?: (id: string) => void;
  onThreadAction?: (id: string, action: ThreadAction) => void;
  /** Right-click on a thread row: opens the thread context menu. */
  onThreadContextMenu?: (event: ReactMouseEvent<HTMLElement>, id: string) => void;
  onRemove?: (id: string) => void;
  /** Per-row + button: start a new chat in this workspace. */
  onNewSession?: (id: string) => void;
  /** Right-click on the repo header row: opens the workspace menu. */
  onContextMenu?: (event: ReactMouseEvent<HTMLElement>) => void;
  /** Right-click on a worktree child row: same menu, worktree entries. */
  onRepoContextMenu?: (event: ReactMouseEvent<HTMLElement>, workspaceId: string) => void;
  /** WORKTREES group ＋ button: open the create dialog for this repo. */
  onNewWorktree?: (workspaceId: string) => void;
  /** Expansion state accessors for worktree child rows (sidebar-owned). */
  isRepoExpanded?: (repo: AiChatRepo) => boolean;
  onToggleRepo?: (repo: AiChatRepo) => void;
  /** Drag-handle reorder in progress for this row. */
  isDragging?: boolean;
  /** Immediate drag entry attached to the row's grip handle. */
  dragHandleProps?: DragHandleProps | null;
}

/** Expandable repo folder: clicking the row (or the folder icon) toggles the
 *  thread list; row hover reveals per-row actions — new session, drag
 *  handle (press to reorder, no long-press), remove. */
export function RepoItem({
  repo,
  open,
  onToggleOpen,
  activeThreadId,
  onThreadSelect,
  onThreadAction,
  onThreadContextMenu,
  onRemove,
  onNewSession,
  onContextMenu,
  onRepoContextMenu,
  onNewWorktree,
  isRepoExpanded,
  onToggleRepo,
  isDragging = false,
  dragHandleProps = null,
}: RepoItemProps) {
  const { t } = useTranslation();
  const dragDownPos = useRef<{ x: number; y: number } | null>(null);
  const expanded = open;
  const toggleOpen = useCallback(() => onToggleOpen?.(), [onToggleOpen]);
  const hasHoverActions = Boolean(
    (repo.id && onNewSession) || dragHandleProps || (repo.id && onRemove),
  );

  return (
    <div className="flex w-full flex-col">
      <RepoHeaderRow
        repo={repo}
        expanded={expanded}
        isDragging={isDragging}
        dragHandleProps={dragHandleProps}
        hasHoverActions={hasHoverActions}
        dragDownPos={dragDownPos}
        onToggleOpen={toggleOpen}
        onNewSession={onNewSession}
        onRemove={onRemove}
        onContextMenu={onContextMenu}
      />
      <RepoThreadList
        expanded={expanded}
        threads={repo.threads}
        threadLimit={repo.threadLimit}
        activeThreadId={activeThreadId}
        onThreadSelect={onThreadSelect}
        onThreadAction={onThreadAction}
        onThreadContextMenu={onThreadContextMenu}
        trailing={
          <>
            {repo.id && !repo.threads.length && onNewSession && (
              <button
                type="button"
                className="ml-7 flex cursor-pointer items-center gap-1.5 self-start rounded-md px-1 py-1 text-caption-1-medium text-button-ghost-foreground hover:underline"
                onClick={() => onNewSession(repo.id!)}
              >
                <MessageSquarePlus className="size-3.5" aria-hidden />
                {t("chat.newSession")}
              </button>
            )}
            {isRepoExpanded && onToggleRepo && (
              <WorktreeGroup
                parent={repo}
                parentOpen={expanded}
                activeThreadId={activeThreadId}
                isRepoExpanded={isRepoExpanded}
                onToggleRepo={onToggleRepo}
                onThreadSelect={onThreadSelect}
                onThreadAction={onThreadAction}
                onThreadContextMenu={onThreadContextMenu}
                onRepoContextMenu={onRepoContextMenu}
                onNewWorktree={onNewWorktree}
                onNewSession={onNewSession}
              />
            )}
          </>
        }
      />
    </div>
  );
}
