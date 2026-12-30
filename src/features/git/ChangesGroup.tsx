import {
  memo, useCallback, useLayoutEffect, useMemo, useRef, useState,
  type CSSProperties, type Key, type RefObject,
} from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { useTranslation } from "react-i18next";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { Checkbox } from "@/components/base/checkbox/checkbox";
import type { GitFileEntry } from "@/lib/ipc";
import { cx } from "@/utils/cx";
import type { ChangesFileMenuOpener } from "./ChangesFileContextMenu";
import { buildGitTree, flattenGitTree } from "./git-tree";
import { DirectoryRow, FileRow } from "./GitTreeRow";

interface GroupSectionProps {
  visible: boolean;
  scrollElement: HTMLDivElement | null;
  scrollOffset: RefObject<number>;
  title: string;
  entries: GitFileEntry[];
  viewMode: "flat" | "tree";
  selectedFiles: Set<string>;
  onToggleSelectFile: (path: string) => void;
  onToggleSelectDir: (paths: string[]) => void;
  onToggleSelectGroup: (paths: string[]) => void;
  groupActionLabel: string;
  onGroupAction: (files: string[]) => void;
  rowActionLabel: string;
  rowActionKind: "stage" | "unstage";
  onRowAction: (file: string) => void;
  /** Discard is destructive and only meaningful for worktree-side groups
   *  (unstaged/untracked); staged rows get no discard button. */
  rowDiscardLabel?: string;
  onRowDiscard?: (file: string) => void;
  /** Red group-level discard next to the stage-all action, same groups. */
  groupDiscardLabel?: string;
  onGroupDiscard?: (files: string[]) => void;
  onOpen: (file: string) => void;
  onRowContextMenu: ChangesFileMenuOpener;
  actionBusy: boolean;
  isNew?: boolean;
}

function canDiscard(entry: GitFileEntry) {
  // Older status responses have only Git's trailing slash for a directory.
  return entry.discardable !== false && !entry.path.endsWith("/");
}

function useGroupTree({ entries, viewMode }: GroupSectionProps) {
  const [collapsedDirIds, setCollapsedDirIds] = useState<Set<string>>(new Set());
  const toggleDirOpen = useCallback((id: string) => {
    setCollapsedDirIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
  }, []);

  const tree = useMemo(() => {
    if (viewMode !== "tree") return [];
    return buildGitTree(entries);
  }, [entries, viewMode]);

  const visibleTreeItems = useMemo(() => {
    if (viewMode !== "tree") return [];
    return flattenGitTree(tree, collapsedDirIds);
  }, [tree, collapsedDirIds, viewMode]);

  const protectedPaths = useMemo(
    () => new Set(entries.filter(f => !canDiscard(f)).map(f => f.path)),
    [entries],
  );
  return { visibleTreeItems, collapsedDirIds, toggleDirOpen, protectedPaths };
}

type GroupTree = ReturnType<typeof useGroupTree>;

function useGroupRows(
  { entries, scrollElement, scrollOffset, viewMode, visible }: GroupSectionProps,
  open: boolean,
  visibleTreeItems: GroupTree["visibleTreeItems"],
) {
  const listRef = useRef<HTMLUListElement>(null);
  const [scrollMargin, setScrollMargin] = useState(0);

  const itemCount = viewMode === "tree" ? visibleTreeItems.length : entries.length;
  const virtual = itemCount > 40;

  useLayoutEffect(() => {
    const scroller = scrollElement;
    if (!visible || !open || !virtual || !scroller) return;
    const measure = () => {
      if (!listRef.current) return;
      setScrollMargin(
        listRef.current.getBoundingClientRect().top -
          scroller.getBoundingClientRect().top +
          scroller.scrollTop,
      );
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(scroller);
    for (const child of scroller.children) observer.observe(child);
    return () => observer.disconnect();
  }, [visible, open, virtual, itemCount, scrollElement]);

  const getItemKey = useCallback(
    (index: number) => {
      if (viewMode === "tree") {
        return visibleTreeItems[index]?.id ?? `item-${index}`;
      }
      return entries[index]?.path ?? `item-${index}`;
    },
    [viewMode, visibleTreeItems, entries],
  );

  const virtualizer = useVirtualizer({
    count: itemCount,
    getScrollElement: () => scrollElement,
    estimateSize: () => 32,
    getItemKey,
    overscan: 5,
    scrollMargin,
    initialOffset: () => scrollOffset.current ?? 0,
    enabled: visible && open && virtual,
  });

  const rows = !visible
    ? []
    : virtual
    ? virtualizer.getVirtualItems()
    : Array.from({ length: itemCount }, (_, index) => ({
        key: viewMode === "tree" ? visibleTreeItems[index]?.id : entries[index]?.path,
        index,
        start: index * 32 + scrollMargin,
        size: 32,
      }));

  return { rows, scrollMargin, listRef, itemCount };
}

function GroupHeader({ group, open, onToggle }: {
  group: GroupSectionProps;
  open: boolean;
  onToggle: () => void;
}) {
  const {
    entries, title, selectedFiles, onToggleSelectGroup, groupActionLabel,
    onGroupAction, groupDiscardLabel, onGroupDiscard, actionBusy,
  } = group;
  const { t } = useTranslation();
  const allGroupPaths = useMemo(() => entries.map((e) => e.path), [entries]);
  const selectedCountInGroup = useMemo(
    () => allGroupPaths.filter((p) => selectedFiles.has(p)).length,
    [allGroupPaths, selectedFiles],
  );
  const groupSelectedState: "all" | "some" | "none" =
    selectedCountInGroup === 0
      ? "none"
      : selectedCountInGroup === allGroupPaths.length
      ? "all"
      : "some";

  return (
    <div
      className={cx(
        "sticky top-[33px] z-10 flex items-center gap-1.5 bg-background-secondary-default px-3 py-1.5",
        "border-b border-separator-border",
      )}
    >
      <button
        type="button"
        className="flex items-center text-foreground-icon-tertiary hover:text-foreground-icon-secondary"
        onClick={onToggle}
        aria-expanded={open}
        aria-label={open ? t("git.collapseGroup", { title }) : t("git.expandGroup", { title })}
      >
        {open ? (
          <ChevronDown aria-hidden className="size-4" />
        ) : (
          <ChevronRight aria-hidden className="size-4" />
        )}
      </button>

      <div className="flex shrink-0 items-center justify-center">
        <Checkbox
          size="sm"
          isSelected={groupSelectedState === "all"}
          isIndeterminate={groupSelectedState === "some"}
          onChange={() => onToggleSelectGroup(allGroupPaths)}
          aria-label={title}
        />
      </div>

      <button
        type="button"
        className="flex min-w-0 flex-1 items-center gap-1 text-left"
        onClick={onToggle}
      >
        <span className="text-body-medium text-text-secondary">{title}</span>
        <span className="text-xs text-text-tertiary">{entries.length}</span>
      </button>

      {groupDiscardLabel !== undefined && onGroupDiscard !== undefined && entries.every(canDiscard) && (
        <button
          type="button"
          disabled={actionBusy}
          onClick={() => onGroupDiscard(entries.map((f) => f.path))}
          className={cx(
            "shrink-0 rounded px-1.5 py-0.5 text-xs text-text-error-primary",
            "hover:bg-background-tertiary-hover disabled:text-text-disabled",
          )}
        >
          {groupDiscardLabel}
        </button>
      )}
      <button
        type="button"
        disabled={actionBusy}
        onClick={() => onGroupAction(entries.map((f) => f.path))}
        className={cx(
          "shrink-0 rounded px-1.5 py-0.5 text-xs text-text-secondary",
          "hover:bg-background-tertiary-hover disabled:text-text-disabled",
        )}
      >
        {groupActionLabel}
      </button>
    </div>
  );
}

interface RowPosition {
  index: number;
  key: Key | undefined;
  style: CSSProperties;
}

function renderFile(
  group: GroupSectionProps,
  position: RowPosition,
  entry: GitFileEntry,
  path: string,
  displayName?: string,
  indent?: number,
) {
  const {
    selectedFiles, onToggleSelectFile, rowActionLabel, rowActionKind, onRowAction,
    rowDiscardLabel, onRowDiscard, onOpen, onRowContextMenu, actionBusy, isNew = false,
  } = group;
  return (
    <FileRow
      key={position.key}
      entry={entry}
      style={position.style}
      displayName={displayName}
      indent={indent}
      isSelected={selectedFiles.has(path)}
      onToggleSelect={onToggleSelectFile}
      actionLabel={rowActionLabel}
      actionKind={rowActionKind}
      onAction={onRowAction}
      discardLabel={rowDiscardLabel}
      onDiscard={canDiscard(entry) ? onRowDiscard : undefined}
      onOpen={onOpen}
      onContextMenu={onRowContextMenu}
      actionBusy={actionBusy}
      isNew={isNew}
    />
  );
}

function renderTreeRow(group: GroupSectionProps, tree: GroupTree, position: RowPosition) {
  const { visibleTreeItems, collapsedDirIds, toggleDirOpen } = tree;
  const {
    selectedFiles, onToggleSelectDir, rowActionLabel, rowActionKind,
    onGroupAction, rowDiscardLabel, onGroupDiscard, actionBusy,
  } = group;
  const item = visibleTreeItems[position.index];
  if (!item) return null;
  const indent = 12 + item.depth * 16;
  if (item.type === "file") {
    return renderFile(group, position, item.entry, item.path, item.name, indent);
  }
  const isAllSelected = item.allPaths.every((p) => selectedFiles.has(p));
  const isSomeSelected =
    !isAllSelected && item.allPaths.some((p) => selectedFiles.has(p));
  const selectedState = isAllSelected ? "all" : isSomeSelected ? "some" : "none";
  return (
    <DirectoryRow
      key={position.key}
      node={item}
      style={position.style}
      indent={indent}
      isOpen={!collapsedDirIds.has(item.id)}
      onToggleOpen={toggleDirOpen}
      selectedState={selectedState}
      onToggleSelect={onToggleSelectDir}
      actionLabel={rowActionLabel}
      actionKind={rowActionKind}
      onAction={onGroupAction}
      discardLabel={rowDiscardLabel}
      onDiscard={tree.protectedPaths.size && item.allPaths.some(p => tree.protectedPaths.has(p)) ? undefined : onGroupDiscard}
      actionBusy={actionBusy}
    />
  );
}

function renderFlatRow(group: GroupSectionProps, position: RowPosition) {
  const entry = group.entries[position.index];
  return entry ? renderFile(group, position, entry, entry.path) : null;
}

export const GroupSection = memo(function GroupSection(group: GroupSectionProps) {
  const [open, setOpen] = useState(true);
  const tree = useGroupTree(group);
  const { rows, scrollMargin, listRef, itemCount } = useGroupRows(group, open, tree.visibleTreeItems);
  if (group.entries.length === 0) return <section hidden />;

  return (
    <section>
      <GroupHeader group={group} open={open} onToggle={() => setOpen((value) => !value)} />
      {open && (
        <ul ref={listRef} className="relative" style={{ height: itemCount * 32 }}>
          {rows.map((row) => {
            const transform = `translateY(${row.start - scrollMargin}px)`;
            const rowStyle = {
              position: "absolute" as const,
              top: 0,
              left: 0,
              width: "100%",
              height: row.size,
              transform,
            };
            const position = { index: row.index, key: row.key, style: rowStyle };
            return group.viewMode === "tree"
              ? renderTreeRow(group, tree, position)
              : renderFlatRow(group, position);
          })}
        </ul>
      )}
    </section>
  );
});
