"use client";

import type { MouseEvent as ReactMouseEvent, ReactNode } from "react";
import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import ChevronUp from "lucide-react/dist/esm/icons/chevron-up";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import Pin from "lucide-react/dist/esm/icons/pin";
import Trash2 from "lucide-react/dist/esm/icons/trash-2";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { paginateThreads } from "@/components/application/ai-chat/repo-pagination";
import type { AiChatThread, ThreadActionHandler } from "@/components/application/ai-chat/sidebar-types";
import { useRelativeTime } from "@/features/chat/use-relative-time";
import { useDragSource } from "@/features/chat/split/drag";
import { sessionFromThreadId } from "@/features/chat/split/store";
import { cx } from "@/utils/cx";
import { engineDisplayName, groupThreadsByEngine, sortSidebarThreads, threadMatchesEngines, useSessionEngineFilterView } from "@/components/application/ai-chat/session-engine-filter";
import { SidebarDisclosure } from "./sidebar-disclosure";
import { ThreadStatusDot } from "./repo-status";

/** Row-hover actions (pin / rename / delete). Drafts only offer delete. */
function ThreadHoverActions({
  id,
  rowRef,
  pinned,
  isDraft,
  onAction,
}: {
  id: string;
  rowRef: React.RefObject<HTMLDivElement>;
  pinned: boolean;
  isDraft: boolean;
  onAction?: ThreadActionHandler;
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
          onAction(id, "delete", rowRef.current ?? undefined);
        }}
        className={iconClass}
      >
        <Trash2 className="size-3.5" aria-hidden />
      </button>
    </span>
  );
}

/** Chat row under an open repo — indented 36px, timestamp chip on the
 *  right, hover action icons (pin / rename / delete; archive lives in the
 *  right-click menu only). */
function ThreadItem({
  id,
  label,
  engine,
  time: timestamp,
  createdAt,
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
  onAction?: ThreadActionHandler;
  /** Right-click anywhere on the row: opens the thread context menu. */
  onContextMenu?: (event: ReactMouseEvent<HTMLElement>, id: string) => void;
}) {
  // 拖到中心区 = 分屏（边=切分到那一侧，中心=替换/互换）：会话在按下时才查，
  // 免得每一行都订阅整个会话列表。
  const { t } = useTranslation();
  const rowRef = useRef<HTMLDivElement>(null);
  const { sortBy } = useSessionEngineFilterView();
  const byCreation = sortBy === "createdAt";
  const time = useRelativeTime(byCreation ? createdAt ?? null : timestamp, byCreation ? "calendar" : "relative");
  const title = useMemo(() => {
    const lines = [label];
    if (filteredOut) lines.push(t("chat.engineFilterKeptActive"));
    if (createdAt && Number.isFinite(createdAt)) {
      lines.push(`${t("chat.sessionSortCreated")}　${new Date(createdAt).toLocaleString()}`);
    }
    if (typeof timestamp === "number" && timestamp && Number.isFinite(timestamp)) {
      lines.push(`${t("chat.sessionSortUpdated")}　${new Date(timestamp).toLocaleString()}`);
    }
    return lines.join("\n");
  }, [label, filteredOut, t, createdAt, timestamp]);
  const startDrag = useDragSource(
    useCallback(() => {
      const session = sessionFromThreadId(id);
      return session ? { kind: "session" as const, session, label } : null;
    }, [id, label]),
  );
  return (
    <div
      ref={rowRef}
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
          "group-data-[confirming-delete]:bg-background-tertiary-error",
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
          title={title}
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
        <ThreadHoverActions id={id} rowRef={rowRef} pinned={pinned} isDraft={isDraft} onAction={onAction} />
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
  if (count === 0) return null;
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

/** The collapsible thread area under a repo row, animated by
 *  `SidebarDisclosure` (height clips shut, no opacity fade). */
export function RepoThreadList({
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
  onThreadAction?: ThreadActionHandler;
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

interface PagedThreadListProps {
  expanded: boolean;
  threads: AiChatThread[];
  threadLimit?: number;
  activeThreadId?: string;
  onThreadSelect?: (id: string) => void;
  onThreadAction?: ThreadActionHandler;
  onThreadContextMenu?: (event: ReactMouseEvent<HTMLElement>, id: string) => void;
}

function useThreadPage({
  expanded,
  threads,
  threadLimit,
  activeThreadId,
}: PagedThreadListProps) {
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
  const { hidden, grouped, sortBy, direction } = useSessionEngineFilterView();
  const ordered = useMemo(
    () => sortSidebarThreads(threads, sortBy, direction),
    [threads, sortBy, direction],
  );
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
        ? ordered.filter(
            (thread) =>
              threadMatchesEngines(thread, hidden) ||
              (thread.id !== undefined && thread.id === activeThreadId),
          )
        : ordered,
    [ordered, hidden, filtering, activeThreadId],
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
  return {
    page, setPage, listRef, moreRef, collapseLoaded, hidden, filtering,
    grouped, shownThreads, groups, visibleThreads, hiddenCount,
  };
}

/** Paged thread rows with the tree connector and the show-more/fewer
 *  pagination buttons. The parent keeps this instance mounted throughout
 *  the close animation, then unmounts it; the next expand therefore starts
 *  at page 0 without changing page or connector height mid-collapse. */
function PagedThreadList(props: PagedThreadListProps) {
  const { threads, activeThreadId, onThreadSelect, onThreadAction, onThreadContextMenu } = props;
  const { t } = useTranslation();
  const {
    page, setPage, listRef, moreRef, collapseLoaded, hidden, filtering,
    grouped, shownThreads, groups, visibleThreads, hiddenCount,
  } = useThreadPage(props);
  // The full-height collapse rail owns the left 28px. Pagination and engine
  // headers start after it, so their padded edges remain independently clickable.
  const pageButtonClasses =
    "ml-8 flex w-[calc(100%-2rem)] cursor-pointer items-center rounded-2lg py-[5px] pr-2 pl-2 text-caption-1-medium text-text-tertiary transition-colors duration-150 ease hover:bg-background-secondary-hover hover:text-text-secondary";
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
