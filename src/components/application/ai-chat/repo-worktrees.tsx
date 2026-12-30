"use client";

import type { MouseEvent as ReactMouseEvent } from "react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import Plus from "lucide-react/dist/esm/icons/plus";
import type { WorktreeInfo } from "@/lib/ipc";
import { worktreePathKey } from "@/features/worktree/use-worktree-list";
import { ExternalWorktreeRow, useSidebarWorktrees, WORKTREE_NAME_CLASS, WORKTREE_ROW_CLASS } from "./worktree-discovery";
import { useWorktreeStore } from "@/features/worktree/store";
import { WorktreeProgressRow } from "@/features/worktree/WorktreeProgressRow";
import { WorktreeBadgeChips, WorktreeGitBadge, WorktreePrBadge } from "./worktree-badge-chips";
import { useWorktreeBadges } from "@/features/plugins/runtime/worktree-badges";
import type { AiChatRepo, ThreadAction } from "@/components/application/ai-chat/sidebar-types";
import { cx } from "@/utils/cx";
import { useSessionEngineFilterView } from "@/components/application/ai-chat/session-engine-filter";
import { SidebarDisclosure } from "./sidebar-disclosure";
import { RepoThreadList } from "./repo-thread-list";
import { ThreadStatusDot, aggregateRunState, hasEngineMatch } from "./repo-status";

const WORKTREE_CHEVRON_CLASS =
  "shrink-0 text-foreground-icon-secondary transition-transform duration-250 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none";

interface WorktreeChildProps {
  repo: AiChatRepo;
  expanded: boolean;
  checkout?: WorktreeInfo;
  unlisted: boolean;
  /** This worktree owns the active session. */
  active: boolean;
  onToggleOpen: () => void;
  /** Per-row + button: start a new chat in this worktree workspace. */
  onNewSession?: (workspaceId: string) => void;
  onContextMenu?: (event: ReactMouseEvent<HTMLElement>) => void;
}

function useWorktreeLabel({ repo, checkout, unlisted }: WorktreeChildProps) {
  const { t } = useTranslation();
  const badges = useWorktreeBadges(repo.id);
  const prNumber = repo.worktree?.prNumber;
  const branch = checkout?.branch ?? repo.worktree?.branch ?? repo.label;
  const hasAlias = repo.originalLabel && repo.label !== repo.worktree?.branch;
  const label = hasAlias ? repo.label : branch;
  const status = checkout?.prunable ? "missingDirectory" : unlisted ? "unlisted"
    : checkout?.branch === null ? "detached" : undefined;
  const title = [
    branch,
    label !== branch && label,
    [prNumber != null && t("worktree.prBadge", { number: prNumber }), ...badges.map((badge) => badge.label)]
      .filter(Boolean).join(" · "),
    branch === repo.worktree?.branch && repo.worktree.prTitle,
    status === "detached" ? `${t("worktree.detached")} · ${checkout?.head}` : status && t(`worktree.${status}`),
    status && t(`worktree.${status}Hint`),
    checkout?.path ?? repo.path ?? repo.originalLabel,
  ].filter(Boolean).join("\n");
  return { branch, label, title, badges, status, prNumber } as const;
}

/** The chevron and name toggle sessions. Keep other actions outside that button. */
function WorktreeChildRow(props: WorktreeChildProps) {
  const { repo, active, expanded, onToggleOpen, onNewSession, onContextMenu } = props;
  const { t } = useTranslation();
  const { branch, label, title, badges, status, prNumber } = useWorktreeLabel(props);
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
        WORKTREE_ROW_CLASS,
        "group/worktree",
        // Keep both short captions readable even when Git, PR and the hover action share the row.
        status && prNumber != null && badges.length > 1 && "@min-[226px]:@max-[290px]:gap-0.5",
        active ? "bg-background-secondary-hover" : "hover:bg-background-secondary-hover",
      )}
    >
      <button
        type="button"
        aria-expanded={expanded}
        aria-label={branch}
        title={title}
        onClick={onToggleOpen}
        className={cx(
          WORKTREE_NAME_CLASS,
          "min-w-[30px] cursor-pointer rounded-lg py-[5px] text-left outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring @min-[290px]:min-w-[24%]",
        )}
      >
        <ChevronRight
          aria-hidden
          className={cx(WORKTREE_CHEVRON_CLASS, "size-3.5", expanded && "rotate-90")}
        />
        {!expanded && running && (
          <ThreadStatusDot streaming retrying={retrying} unseen={false} />
        )}
        <span
          className={cx(
            "min-w-0 flex-1 truncate text-body-2-medium text-text-secondary",
            dimmed && "opacity-50",
          )}
        >
          {label}
        </span>
      </button>
      {/* The + takes space from the name, keeping the status targets still. */}
      {repo.id && onNewSession && (
        <button
          type="button"
          aria-label={t("chat.newSession")}
          title={t("chat.newSession")}
          onClick={(event) => {
            event.stopPropagation();
            onNewSession(repo.id!);
          }}
          className="hidden shrink-0 cursor-pointer items-center rounded-sm text-foreground-icon-secondary group-hover/worktree:inline-flex group-focus-within/worktree:inline-flex hover:text-foreground-icon-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring"
        >
          <Plus className="size-4" aria-hidden />
        </button>
      )}
      {(status || prNumber == null) && <WorktreeGitBadge status={status} details={title} />}
      <WorktreeBadgeChips badges={badges} />
      {prNumber != null && <WorktreePrBadge number={prNumber} details={title} />}
    </div>
  );
}

interface WorktreeGroupProps {
  parent: AiChatRepo;
  parentOpen: boolean;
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
}

function WorktreeGroupHeader({
  parentId,
  count,
  collapsed,
  onNewWorktree,
  toggleGroupCollapsed,
}: {
  parentId?: string;
  count: number;
  collapsed: boolean;
  onNewWorktree?: (workspaceId: string) => void;
  toggleGroupCollapsed: (workspaceId: string) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="group flex w-full items-center gap-1 rounded-2lg px-2">
      <button
        type="button"
        aria-expanded={!collapsed}
        onClick={() => parentId && toggleGroupCollapsed(parentId)}
        className="flex min-w-0 flex-1 cursor-pointer items-center gap-1 self-stretch rounded-lg py-[5px] text-left outline-none transition-colors hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring"
      >
        <ChevronRight
          aria-hidden
          className={cx(WORKTREE_CHEVRON_CLASS, "size-3", !collapsed && "rotate-90")}
        />
        <span className="min-w-0 flex-1 truncate text-caption-1-medium text-text-secondary">
          {t("worktree.groupLabel", { count })}
        </span>
      </button>
      {parentId && onNewWorktree && (
        <button
          type="button"
          aria-label={t("worktree.newWorktree")}
          title={t("worktree.newWorktree")}
          onClick={() => onNewWorktree(parentId)}
          className="my-[5px] flex size-5 shrink-0 cursor-pointer items-center justify-center rounded-md text-foreground-icon-secondary transition-colors duration-150 hover:bg-background-tertiary-hover/55 hover:text-foreground-icon-primary"
        >
          <Plus aria-hidden className="size-3.5" />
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
export function WorktreeGroup({
  parent,
  parentOpen,
  activeThreadId,
  isRepoExpanded,
  onToggleRepo,
  onThreadSelect,
  onThreadAction,
  onThreadContextMenu,
  onRepoContextMenu,
  onNewWorktree,
  onNewSession,
}: WorktreeGroupProps) {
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

  const { isRoot, byPath, external } = useSidebarWorktrees(parent, parentOpen && !collapsed, pending);
  const count = children.length + external.length;
  if (count === 0 && pending.length === 0) return null;
  return (
    <div className={cx("@container flex w-full flex-col gap-0.5", parent.threads.length ? "pt-1.5" : "pt-0.5")}>
      <WorktreeGroupHeader
        parentId={parentId}
        count={count}
        collapsed={collapsed}
        onNewWorktree={onNewWorktree}
        toggleGroupCollapsed={toggleGroupCollapsed}
      />
      <SidebarDisclosure expanded={!collapsed}>
        <div className="flex w-full flex-col gap-0.5">
          {pending.map((p) => (
            <WorktreeProgressRow key={p.creationId} pending={p} />
          ))}
          {parentId && external.map((entry) => (
            <ExternalWorktreeRow key={entry.path} entry={entry} parentId={parentId} />
          ))}
          {children.map((child) => {
            const expanded = isRepoExpanded(child);
            const checkout = child.path ? byPath.get(worktreePathKey(child.path)) : undefined;
            return (
              <div key={child.id ?? child.label} className="flex w-full flex-col">
                <WorktreeChildRow
                  repo={child}
                  checkout={checkout}
                  unlisted={isRoot && !!child.path && !checkout}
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
