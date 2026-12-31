import { memo, useCallback, useMemo, type MouseEvent } from "react";
import { useTranslation } from "react-i18next";
import ChevronsDown from "lucide-react/dist/esm/icons/chevrons-down";
import ChevronsUp from "lucide-react/dist/esm/icons/chevrons-up";
import Loader2 from "lucide-react/dist/esm/icons/loader-2";
import Plus from "lucide-react/dist/esm/icons/plus";
import Columns2 from "lucide-react/dist/esm/icons/columns-2";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import { ActionFeedbackIcon, useRunningFeedback } from "@/components/base/action-feedback";
import { formatShortcutForPlatform } from "@/features/shortcuts/shortcuts";
import { cx } from "@/utils/cx";
import type { DirEntry, FileTreeColor, RepositorySummary } from "@/lib/ipc";
import { getFileTreeIconSvg } from "./fileIcons";
import { useFilesStore } from "./store";
import { useFileTreeMentionDrag } from "./useFileTreeMentionDrag";
import { COLLAPSE_ALL_SHORTCUT, EXPAND_LOADED_SHORTCUT } from "./tree-shortcuts";

/** Root-row action slot: hidden until the row's group hover (or keyboard
 *  focus) shows it, same rule as the row's mention "+". */
const ROOT_ACTION_CLASSES =
  "hidden size-5 shrink-0 cursor-pointer items-center justify-center rounded text-foreground-icon-tertiary hover:bg-background-primary-active hover:text-text-primary group-hover:flex focus-visible:flex";

export interface VisibleNode extends DirEntry {
  path: string;
  compactPaths?: string[];
  depth: number;
  expanded: boolean;
  loading: boolean;
  /** Compact git status when this directory is itself a repo root. */
  repository?: RepositorySummary;
  /** Git-state name color: file states + blue for repo-root rows. */
  color?: FileTreeColor;
}

/** Tooltip/aria text for a repo badge: `branch ✓` or `branch M<n> ?<n>`. */
function repositoryLabel(repo: RepositorySummary): string {
  return repo.changed + repo.untracked === 0
    ? `${repo.branch} ✓`
    : `${repo.branch}${repo.changed > 0 ? ` M${repo.changed}` : ""}${repo.untracked > 0 ? ` ?${repo.untracked}` : ""}`;
}

/** Root-row hover action: re-read the whole tree from disk. Feedback is
 *  store-driven (not click-driven): a refresh can be started by a git action
 *  or a directory-error retry too, and this button must spin for those. Rows
 *  re-render on every store update, so the subscription lives in this small
 *  child that only the root row mounts. */
function TreeRootRefreshButton() {
  const { t } = useTranslation();
  const refreshing = useFilesStore((s) => s.refreshing);
  const feedback = useRunningFeedback(refreshing);
  return (
    <button
      type="button"
      aria-label={t("common.refresh")}
      title={t("common.refresh")}
      disabled={refreshing}
      onClick={(e) => {
        e.stopPropagation();
        void useFilesStore.getState().refreshTree();
      }}
      className={cx(ROOT_ACTION_CLASSES, "disabled:opacity-50")}
    >
      <ActionFeedbackIcon
        icon={RefreshCw}
        feedback={feedback}
        iconClassName="size-3.5"
        spin
      />
    </button>
  );
}

/** Root-row bulk actions for the whole tree. They used to live in a 32px
 *  toolbar above the list — an empty strip of its own above the panel's tab
 *  strip — so the only always-present row (the synthetic root) carries them
 *  beside refresh; `Alt+Shift+←/→` still work while focus is inside the tree
 *  (FileTree's keydown), and the tooltips spell them out. */
function TreeRootViewActions() {
  const { t } = useTranslation();
  const expandLabel = t("files.expandLoadedFolders");
  const collapseLabel = t("files.collapseAllFolders");
  return (
    <>
      <button
        type="button"
        aria-label={expandLabel}
        title={`${expandLabel} (${formatShortcutForPlatform(EXPAND_LOADED_SHORTCUT)})`}
        aria-keyshortcuts="Alt+Shift+ArrowRight"
        onClick={(e) => {
          e.stopPropagation();
          useFilesStore.getState().expandLoadedDirs();
        }}
        className={ROOT_ACTION_CLASSES}
      >
        <ChevronsDown className="size-3.5" aria-hidden />
      </button>
      <button
        type="button"
        aria-label={collapseLabel}
        title={`${collapseLabel} (${formatShortcutForPlatform(COLLAPSE_ALL_SHORTCUT)})`}
        aria-keyshortcuts="Alt+Shift+ArrowLeft"
        onClick={(e) => {
          e.stopPropagation();
          useFilesStore.getState().collapseAllDirs();
        }}
        className={ROOT_ACTION_CLASSES}
      >
        <ChevronsUp className="size-3.5" aria-hidden />
      </button>
    </>
  );
}

interface TreeRowProps {
  node: VisibleNode;
  selected: boolean;
  /** Workspace-root row: carries the tree-wide refresh (hover-revealed). */
  isRoot: boolean;
  onToggleDir: (paths: string[]) => void;
  onOpenFile: (path: string) => void;
  onSelectDir: (path: string) => void;
  onContextMenu: (event: MouseEvent<HTMLElement>, node: VisibleNode) => void;
  /** Hover "+": stage an @path mention in the active chat's composer. */
  onMention: (path: string) => void;
  mentionLabel: string;
}

function TreeNodeIcon({ node }: { node: VisibleNode }) {
  // Icon SVGs are static string constants; selection is a map/set lookup.
  const iconSvg = useMemo(
    () => getFileTreeIconSvg(node.name, node.isDir, node.expanded),
    [node.name, node.isDir, node.expanded],
  );
  return node.loading ? (
    <Loader2 className="size-4 shrink-0 animate-spin text-foreground-icon-tertiary" aria-hidden />
  ) : (
    <span
      className={cx(
        "size-4 shrink-0 [&>svg]:size-4",
        node.isDir
          ? "text-foreground-icon-secondary"
          : "text-foreground-icon-tertiary",
      )}
      aria-hidden
      dangerouslySetInnerHTML={{ __html: iconSvg }}
    />
  );
}

function RepositoryBadge({ repository }: { repository: RepositorySummary }) {
  const label = repositoryLabel(repository);
  const clean = repository.changed + repository.untracked === 0;
  return (
    <span
      className={cx(
        // The branch badge takes what's left; the branch name
        // truncates with an ellipsis (full text in the title tip) —
        // no horizontal scrolling, ever.
        "ml-2 flex min-w-0 flex-1 items-center gap-1 overflow-hidden text-caption-1-medium",
        clean
          ? "text-state-success-text"
          : "text-status-yellow-text",
      )}
      title={label}
      aria-label={label}
    >
      <span className="min-w-0 flex-1 truncate">{repository.branch}</span>
      {clean ? (
        <span className="shrink-0" aria-hidden>✓</span>
      ) : (
        <>
          {repository.changed > 0 && (
            <span className="shrink-0 text-text-warning-primary" aria-hidden>M{repository.changed}</span>
          )}
          {repository.untracked > 0 && (
            <span className="shrink-0 text-status-green-text" aria-hidden>?{repository.untracked}</span>
          )}
        </>
      )}
    </span>
  );
}

function TreeNodeButton({ node, onSelectDir, onToggleDir, onOpenFile }: Pick<
  TreeRowProps, "node" | "onSelectDir" | "onToggleDir" | "onOpenFile"
>) {
  const drag = useFileTreeMentionDrag(node);
  const handleClick = useCallback(() => {
    if (node.isDir) {
      onSelectDir(node.path);
      onToggleDir(node.compactPaths ?? [node.path]);
    } else {
      onOpenFile(node.path);
    }
  }, [node.isDir, node.path, node.compactPaths, onToggleDir, onOpenFile, onSelectDir]);

  return (
    <button
      type="button"
      {...drag}
      onClick={handleClick}
      aria-expanded={node.isDir ? node.expanded : undefined}
      className={cx(
        "flex min-w-0 flex-1 select-none items-center gap-1 text-left outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring",
        // Git-ignored entries (`.git`, `.idea`, build output…) stay usable
        // but read as secondary: icon, name and badge fade together, while
        // the row's hover/selected background keeps full strength.
        node.ignored && "opacity-50",
      )}
      title={node.path}
    >
      <TreeNodeIcon node={node} />
      <span
        className={cx(
          // The folder/file name has display priority: it keeps its
          // natural width (truncating only when it alone overflows the
          // row), so the badge below yields space instead.
          "min-w-0 max-w-full shrink-0 truncate",
          // Spec: untracked files → green, modified files → orange, and
          // repo-root rows (workspace repo root + nested repos) → blue.
          // Plain folders never carry color.
          node.color === "untracked" && "text-status-green-text",
          node.color === "modified" && "text-text-warning-primary",
          node.color === "repository" && "text-status-blue-text",
        )}
      >
        {node.name}
      </span>
      {node.repository && <RepositoryBadge repository={node.repository} />}
    </button>
  );
}

export const TreeRow = memo(function TreeRow(props: TreeRowProps) {
  const { t } = useTranslation();
  const { node, selected, isRoot, onContextMenu, onMention, mentionLabel } = props;
  return (
    <div
      onContextMenu={(e) => onContextMenu(e, node)}
      className={cx(
        "group flex h-7 w-full items-center rounded-md pr-1 text-body-medium",
        "hover:bg-background-primary-hover",
        selected
          ? "bg-background-primary-active text-text-primary"
          : "text-text-primary",
      )}
      style={{ paddingLeft: 14 + node.depth * 14 }}
    >
      <TreeNodeButton {...props} />
      {!node.isDir && (
        <button
          type="button"
          className={ROOT_ACTION_CLASSES}
          title={t("files.openSplitRight")}
          aria-label={t("files.openSplitRight")}
          onClick={() => void useFilesStore.getState().openFile(node.path, undefined, "right")}
        >
          <Columns2 className="size-3.5" aria-hidden />
        </button>
      )}
      {isRoot && (
        <>
          <TreeRootRefreshButton />
          <TreeRootViewActions />
        </>
      )}
      <button
        type="button"
        aria-label={mentionLabel}
        title={mentionLabel}
        onClick={(e) => {
          e.stopPropagation();
          onMention(node.path);
        }}
        className="ml-auto hidden size-5 shrink-0 cursor-pointer items-center justify-center rounded text-foreground-icon-tertiary hover:bg-background-primary-active hover:text-text-primary group-hover:flex focus-visible:flex"
      >
        <Plus className="size-3.5" aria-hidden />
      </button>
    </div>
  );
});
