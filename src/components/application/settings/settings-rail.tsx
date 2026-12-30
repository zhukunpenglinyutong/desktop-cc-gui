"use client";

import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import ArrowLeft from "lucide-react/dist/esm/icons/arrow-left";
import Search from "lucide-react/dist/esm/icons/search";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { SidebarDisclosure } from "@/components/application/ai-chat/repo-tree";
import {
  WorkspaceSortableList,
  type RepoDragChrome,
} from "@/components/application/ai-chat/workspace-sortable-list";
import { Input } from "@/components/base/input/input";
import { WindowControls } from "@/components/application/window-controls";
import { cx } from "@/utils/cx";
import { useImeComposition } from "@/hooks/use-ime-composition";
import type { SettingsSearchHit } from "@/features/settings/settings-search";
import type { SettingsNavGroup, SettingsNavItem } from "./settings-shell";
import { SearchResults, type SearchResultGroup } from "./settings-rail-search";

/** One rail row recipe: back row, nav item and sortable row render from it,
 *  so icon and label columns stay aligned (the collapsible heading copies the
 *  same metrics). */
const RAIL_ROW = "flex items-center gap-1.5 rounded-lg p-1.5 text-left";

/** Plain rail row: icon + label in one select button (unchanged recipe). */
function NavButton({
  item,
  selected,
  onSelect,
}: {
  item: SettingsNavItem;
  selected: boolean;
  onSelect: (key: string) => void;
}) {
  return (
    <button
      type="button"
      aria-current={selected ? "page" : undefined}
      onClick={() => onSelect(item.key)}
      className={cx(
        RAIL_ROW,
        "w-auto shrink-0 cursor-pointer md:w-full",
        "outline-none transition-colors duration-150 ease focus-visible:ring-2 focus-visible:ring-border-focus-ring",
        selected
          ? "bg-background-secondary-hover"
          : "hover:bg-background-secondary-hover/60",
      )}
    >
      <span
        className={cx("flex shrink-0", item.disabled && "opacity-50 grayscale")}
      >
        <item.icon
          className="size-4 text-foreground-icon-primary"
          aria-hidden
        />
      </span>
      <span
        className={cx(
          "truncate text-body-regular",
          item.disabled ? "text-text-tertiary" : "text-text-primary",
        )}
      >
        {item.label}
      </span>
    </button>
  );
}

/**
 * Drag-sortable rail group (WorkspaceSortableList, same grip pattern as the
 * CLI channel rows): the item icon is the grip. Two sibling buttons — a
 * nested grip inside the select button would be invalid HTML. The grip only
 * exists on the md+ vertical rail; the horizontal mobile rail keeps a
 * static icon because the reorder axis is vertical.
 */
function SortableNavItems({
  group,
  page,
  collapsed = false,
  onSelect,
}: {
  group: SettingsNavGroup;
  page: string;
  /** Folded on the md+ rail; the mobile rail keeps the list either way. */
  collapsed?: boolean;
  onSelect: (key: string) => void;
}) {
  const sortableItems = useMemo(
    () => group.items.map((item) => ({ id: item.key, item })),
    [group.items],
  );
  return (
    <WorkspaceSortableList
      items={sortableItems}
      onReorder={(orderedKeys) => group.onReorderItems?.(orderedKeys)}
      className={cx(
        "flex w-auto flex-row gap-1 md:w-full md:flex-col md:gap-0",
        collapsed && "md:hidden",
      )}
      renderItem={({ item }, drag: RepoDragChrome | null) => {
        const selected = item.key === page;
        if (!drag?.dragHandleProps) {
          return (
            <NavButton item={item} selected={selected} onSelect={onSelect} />
          );
        }
        return (
          <div
            className={cx(
              RAIL_ROW,
              "w-full transition-colors duration-150 ease",
              selected
                ? "bg-background-secondary-hover"
                : "hover:bg-background-secondary-hover/60",
            )}
          >
            <button
              type="button"
              aria-label={group.dragHandleLabel}
              title={group.dragHandleLabel}
              {...drag.dragHandleProps}
              onClick={(event) => event.stopPropagation()}
              className={cx(
                "hidden shrink-0 cursor-grab touch-none md:flex",
                "outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring",
              )}
            >
              <item.icon
                className="size-4 shrink-0 text-foreground-icon-primary"
                aria-hidden
              />
            </button>
            <button
              type="button"
              aria-current={selected ? "page" : undefined}
              onClick={() => onSelect(item.key)}
              className={cx(
                "flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded-2lg text-left md:gap-2",
                "outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring",
              )}
            >
              <item.icon
                className="size-4 shrink-0 text-foreground-icon-primary md:hidden"
                aria-hidden
              />
              <span className="truncate text-body-regular text-text-primary">
                {item.label}
              </span>
            </button>
          </div>
        );
      }}
    />
  );
}

/** Expanded state for one rail group: explicit user fold state wins, then
 *  the group default, then "the current page lives here" (so a deep link
 *  never lands in a folded group). A persisted (controlled) fold yields to
 *  the current page too, since it outlives the deep-link remount that
 *  clears `expandedGroups`. An active search expands everything. */
function isRailGroupExpanded(
  group: SettingsNavGroup,
  groupKey: string,
  page: string,
  searching: boolean,
  expandedGroups: Record<string, boolean>,
): boolean {
  if (!group.collapsible || searching) return true;
  const explicit = expandedGroups[groupKey];
  if (explicit !== undefined) return explicit;
  if (group.expanded !== undefined) {
    return group.expanded || group.items.some((item) => item.key === page);
  }
  if (group.defaultExpanded) return true;
  return group.items.some((item) => item.key === page);
}

function RailGroupHeading({
  group,
  expanded,
  onToggle,
}: {
  group: SettingsNavGroup;
  expanded: boolean;
  onToggle: () => void;
}) {
  if (!group.label) return null;
  if (!group.collapsible) {
    return (
      <span className="hidden truncate pl-1.5 text-body-regular text-text-tertiary md:block">
        {group.label}
      </span>
    );
  }
  return (
    <button
      type="button"
      aria-expanded={expanded}
      onClick={onToggle}
      className={cx(
        "hidden w-auto shrink-0 cursor-pointer items-center gap-1.5 rounded-lg p-1.5 text-left md:flex md:w-full",
        "outline-none transition-colors duration-150 ease hover:bg-background-secondary-hover/60 focus-visible:ring-2 focus-visible:ring-border-focus-ring",
      )}
    >
      <span className="min-w-0 flex-1 truncate text-body-regular text-text-tertiary">
        {group.label}
      </span>
      <ChevronRight
        className={cx(
          "size-4 shrink-0 text-foreground-icon-secondary transition-transform duration-150 ease",
          expanded && "rotate-90",
        )}
        aria-hidden
      />
    </button>
  );
}

/** One rail section: heading (static or fold toggle) plus item list. */
function RailGroupSection({
  group,
  groupIndex,
  page,
  searching,
  expandedGroups,
  onToggleGroup,
  onSelect,
}: {
  group: SettingsNavGroup;
  groupIndex: number;
  page: string;
  searching: boolean;
  expandedGroups: Record<string, boolean>;
  onToggleGroup: (key: string, nextExpanded: boolean) => void;
  onSelect: (key: string) => void;
}) {
  const groupKey = group.id ?? group.label ?? String(groupIndex);
  // Folded is the default for a collapsible group; an active search opens
  // matches so none stay hidden behind a chevron. A page reached inside a
  // folded group (deep link, probe landing later) unfolds that group —
  // unless the user folded it by hand, which stores an explicit `false`.
  const expanded = isRailGroupExpanded(group, groupKey, page, searching, expandedGroups);
  return (
    <div
      className={cx(
        "flex w-auto shrink-0 flex-row gap-1.5 pt-1 md:w-full md:flex-col md:gap-1",
        // Pull a nested bucket 12px up into the gap above it; index 0 keeps
        // the container's own edge (a search can promote a bucket to the
        // first visible row).
        group.nested && groupIndex > 0 && "md:-mt-3",
      )}
    >
      <RailGroupHeading
        group={group}
        expanded={expanded}
        onToggle={() => {
          if (searching && group.onExpandedChange) return;
          onToggleGroup(groupKey, !expanded);
          group.onExpandedChange?.(!expanded);
        }}
      />
      {group.onExpandedChange ? (
        <>
          <div className="flex flex-row gap-1 md:hidden">
            {group.items.map((item) => (
              <NavButton key={item.key} item={item} selected={item.key === page} onSelect={onSelect} />
            ))}
          </div>
          <div className="hidden md:block" data-settings-plugin-items>
            <SidebarDisclosure expanded={expanded} keepMounted>
              {group.onReorderItems && !searching ? (
                <SortableNavItems group={group} page={page} onSelect={onSelect} />
              ) : group.items.map((item) => (
                <NavButton key={item.key} item={item} selected={item.key === page} onSelect={onSelect} />
              ))}
            </SidebarDisclosure>
          </div>
        </>
      ) : group.onReorderItems && !searching ? (
        <SortableNavItems
          group={group}
          page={page}
          collapsed={!expanded}
          onSelect={onSelect}
        />
      ) : (
        <div
          className={cx(
            "flex w-auto flex-row gap-1 md:w-full md:flex-col md:gap-0",
            !expanded && "md:hidden",
          )}
        >
          {group.items.map((item) => (
            <NavButton
              key={item.key}
              item={item}
              selected={item.key === page}
              onSelect={onSelect}
            />
          ))}
        </div>
      )}
    </div>
  );
}

interface SettingsRailProps {
  ariaLabel: string;
  customControls: boolean;
  trafficLightInset: boolean;
  query: string;
  onQueryChange: (value: string) => void;
  onClose: () => void;
  searching: boolean;
  visibleGroups: SettingsNavGroup[];
  /** Rows inside the pages that the query matched, grouped by page. */
  resultGroups: SearchResultGroup[];
  page: string;
  expandedGroups: Record<string, boolean>;
  onToggleGroup: (key: string, nextExpanded: boolean) => void;
  onSelect: (key: string) => void;
  onSelectHit: (hit: SettingsSearchHit) => void;
  railScrolled: boolean;
  onRailScrolled: (scrolled: boolean) => void;
}

function RailSearchHeader({
  query,
  onQueryChange,
  onClose,
  onSelectHit,
  resultGroups,
}: Pick<SettingsRailProps, "query" | "onQueryChange" | "onClose" | "onSelectHit" | "resultGroups">) {
  const { t } = useTranslation();
  const { ownsKey, inputProps } = useImeComposition();
  /** Enter opens the top result: the label lane and the hit lane both put
   *  their best match first, the hit lane because it leads the rail. */
  const firstHit = resultGroups[0]?.hits[0] ?? null;
  return (
    <div className="hidden md:flex md:w-full md:shrink-0 md:flex-col md:gap-1.5">
      <button
        type="button"
        onClick={onClose}
        className={cx(
          RAIL_ROW,
          "w-full cursor-pointer",
          "outline-none transition-colors duration-150 ease hover:bg-background-secondary-hover/60 focus-visible:ring-2 focus-visible:ring-border-focus-ring",
        )}
      >
        <ArrowLeft
          className="size-4 shrink-0 text-foreground-icon-secondary"
          aria-hidden
        />
        <span className="truncate text-body-regular text-text-secondary">
          {t("settings.backToApp")}
        </span>
      </button>
      <Input
        {...inputProps}
        aria-label={t("common.search")}
        placeholder={t("settings.searchPlaceholder")}
        value={query}
        onChange={onQueryChange}
        onKeyDown={(event) => {
          if (ownsKey(event.nativeEvent)) return;
          if (event.key === "Enter" && firstHit) {
            event.preventDefault();
            onSelectHit(firstHit);
            return;
          }
          if (event.key === "Escape") {
            // The react-aria input stops keydown propagation, so
            // Escape can't fall through to the window close listener —
            // clear a query first, close the page when the box is empty.
            if (query) onQueryChange("");
            else onClose();
          }
        }}
        leadingIcon={Search}
        size="small"
        /* Codex-style field: white fill with a 1px hairline (the shell's
           idle ring is transparent; the inset shadow supplies the
           border without fighting hover/focus ring colors). The fill
           needs `!` — the shell's own bg utility is emitted later in
           the stylesheet and would win otherwise. */
        fieldClassName="bg-background-primary-default! shadow-[inset_0_0_0_1px_var(--color-separator-border)]"
      />
    </div>
  );
}

/** The rail: drag strip, back/search header, then the scrollable group
 *  list with its progressive top fade. */
export function SettingsRail(props: SettingsRailProps) {
  const {
    ariaLabel, trafficLightInset, customControls,
    visibleGroups, resultGroups, searching, onSelectHit,
    page, expandedGroups, onToggleGroup, onSelect,
    railScrolled, onRailScrolled,
  } = props;
  const { t } = useTranslation();
  return (
    <nav
      aria-label={ariaLabel}
      className="flex w-full shrink-0 flex-row gap-5 overflow-x-auto border-b border-separator-border bg-background-secondary-default p-2.5 md:w-[300px] md:flex-col md:gap-5 md:overflow-x-visible md:border-r md:border-b-0"
    >
      {/* Window drag strip reaching the overlay titlebar (same recipe as
          SidebarDragStrip): clears the floating macOS traffic lights so
          back/search don't sit under them, and drags the window from
          blank spots — Tauri toggles maximize on double-click. */}
      <div
        data-tauri-drag-region="deep"
        className={cx(
          "hidden w-full shrink-0 items-center md:flex md:-mb-3",
          trafficLightInset ? "h-6.25" : "h-3",
        )}
      >
        {customControls && <WindowControls className="pl-2" />}
      </div>
      {/* Back + search — vertical rail only; mobile closes via the X. */}
      <RailSearchHeader
        query={props.query}
        onQueryChange={props.onQueryChange}
        onClose={props.onClose}
        resultGroups={resultGroups}
        onSelectHit={onSelectHit}
      />

      {/* Group list — the rail's only scroll region on md+, so rows never
          slide under the floating traffic lights and back/search stay
          fixed. `contents` on mobile keeps the groups as direct flex
          children of the horizontal-scrolling nav (unchanged recipe). */}
      <div className="contents md:relative md:min-h-0 md:flex-1">
        <div
          className="scrollbar-none contents md:flex md:h-full md:w-full md:flex-col md:gap-5 md:overflow-y-auto"
          onScroll={(e) => onRailScrolled(e.currentTarget.scrollTop > 0)}
        >
          {searching && visibleGroups.length === 0 && resultGroups.length === 0 ? (
            <span className="hidden px-1.5 text-body-2-medium text-text-tertiary md:block">
              {t("settings.searchEmpty")}
            </span>
          ) : (
            <>
              {/* 命中行（页面内部的行）：组标题是页面名，行内两行是「行标签 +
                  所在卡片」，连起来读就是路径 通用 › 桌面宠物 › 显示桌面宠物。 */}
              <SearchResults resultGroups={resultGroups} onSelectHit={onSelectHit} />
              {/* 页面标题 lane：消息查询命中页名时仍按原来的分组列出行。 */}
              {visibleGroups.map((group, groupIndex) => (
                <RailGroupSection
                  key={group.id ?? group.label ?? groupIndex}
                  group={group}
                  groupIndex={groupIndex}
                  page={page}
                  searching={searching}
                  expandedGroups={expandedGroups}
                  onToggleGroup={onToggleGroup}
                  onSelect={onSelect}
                />
              ))}
            </>
          )}
        </div>
        {/* Progressive top fade (same recipe as the content pane): rows
            dissolve under the fixed header instead of hard-cutting. */}
        <div
          aria-hidden
          className={cx(
            "pointer-events-none absolute inset-x-0 top-0 hidden h-8 bg-linear-to-b from-background-secondary-default to-transparent md:block",
            "transition-opacity duration-200 ease-out",
            railScrolled ? "opacity-100" : "opacity-0",
          )}
        />
      </div>
    </nav>
  );
}
