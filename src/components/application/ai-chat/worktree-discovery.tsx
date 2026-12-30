import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import Loader2 from "lucide-react/dist/esm/icons/loader-2";
import Plus from "lucide-react/dist/esm/icons/plus";
import { ContextMenu } from "@/components/context-menu";
import { useChatStore } from "@/features/chat/store";
import { useGitStore } from "@/features/git/store";
import { DeleteWorktreeDialog } from "@/features/worktree/DeleteWorktreeDialog";
import { dirNameOf } from "@/features/worktree/pr-input";
import { useWorktreeStore, type PendingCreation } from "@/features/worktree/store";
import { checkoutPaths, useWorktreeList, worktreePathKey } from "@/features/worktree/use-worktree-list";
import { errorText } from "@/lib/errors";
import { ipc, type WorktreeInfo } from "@/lib/ipc";
import type { AiChatRepo } from "./sidebar-types";
import { WorktreeGitBadge } from "./worktree-badge-chips";
import { workspacePathEntries } from "./workspace-context-menu";

export const WORKTREE_ROW_CLASS =
  "flex w-full min-w-0 items-center gap-[3px] rounded-2lg px-1 @min-[212px]:gap-[5px] @min-[212px]:pr-2 @min-[212px]:pl-[11px] @min-[416px]:pl-3.5 transition-colors duration-150 ease motion-reduce:transition-none";

// 折叠箭头和待添加项的加号共用一列，距行首 16px（窄栏 8px）。缩进只占名称区。
export const WORKTREE_NAME_CLASS =
  "flex flex-1 items-center gap-0.5 pl-1 @min-[212px]:pl-[5px] @min-[226px]:gap-1.5 @min-[416px]:pl-0.5";

export function useSidebarWorktrees(parent: AiChatRepo, open: boolean, pending: PendingCreation[]) {
  const workspaces = useChatStore((s) => s.workspaces);
  const branch = useGitStore((s) => parent.path ? s.statusByWorkspace[parent.path]?.branch : undefined);
  const paths = parent.worktrees?.map((child) => child.path).join("\0") ?? "";
  const list = useWorktreeList(parent.id, parent.path, open ? `${branch ?? ""}\0${paths}` : null)?.entries;
  const byPath = useMemo(() => {
    const entries = new Map<string, WorktreeInfo>();
    for (const w of list ?? []) {
      for (const key of checkoutPaths(w)) entries.set(key, w);
    }
    return entries;
  }, [list]);
  const main = list?.find((w) => w.isMain);
  // A linked checkout can itself have been added as a top-level workspace.
  // Never offer its siblings as children of that checkout, or offer itself.
  const isRoot = !!parent.path && !!main && byPath.get(worktreePathKey(parent.path)) === main;
  const external = useMemo(() => {
    if (!isRoot) return [];
    // Include archived and standalone workspaces, not just visible children.
    const known = new Set(workspaces.map((w) => worktreePathKey(w.path)));
    for (const child of parent.worktrees ?? []) {
      if (child.path) known.add(worktreePathKey(child.path));
    }
    for (const creation of pending) known.add(worktreePathKey(creation.args.worktreePath));
    // Reconcile aliases against live registrations. Removing a standalone
    // workspace does not change the parent's list of children.
    return (list ?? []).filter((w) => !w.isMain && !w.prunable &&
      !checkoutPaths(w).some(path => known.has(path)));
  }, [isRoot, workspaces, parent.worktrees, pending, list]);
  return { isRoot, byPath, external };
}

export function ExternalWorktreeRow({ entry, parentId }: { entry: WorktreeInfo; parentId: string }) {
  const { t } = useTranslation();
  const [adding, setAdding] = useState(false);
  const removing = useWorktreeStore((s) => s.removingPaths.has(entry.path));
  const [overlay, setOverlay] = useState<{ x: number; y: number } | "delete" | null>(null);
  const busy = adding || removing;
  const label = entry.branch ?? dirNameOf(entry.path);
  const title = [
    label, entry.path,
    !entry.branch && `${t("worktree.detached")} · ${entry.head}`,
    !entry.branch && t("worktree.detachedHint"),
  ].filter(Boolean).join("\n");

  async function attach() {
    setAdding(true);
    const chat = useChatStore.getState();
    try {
      const added = await ipc.addWorktreeWorkspace(entry.path, parentId,
        entry.branch ? { worktree: { branch: entry.branch } } : undefined);
      await chat.refreshWorkspaces();
      if (!useChatStore.getState().workspaces.some((w) => w.id === added.id)) {
        useChatStore.setState({ actionError: t("worktree.attachRefreshFailed") });
      }
    } catch (error) {
      const changed = error === "WORKTREE_CHANGED";
      useChatStore.setState({ actionError: changed ? t("worktree.checkoutChanged")
        : t("worktree.attachFailed", { message: errorText(error) }) });
      if (changed) await chat.refreshWorkspaces();
    } finally {
      setAdding(false);
    }
  }

  return (
    <>
      <button
        type="button"
        disabled={busy}
        title={`${t("worktree.addExistingHint")}\n${title}`}
        aria-label={`${t("worktree.addExistingHint")} · ${label} · ${entry.path}`}
        onClick={() => void attach()}
        onContextMenu={(event) => {
          event.preventDefault();
          event.stopPropagation();
          if (!busy) setOverlay({ x: event.clientX, y: event.clientY });
        }}
        className={`${WORKTREE_ROW_CLASS} cursor-pointer py-[5px] text-left outline-none hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-border-focus-ring disabled:cursor-wait`}
      >
        <span className={`${WORKTREE_NAME_CLASS} min-w-0`}>
          <Plus aria-hidden className="size-3.5 shrink-0 text-foreground-icon-tertiary" />
          <span className="min-w-0 flex-1 truncate text-body-2-medium text-text-secondary">{label}</span>
        </span>
        <WorktreeGitBadge status={entry.branch ? undefined : "detached"} />
        {busy ? <Loader2 aria-hidden className="size-3.5 shrink-0 animate-spin motion-reduce:animate-none" /> : (
          <span className="shrink-0 text-caption-1-medium text-text-secondary">{t("worktree.addExisting")}</span>
        )}
      </button>
      {overlay === "delete" ? (
        <DeleteWorktreeDialog external={entry} parentId={parentId} onClose={() => setOverlay(null)} />
      ) : overlay && (
        <ContextMenu
          {...overlay}
          ariaLabel={label}
          entries={workspacePathEntries(t, entry.path, {
            lockReason: entry.locked ? entry.lockReason ?? "" : undefined,
            onDelete: () => setOverlay("delete"),
          })}
          onClose={() => setOverlay(null)}
        />
      )}
    </>
  );
}
