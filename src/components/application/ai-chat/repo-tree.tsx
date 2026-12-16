"use client";

import type { MouseEvent as ReactMouseEvent, PointerEvent as ReactPointerEvent, ReactNode } from "react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import ChevronUp from "lucide-react/dist/esm/icons/chevron-up";
import FolderOpen from "lucide-react/dist/esm/icons/folder-open";
import FolderSymlink from "lucide-react/dist/esm/icons/folder-symlink";
import GitBranch from "lucide-react/dist/esm/icons/git-branch";
import Menu from "lucide-react/dist/esm/icons/menu";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import Pin from "lucide-react/dist/esm/icons/pin";
import Plus from "lucide-react/dist/esm/icons/plus";
import Trash2 from "lucide-react/dist/esm/icons/trash-2";
import X from "lucide-react/dist/esm/icons/x";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { WorkspaceAvatar } from "@/components/application/ai-chat/workspace-avatar";
import { paginateThreads } from "@/components/application/ai-chat/repo-pagination";
import { ipc } from "@/lib/ipc";
import { useWorktreeStore } from "@/features/worktree/store";
import { WorktreeProgressRow } from "@/features/worktree/WorktreeProgressRow";
import { WorktreeBadgeChips } from "@/components/application/ai-chat/worktree-badge-chips";
import type { AiChatRepo, AiChatThread, ThreadAction } from "@/components/application/ai-chat/sidebar-types";
import { useDragSource } from "@/features/chat/split/drag";
import { sessionFromThreadId } from "@/features/chat/split/store";
import { cx } from "@/utils/cx";
import {
  engineDisplayName,
  groupThreadsByEngine,
  threadMatchesEngines,
  useSessionEngineFilterView,
} from "@/components/application/ai-chat/session-engine-filter";

/** Streaming/unseen status dot on a thread row; renders nothing when the
 *  thread is neither streaming nor waiting to be seen. */
function ThreadStatusDot({
  streaming,
  retrying,
  unseen,
}: {
  streaming: boolean;
  retrying: boolean;
  unseen: boolean;
}) {
  const { t } = useTranslation();
  if (streaming) {
    return (
      <span
        className={cx(
          "sidebar-thread-status sidebar-thread-status-processing",
          retrying && "sidebar-thread-status-retrying",
        )}
        role="status"
        aria-label={t("chat.sessionRunning")}
        title={t("chat.sessionRunning")}
      />
    );
  }
  if (unseen) {
    return (
      <span
        className="sidebar-thread-status sidebar-thread-status-unseen"
        aria-label={t("chat.sessionUnseen")}
        title={t("chat.sessionUnseen")}
      />
    );
  }
  return null;
}

/** Aggregate run state of every session a workspace owns, worktree
 *  descendants included: breathing when any turn streams, static when every
 *  streaming turn is in provider backoff. */
function aggregateRunState(repo: AiChatRepo): { running: boolean; retrying: boolean } {
  let running = false;
  let allRetrying = true;
  const visit = (node: AiChatRepo) => {
    for (const thread of node.threads) {
      if (!thread.streaming) continue;
      running = true;
      if (!thread.retrying) allRetrying = false;
    }
    node.worktrees?.forEach(visit);
  };
  visit(repo);
  return { running, retrying: running && allRetrying };
}

/** Any session of the workspace or its worktree descendants passes the
 *  engine filter: a parent whose matches all live in worktrees stays lit. */
function hasEngineMatch(repo: AiChatRepo, hidden: readonly string[]): boolean {
  return (
    repo.threads.some((thread) => threadMatchesEngines(thread, hidden)) ||
    (repo.worktrees ?? []).some((child) => hasEngineMatch(child, hidden))
  );
}

/** Row-hover actions (pin / rename / delete). Drafts only offer delete. */
function ThreadHoverActions({
  id,
  pinned,
  isDraft,
  onAction,
}: {
  id: string;
  pinned: boolean;
  isDraft: boolean;
  onAction?: (id: string, action: ThreadAction) => void;
}) {
  const { t } = useTranslation();
  if (!onAction) return null;
  const iconClass = "text-foreground-icon-secondary hover:text-foreground-icon-primary";
  return (
    <span className="hidden shrink-0 items-center gap-1.5 group-hover:inline-flex">
      {!isDraft && (
        <button
          type="button"
          aria-label={pinned ? t("chat.unpin") : t("chat.pin")}
          onClick={(event) => {
            event.stopPropagation();
            onAction(id, "pin");
          }}
          className={iconClass}
        >
          <Pin className="size-3.5" aria-hidden />
        </button>
      )}
      {!isDraft && (
        <button
          type="button"
          aria-label={t("chat.renameSession")}
          onClick={(event) => {
            event.stopPropagation();
            onAction(id, "rename");
          }}
          className={iconClass}
        >
          <Pencil className="size-3.5" aria-hidden />
        </button>
      )}
      <button
        type="button"
        aria-label={t("chat.deleteSession")}
        onClick={(event) => {
          event.stopPropagation();
          onAction(id, "delete");
        }}
        className={iconClass}
      >
        <Trash2 className="size-3.5" aria-hidden />
      </button>
    </span>
  );
}

/** Chat row under an open repo — indented 36px, relative-time chip on the
 *  right, hover action icons (pin / rename / delete; archive lives in the
 *  right-click menu only). */
function ThreadItem({
  id,
  label,
  engine,
  time,
  pinned = false,
  isSelected = false,
  streaming = false,
  retrying = false,
  unseen = false,
  isDraft = false,
  filteredOut = false,
  tabIndex,
  onSelect,
  onAction,
  onContextMenu,
}: AiChatThread & {
  /** The open session sits outside the engine filter: kept (dimmed) so the
   *  selection never vanishes; it hides once the user switches away. */
  filteredOut?: boolean;
  tabIndex?: number;
  onSelect?: (id: string) => void;
  onAction?: (id: string, action: ThreadAction) => void;
  /** Right-click anywhere on the row: opens the thread context menu. */
  onContextMenu?: (event: ReactMouseEvent<HTMLElement>, id: string) => void;
}) {
  // 拖到中心区 = 分屏（边=切分到那一侧，中心=替换/互换）：会话在按下时才查，
  // 免得每一行都订阅整个会话列表。
  const { t } = useTranslation();
  const startDrag = useDragSource(
    useCallback(() => {
      const session = sessionFromThreadId(id);
      return session ? { kind: "session" as const, session, label } : null;
    }, [id, label]),
  );
  return (
    <div
      onContextMenu={
        id && onContextMenu ? (event) => onContextMenu(event, id) : undefined
      }
      className={cx(
        "group flex w-full items-center gap-2.5 pr-2 pl-9",
        filteredOut && "opacity-50",
      )}
    >
      {/* The row body is the button; hover actions sit beside it so no
          control nests inside another. */}
      <button
        type="button"
        tabIndex={tabIndex}
        aria-current={isSelected ? "page" : undefined}
        onPointerDown={startDrag}
        onClick={() => id && onSelect?.(id)}
        className={cx(
          "flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 rounded-2lg py-[5px] text-left transition-colors duration-150 ease",
          isSelected ? "bg-background-secondary-hover" : "hover:bg-background-secondary-hover",
        )}
      >
        {engine && (
          <EngineIcon
            engine={engine}
            size={12}
            className="size-3 shrink-0 text-foreground-icon-secondary"
          />
        )}
        <ThreadStatusDot streaming={streaming} retrying={retrying} unseen={unseen} />
        {/* Native title tooltip: hover a moment to read the full title when
            the row truncates it (same pattern as the repo row below). */}
        <span
          className="min-w-0 flex-1 truncate text-body-2-medium text-text-secondary"
          title={filteredOut ? `${label}\n${t("chat.engineFilterKeptActive")}` : label}
        >
          {pinned && (
            <Pin
              fill="currentColor"
              className="mr-1 inline size-3 text-foreground-icon-secondary"
              aria-hidden
            />
          )}
          {label}
        </span>
      </button>
      {id && (
        <ThreadHoverActions id={id} pinned={pinned} isDraft={isDraft} onAction={onAction} />
      )}
      {time ? (
        <span className="inline-flex shrink-0 items-center justify-center rounded-sm bg-background-tertiary-default px-1 py-px text-caption-2-medium whitespace-nowrap text-text-secondary group-hover:hidden">
          {time}
        </span>
      ) : null}
    </div>
  );
}

/**
 * Curved tree connector (Figma "Vector 132"): a vertical guide dropping from
 * the repo's folder icon with a rounded elbow into each thread row.
 */
function TreeConnector({ count }: { count: number }) {
  // Rows are 28px tall (py-[5px] + 18px line-height) with a 2px gap,
  // and the container's pt-0.5 pushes the first row down 2px.
  const rowPitch = 30; // 28px row + 2px gap
  const firstCenter = 16; // 2px container padding + half of the 28px row
  const height = firstCenter + rowPitch * (count - 1) + 1;
  return (
    <svg
      aria-hidden
      width="12"
      height={height}
      viewBox={`0 0 12 ${height}`}
      fill="none"
      className="pointer-events-none absolute top-0 left-[16.5px] text-foreground-icon-quaternary"
    >
      {Array.from({ length: count }, (_, i) => {
        const y = firstCenter + rowPitch * i;
        return (
          <path
            key={y}
            d={`M0.5 0 V${y - 5} Q0.5 ${y} 5.5 ${y} H11.5`}
            stroke="currentColor"
            strokeWidth="1"
          />
        );
      })}
    </svg>
  );
}

/** Immediate drag entry attached to a repo row's grip handle. */
interface DragHandleProps {
  onPointerDown: (event: ReactPointerEvent) => void;
}

/** The repo row itself: merged folder/reorder-grip button, label, hover
 *  actions (new session / remove) and the thread count chip. Right-click
 *  bubbles to the workspace context menu via `onContextMenu`. */
function RepoHeaderRow({
  repo,
  expanded,
  isDragging,
  dragHandleProps,
  hasHoverActions,
  dragDownPos,
  onToggleOpen,
  onNewSession,
  onRemove,
  onContextMenu,
}: {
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
}) {
  const { t } = useTranslation();
  const Icon = expanded ? FolderOpen : FolderSymlink;
  const collapseLabel = expanded ? t("chat.collapseWorkspace") : t("chat.expandWorkspace");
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
      {hasHoverActions && (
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
      )}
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

/** A worktree child row: branch icon + branch label + optional PR badge;
 *  click toggles its own thread list, right-click opens the workspace menu
 *  (which renders worktree entries for it). */
function WorktreeChildRow({
  repo,
  expanded,
  active,
  onToggleOpen,
  onNewSession,
  onContextMenu,
}: {
  repo: AiChatRepo;
  expanded: boolean;
  /** This worktree owns the active session. */
  active: boolean;
  onToggleOpen: () => void;
  /** Per-row + button: start a new chat in this worktree workspace. */
  onNewSession?: (workspaceId: string) => void;
  onContextMenu?: (event: ReactMouseEvent<HTMLElement>) => void;
}) {
  const { t } = useTranslation();
  const missing = useWorktreeStore((s) =>
    repo.path ? s.missingPaths[repo.path] === true : false,
  );
  // 收起时把线程运行状态聚合到本行（展开时各线程行自己带状态点）：任一
  // 线程流式中即显示呼吸点；全部流式线程都在退避重试时降为静态点，与会
  // 话行 / 页签同一套 `sidebar-thread-status` 视觉语言。更深的 worktree
  // 子级会话一并计入。
  const { running, retrying } = aggregateRunState(repo);
  const { hidden } = useSessionEngineFilterView();
  const dimmed = hidden.length > 0 && !hasEngineMatch(repo, hidden);
  return (
    <div
      onContextMenu={onContextMenu}
      className={cx(
        "group flex w-full cursor-pointer items-center gap-1 rounded-2lg py-[5px] pr-2 pl-4 transition-colors duration-150 ease",
        active ? "bg-background-secondary-hover" : "hover:bg-background-secondary-hover",
      )}
    >
      <button
        type="button"
        aria-expanded={expanded}
        aria-label={repo.worktree?.branch}
        title={repo.originalLabel}
        onClick={onToggleOpen}
        className="flex min-w-0 min-h-8 flex-1 cursor-pointer items-center gap-1.5 rounded-lg px-1 text-left outline-none transition-colors hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring"
      >
        <ChevronRight
          aria-hidden
          className={cx(
            "size-3.5 shrink-0 text-foreground-icon-secondary transition-transform duration-250 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none",
            expanded && "rotate-90",
          )}
        />
        <GitBranch aria-hidden className="size-3.5 shrink-0 text-foreground-icon-tertiary" />
        {!expanded && running && (
          <ThreadStatusDot streaming retrying={retrying} unseen={false} />
        )}
        <span
          className={cx(
            "min-w-0 flex-1 truncate text-body-2-medium text-text-secondary",
            dimmed && "opacity-50",
          )}
        >
          {repo.label}
        </span>
      </button>
      {/* Chips are siblings of the toggle button, not children: a plugin badge
          with onClick is a real <button>, and interactive content must not
          nest inside one. Order stays label → plugin badges → PR# → 目录已丢失. */}
      <WorktreeBadgeChips workspaceId={repo.id} />
      {repo.worktree?.prNumber != null && (
        <span className="shrink-0 rounded-sm bg-status-purple-background px-1 py-px text-caption-2-medium text-status-purple-text">
          {t("worktree.prBadge", { number: repo.worktree.prNumber })}
        </span>
      )}
      {missing && (
        <span
          className="shrink-0 rounded-sm bg-status-rose-background px-1 py-px text-caption-2-medium text-status-rose-text"
          title={t("worktree.missingDirectoryHint")}
        >
          {t("worktree.missingDirectory")}
        </span>
      )}
      {repo.id && onNewSession && (
        <button
          type="button"
          aria-label={t("chat.newSession")}
          title={t("chat.newSession")}
          onClick={(event) => {
            event.stopPropagation();
            onNewSession(repo.id!);
          }}
          className="hidden shrink-0 cursor-pointer items-center text-foreground-icon-secondary group-hover:inline-flex hover:text-foreground-icon-primary"
        >
          <Plus className="size-4" aria-hidden />
        </button>
      )}
    </div>
  );
}

/** 「WORKTREES · n」分组：父工作区展开区内的子工作区列表 + 进行中的创建
 *  进度行。组折叠态与各子行展开态都可持久化（后者复用侧栏的展开集），
 *  两层的展开/收起都走 `SidebarDisclosure` 的高度动画（不再条件渲染直接
 *  闪现）。没有 worktree 也没有进行中创建时不渲染——首个创建入口在右键
 *  菜单。 */
function WorktreeGroup({
  parent,
  activeThreadId,
  isRepoExpanded,
  onToggleRepo,
  onThreadSelect,
  onThreadAction,
  onThreadContextMenu,
  onRepoContextMenu,
  onNewWorktree,
  onNewSession,
}: {
  parent: AiChatRepo;
  activeThreadId?: string;
  isRepoExpanded: (repo: AiChatRepo) => boolean;
  onToggleRepo: (repo: AiChatRepo) => void;
  onThreadSelect?: (id: string) => void;
  onThreadAction?: (id: string, action: ThreadAction) => void;
  onThreadContextMenu?: (event: ReactMouseEvent<HTMLElement>, id: string) => void;
  onRepoContextMenu?: (event: ReactMouseEvent<HTMLElement>, workspaceId: string) => void;
  onNewWorktree?: (workspaceId: string) => void;
  /** Per-worktree + button: start a new chat in that worktree workspace. */
  onNewSession?: (workspaceId: string) => void;
}) {
  const { t } = useTranslation();
  const children = parent.worktrees ?? [];
  const parentId = parent.id;
  // 选原始数组（引用稳定），filter 放 useMemo：selector 返回新建数组会让
  // zustand 的 getSnapshot 缓存检查报无限循环。
  const allPending = useWorktreeStore((s) => s.pending);
  const pending = useMemo(
    () => allPending.filter((p) => p.parentWorkspaceId === parentId),
    [allPending, parentId],
  );
  const collapsed = useWorktreeStore((s) => (parentId ? s.collapsedGroups[parentId] === true : false));
  const toggleGroupCollapsed = useWorktreeStore((s) => s.toggleGroupCollapsed);

  // 采一次 worktree 列表拿 locked / prunable 状态（右键菜单禁用删除、
  // 子行「目录已丢失」徽标用）。
  const childPathsKey = children.map((c) => c.path ?? "").join("|");
  useEffect(() => {
    if (collapsed) return;
    if (parent.path) {
      void ipc
        .gitWorktreeList(parent.path)
        .then((list) => {
          const locked: Record<string, string> = {};
          const missing: Record<string, true> = {};
          for (const w of list) {
            if (w.locked) locked[w.path] = w.lockReason ?? "";
            if (w.prunable && !w.isMain) missing[w.path] = true;
          }
          useWorktreeStore.getState().setGitStates(locked, missing);
        })
        .catch(() => undefined);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 用路径串代替数组引用
  }, [childPathsKey, collapsed, parent.path]);

  if (children.length === 0 && pending.length === 0) return null;
  return (
    <div className="flex w-full flex-col gap-0.5 pt-0.5">
      <div className="group flex w-full items-center gap-1 rounded-2lg py-[5px] pr-2 pl-2">
        <button
          type="button"
          aria-expanded={!collapsed}
          onClick={() => parentId && toggleGroupCollapsed(parentId)}
          className="flex min-w-0 min-h-8 flex-1 cursor-pointer items-center gap-1 rounded-lg pl-1 text-left outline-none transition-colors hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring"
        >
          <ChevronRight
            aria-hidden
            className={cx(
              "size-3.5 shrink-0 text-foreground-icon-secondary transition-transform duration-250 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none",
              !collapsed && "rotate-90",
            )}
          />
          <span className="min-w-0 flex-1 truncate text-caption-1-medium text-text-tertiary">
            {t("worktree.groupLabel", { count: children.length })}
          </span>
        </button>
        {parentId && onNewWorktree && (
          <button
            type="button"
            aria-label={t("worktree.newWorktree")}
            title={t("worktree.newWorktree")}
            onClick={() => onNewWorktree(parentId)}
            className="flex size-5 shrink-0 cursor-pointer items-center justify-center rounded-md text-foreground-icon-secondary transition-colors duration-150 hover:bg-background-tertiary-hover/55 hover:text-foreground-icon-primary"
          >
            <Plus aria-hidden className="size-3.5" />
          </button>
        )}
      </div>
      <SidebarDisclosure expanded={!collapsed}>
        <div className="flex w-full flex-col gap-0.5">
          {pending.map((p) => (
            <WorktreeProgressRow key={p.creationId} pending={p} />
          ))}
          {children.map((child) => {
            const expanded = isRepoExpanded(child);
            return (
              <div key={child.id ?? child.label} className="flex w-full flex-col">
                <WorktreeChildRow
                  repo={child}
                  expanded={expanded}
                  active={child.threads.some((th) => th.id === activeThreadId)}
                  onToggleOpen={() => onToggleRepo(child)}
                  onNewSession={onNewSession}
                  onContextMenu={
                    onRepoContextMenu && child.id
                      ? (event) => onRepoContextMenu(event, child.id!)
                      : undefined
                  }
                />
                <div className="ml-4">
                  <RepoThreadList
                    expanded={expanded}
                    threads={child.threads}
                    threadLimit={child.threadLimit}
                    activeThreadId={activeThreadId}
                    onThreadSelect={onThreadSelect}
                    onThreadAction={onThreadAction}
                    onThreadContextMenu={onThreadContextMenu}
                  />
                </div>
              </div>
            );
          })}
        </div>
      </SidebarDisclosure>
    </div>
  );
}

/** Sidebar disclosure close animation length. Content unmounts when it ends,
 *  so the next expand remounts thread pagination at page 0. */
const SIDEBAR_COLLAPSE_MS = 300;

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined"
    && typeof window.matchMedia === "function"
    && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/** Height disclosure shared by the sidebar's expandable regions (repo thread
 *  lists, the WORKTREES group, workspace groups): measured height transitions
 *  grow and shrink the region's real box so the rows below
 *  are pushed smoothly. Content stays mounted until the close animation ends
 *  (instant unmount pops; unmount + opacity fade leaves a compositor ghost),
 *  then drops out of the DOM and the a11y tree. Reduced motion cuts straight
 *  to the end.
 *
 *  `keepMounted` is for regions whose rows must keep their DOM identity —
 *  workspace groups (their row avatars re-decode and flash the folder glyph
 *  when a remount recreates the `<img>`): once shown, the closed rows stay in
 *  the DOM behind `inert` + `aria-hidden`. A group that starts collapsed is
 *  still mounted lazily on its first expand, so never-seen rows cost nothing
 *  at startup. */
export function SidebarDisclosure({
  expanded,
  keepMounted = false,
  children,
}: {
  expanded: boolean;
  keepMounted?: boolean;
  children: ReactNode;
}) {
  const [mounted, setMounted] = useState(expanded);
  const [contentHeight, setContentHeight] = useState<number | null>(expanded ? null : 0);
  const [transitionMs, setTransitionMs] = useState(240);
  const [heightTransitioning, setHeightTransitioning] = useState(false);
  const [lazyMounting, setLazyMounting] = useState(false);
  const contentRef = useRef<HTMLDivElement>(null);
  const expandedRef = useRef(expanded);
  const previousExpanded = useRef(expanded);
  const unmountTimer = useRef<number | null>(null);
  const lazyMountFrame = useRef<number | null>(null);
  const transitionStart = useRef<{ height: number; at: number; expanded: boolean } | null>(null);
  const reducedMotion = prefersReducedMotion();

  useLayoutEffect(() => {
    if (lazyMountFrame.current !== null) {
      window.cancelAnimationFrame(lazyMountFrame.current);
      lazyMountFrame.current = null;
    }
    if (previousExpanded.current !== expanded) {
      previousExpanded.current = expanded;
      setHeightTransitioning(!reducedMotion);
    }
    if (unmountTimer.current !== null) {
      window.clearTimeout(unmountTimer.current);
      unmountTimer.current = null;
    }

    if (expanded) {
      expandedRef.current = true;
      if (!mounted) {
        setLazyMounting(!reducedMotion);
        setContentHeight(0);
        setHeightTransitioning(false);
        setTransitionMs(240);
        setMounted(true);
        if (!reducedMotion) {
          // One paint at 0px / 0ms establishes the before-change style for
          // lazy content. Keep the resize observer out until expansion starts.
          lazyMountFrame.current = window.requestAnimationFrame(() => {
            lazyMountFrame.current = window.requestAnimationFrame(() => {
              lazyMountFrame.current = null;
              if (!expandedRef.current) {
                setLazyMounting(false);
                return;
              }
              const content = contentRef.current;
              if (!content) {
                setLazyMounting(false);
                return;
              }
              const height = content.scrollHeight;
              transitionStart.current = { height, at: performance.now(), expanded: true };
              setHeightTransitioning(true);
              setContentHeight(height);
              setLazyMounting(false);
            });
          });
        }
        return;
      }
      setLazyMounting(false);
      const height = contentRef.current?.scrollHeight;
      if (height !== undefined) {
        const origin = transitionStart.current;
        if (origin?.expanded === false) {
          const element = contentRef.current?.parentElement;
          const currentHeight = element ? element.getBoundingClientRect().height : origin.height;
          const remaining = Math.abs(height - currentHeight);
          const fullHeight = Math.max(height, currentHeight, 1);
          const elapsed = performance.now() - origin.at;
          const progress = Math.min(1, Math.max(0, elapsed / transitionMs));
          setTransitionMs(Math.round(160 + 120 * (remaining / fullHeight) * (1 - progress)));
        }
        transitionStart.current = { height, at: performance.now(), expanded: true };
        setContentHeight(height);
      }
      return;
    }

    expandedRef.current = false;
    setLazyMounting(false);
    if (reducedMotion) {
      setContentHeight(0);
      if (!keepMounted) setMounted(false);
      return;
    }
    if (keepMounted) {
      setContentHeight(0);
      return;
    }

    const element = contentRef.current?.parentElement;
    const currentHeight = element ? element.getBoundingClientRect().height : contentHeight ?? 0;
    const targetHeight = contentRef.current?.scrollHeight ?? 0;
    const elapsed = transitionStart.current
      ? performance.now() - transitionStart.current.at
      : 0;
    const remaining = Math.abs(targetHeight - currentHeight);
    const fullHeight = Math.max(targetHeight, currentHeight, 1);
    const progress = Math.min(1, Math.max(0, elapsed / transitionMs));
    setTransitionMs(Math.round(160 + 120 * (remaining / fullHeight) * (1 - progress)));
    transitionStart.current = { height: currentHeight, at: performance.now(), expanded: false };
    setContentHeight(0);

    // Keep rows mounted while their measured height eases to zero; cancel this
    // timer if the user reverses direction before the close finishes.
    unmountTimer.current = window.setTimeout(() => {
      unmountTimer.current = null;
      if (!expandedRef.current) setMounted(false);
    }, Math.max(SIDEBAR_COLLAPSE_MS, transitionMs));

    return () => {
      if (unmountTimer.current !== null) {
        window.clearTimeout(unmountTimer.current);
        unmountTimer.current = null;
      }
    };
  }, [expanded, keepMounted, reducedMotion]);

  useLayoutEffect(() => {
    const content = contentRef.current;
    if (!content || !expanded || !mounted || lazyMounting) return;
    const height = content.scrollHeight;
    if (contentHeight !== height) setContentHeight(height);
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (expandedRef.current) setContentHeight(content.scrollHeight);
    });
    observer.observe(content);
    return () => observer.disconnect();
  }, [expanded, mounted, lazyMounting]);

  useLayoutEffect(() => () => {
    if (unmountTimer.current !== null) window.clearTimeout(unmountTimer.current);
    if (lazyMountFrame.current !== null) window.cancelAnimationFrame(lazyMountFrame.current);
  }, []);

  return (
    <div
      aria-hidden={!expanded}
      {...(!expanded ? { inert: "" } : {})}
      style={{
        height: expanded ? contentHeight ?? "auto" : keepMounted && !mounted ? "auto" : (contentHeight ?? 0),
        transitionDuration: `${reducedMotion || !heightTransitioning ? 0 : transitionMs}ms`,
      }}
      onTransitionEnd={(event) => {
        if (event.target === event.currentTarget && event.propertyName === "height") {
          setHeightTransitioning(false);
        }
      }}
      className={cx(
        "min-h-0 w-full overflow-clip motion-reduce:transition-none",
        "transition-[height]",
        "ease-[cubic-bezier(0.22,1,0.36,1)]",
      )}
    >
      <div ref={contentRef} className="min-h-0 min-w-0">
        {mounted ? children : null}
      </div>
    </div>
  );
}

/** The collapsible thread area under a repo row, animated by
 *  `SidebarDisclosure` (height clips shut, no opacity fade). */
function RepoThreadList({
  expanded,
  threads,
  threadLimit,
  activeThreadId,
  onThreadSelect,
  onThreadAction,
  onThreadContextMenu,
  trailing,
}: {
  expanded: boolean;
  threads: AiChatThread[];
  threadLimit?: number;
  activeThreadId?: string;
  onThreadSelect?: (id: string) => void;
  onThreadAction?: (id: string, action: ThreadAction) => void;
  onThreadContextMenu?: (event: ReactMouseEvent<HTMLElement>, id: string) => void;
  /** Rendered after the thread rows inside the same collapse animation (the
   *  parent repo's WORKTREES group), so it folds away with the threads. */
  trailing?: ReactNode;
}) {
  return (
    <SidebarDisclosure expanded={expanded}>
      <PagedThreadList
        expanded={expanded}
        threads={threads}
        threadLimit={threadLimit}
        activeThreadId={activeThreadId}
        onThreadSelect={onThreadSelect}
        onThreadAction={onThreadAction}
        onThreadContextMenu={onThreadContextMenu}
      />
      {trailing}
    </SidebarDisclosure>
  );
}

/** One engine group of a workspace: `total` matching sessions, of which the
 *  current page shows `visibleThreads`. */
interface PagedEngineGroup {
  engine: string;
  total: number;
  visibleThreads: AiChatThread[];
  hiddenCount: number;
}

/** 「按引擎分组」显示：一个工作区的全部匹配会话先按引擎分成可折叠小组，再在
 *  组内分页（每组各显示 threadLimit 条，「显示更多」同时放宽每组），较旧引擎
 *  的组不会被较新引擎挤出第一页。组头沿用 worktree 子行的 chevron 样式，组内
 *  会话带自己的树形连线。折叠状态只在内存里，工作区收起后重开即全部展开。 */
function EngineThreadGroups({
  groups,
  renderThread,
}: {
  groups: PagedEngineGroup[];
  renderThread: (thread: AiChatThread, inGroup: boolean) => ReactNode;
}) {
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(() => new Set());
  const toggle = (engine: string) =>
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(engine)) next.delete(engine);
      else next.add(engine);
      return next;
    });
  return (
    <>
      {groups.map(({ engine, total, visibleThreads: items }) => {
        const open = !collapsed.has(engine);
        return (
          <div key={engine} className="flex w-full flex-col">
            <button
              type="button"
              aria-expanded={open}
              onClick={() => toggle(engine)}
              className="ml-7 flex w-[calc(100%-1.75rem)] cursor-pointer items-center gap-1.5 rounded-2lg py-[5px] pr-2 pl-2 text-left transition-colors duration-150 ease hover:bg-background-secondary-hover"
            >
              <ChevronRight
                aria-hidden
                className={cx(
                  "size-3.5 shrink-0 text-foreground-icon-secondary transition-transform duration-150",
                  open && "rotate-90",
                )}
              />
              {engine && (
                <EngineIcon
                  engine={engine}
                  size={12}
                  className="size-3 shrink-0 text-foreground-icon-secondary"
                />
              )}
              <span className="min-w-0 flex-1 truncate text-caption-1-medium text-text-tertiary">
                {engineDisplayName(engine)}
              </span>
              <span className="text-caption-2-medium text-text-tertiary">
                {total}
              </span>
            </button>
            <SidebarDisclosure expanded={open}>
              <div className="relative ml-4 flex flex-col gap-0.5 pt-0.5">
                <TreeConnector count={items.length} />
                {items.map((thread) => renderThread(thread, true))}
              </div>
            </SidebarDisclosure>
          </div>
        );
      })}
    </>
  );
}

/** Paged thread rows with the tree connector and the show-more/fewer
 *  pagination buttons. The parent keeps this instance mounted throughout
 *  the close animation, then unmounts it; the next expand therefore starts
 *  at page 0 without changing page or connector height mid-collapse. */
function PagedThreadList({
  expanded,
  threads,
  threadLimit,
  activeThreadId,
  onThreadSelect,
  onThreadAction,
  onThreadContextMenu,
}: {
  expanded: boolean;
  threads: AiChatThread[];
  threadLimit?: number;
  activeThreadId?: string;
  onThreadSelect?: (id: string) => void;
  onThreadAction?: (id: string, action: ThreadAction) => void;
  onThreadContextMenu?: (event: ReactMouseEvent<HTMLElement>, id: string) => void;
}) {

  const { t } = useTranslation();
  // Pagination: 0 = 初始 limit 条, 1 = +50 条, 2 = 全部。收起动画结束前组件保持
  // 挂载，重开后重新挂载即从 page 0 开始；动画期间快速重开时在 render 中直接
  // 调整（React 推荐的 adjust-state-during-render 模式，effect 会先闪一帧旧页）。
  const [page, setPage] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);
  const moreRef = useRef<HTMLButtonElement>(null);
  const restoreFocus = useRef(false);
  const collapseLoaded = () => {
    restoreFocus.current = true;
    setPage(0);
  };
  useLayoutEffect(() => {
    if (page !== 0 || !restoreFocus.current) return;
    restoreFocus.current = false;
    // The rail disappears with the extra rows. Keep keyboard users on the
    // same list and bring its compact version back into the scroll viewport.
    moreRef.current?.focus({ preventScroll: true });
    listRef.current?.scrollIntoView({ block: "nearest", behavior: "instant" });
  }, [page]);
  const [prevExpanded, setPrevExpanded] = useState(expanded);
  if (prevExpanded !== expanded) {
    setPrevExpanded(expanded);
    if (expanded) setPage(0);
  }
  const { hidden, grouped } = useSessionEngineFilterView();
  const filtering = hidden.length > 0;
  // 换筛选从第一页重新开始，免得「没有符合筛选的会话」旁边还挂着「收起」。
  const [prevHidden, setPrevHidden] = useState(hidden);
  if (prevHidden !== hidden) {
    setPrevHidden(hidden);
    setPage(0);
  }
  // 当前打开的会话即使不在筛选范围内也保留，避免选中项凭空消失。
  const shownThreads = useMemo(
    () =>
      filtering
        ? threads.filter(
            (thread) =>
              threadMatchesEngines(thread, hidden) ||
              (thread.id !== undefined && thread.id === activeThreadId),
          )
        : threads,
    [threads, hidden, filtering, activeThreadId],
  );
  const engineGroups = useMemo(
    () => (grouped ? groupThreadsByEngine(shownThreads) : []),
    [grouped, shownThreads],
  );
  const groups: PagedEngineGroup[] = engineGroups.map(({ engine, threads: items }) => ({
    engine,
    total: items.length,
    ...paginateThreads(items, threadLimit, page),
  }));
  const { visibleThreads, hiddenCount } = grouped
    ? {
        visibleThreads: [],
        hiddenCount: groups.reduce((sum, group) => sum + group.hiddenCount, 0),
      }
    : paginateThreads(shownThreads, threadLimit, page);
  // The full-height collapse rail owns the left 28px. Pagination and engine
  // headers start after it, so their padded edges remain independently clickable.
  const pageButtonClasses =
    "ml-7 flex w-[calc(100%-1.75rem)] cursor-pointer items-center rounded-2lg py-[5px] pr-2 pl-2 text-caption-1-medium text-text-tertiary transition-colors duration-150 ease hover:bg-background-secondary-hover hover:text-text-secondary";
  const renderThread = (thread: AiChatThread, inGroup = false) => (
    <ThreadItem
      key={thread.id ?? thread.label}
      {...thread}
      // 分组标题已带引擎图标，组内行不再重复。
      engine={inGroup ? undefined : thread.engine}
      filteredOut={filtering && !threadMatchesEngines(thread, hidden)}
      isSelected={thread.id ? thread.id === activeThreadId : thread.isSelected}
      onSelect={onThreadSelect}
      onAction={onThreadAction}
      onContextMenu={onThreadContextMenu}
    />
  );
  return (
    <div ref={listRef} className="relative flex w-full flex-col gap-0.5 pt-0.5">
      {page > 0 && (
        <button
          type="button"
          aria-label={t("chat.collapseLoadedSessions")}
          title={t("chat.collapseLoadedSessions")}
          onClick={collapseLoaded}
          className="absolute inset-y-0 left-0 z-10 flex w-7 cursor-pointer items-start rounded-md text-foreground-icon-secondary transition-colors duration-150 hover:bg-background-secondary-hover hover:text-foreground-icon-primary focus-visible:bg-background-secondary-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring motion-reduce:transition-none"
        >
          <span className="sticky top-1 flex h-7 w-full items-center justify-center">
            <ChevronUp className="size-3" aria-hidden />
          </span>
        </button>
      )}
      {filtering && shownThreads.length === 0 && threads.length > 0 ? (
        <span className="py-[5px] pr-2 pl-9 text-caption-1-medium text-text-tertiary">
          {t("chat.engineFilterNoMatch")}
        </span>
      ) : grouped ? (
        <EngineThreadGroups groups={groups} renderThread={renderThread} />
      ) : (
        <>
          <TreeConnector count={visibleThreads.length} />
          {visibleThreads.map((thread) => renderThread(thread))}
        </>
      )}
      {hiddenCount > 0 ? (
        <button
          ref={moreRef}
          type="button"
          onClick={() => setPage((value) => value + 1)}
          className={pageButtonClasses}
        >
          <span className="truncate">{t("chat.showMoreSessions")}</span>
        </button>
      ) : null}
      {page > 0 ? (
        <button
          type="button"
          onClick={collapseLoaded}
          className={pageButtonClasses}
        >
          {t("chat.showFewerSessions")}
        </button>
      ) : null}
    </div>
  );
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
}: {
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
}) {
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
          isRepoExpanded && onToggleRepo ? (
            <WorktreeGroup
              parent={repo}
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
          ) : undefined
        }
      />
    </div>
  );
}
