"use client";

import { useCallback, useEffect, useRef, useState, type ComponentType, type ReactNode } from "react";
import { needsWindowControls, useTitlebarStyle } from "@/features/settings/titlebar";
import { IS_MAC } from "@/lib/platform";
import { cx } from "@/utils/cx";
import { useBrowserOcclusion } from "@/features/browser/occlusion";
import { isImeKey } from "@/hooks/use-ime-composition";
import type { SettingsSearchEntry, SettingsSearchHit } from "@/features/settings/settings-search";
import { SettingsContent, type AnchorRequest } from "./settings-content";
import { SettingsRail } from "./settings-rail";
import { useSettingsSearch } from "./settings-rail-search";

/**
 * The app-wide fullscreen settings page, opened on the /settings route from
 * the sidebar's "Settings" item. The shell is content-agnostic: nav groups,
 * page titles, and page bodies come in as props so feature code owns the
 * actual settings.
 *
 * Shell layout:
 *   root      fixed inset-0, z-100 (dialogs from inside settings portal at
 *             z-110 and still outrank it), fades in on mount. Rendered as a
 *             non-modal <dialog open> so the element carries native dialog
 *             semantics without entering the top layer (a top-layer shell
 *             would cover the z-110 portals).
 *   rail      300px, bg background/secondary, 1px right border, p 10 —
 *             back-to-app row + search box fixed on top (md+ vertical rail
 *             only; mobile closes via the content header's X), then the
 *             group list as the rail's only scroll region — rows never
 *             slide under the overlay traffic lights. Rows follow the Codex
 *             hierarchy: 14px regular-weight labels in text/primary over
 *             near-black icons (foreground/icon-primary), a muted tertiary
 *             section heading and a muted back row — selection is carried by
 *             the row fill alone (background/secondary/hover). The reference
 *             rail renders every row at font-normal (its nav button is passed
 *             `font-normal`); Body/Medium made our labels read visibly
 *             heavier and darker than Codex at the same size. Item rows stack
 *             without a gap: p-1.5 + the 20px line box = the 32px row,
 *             matching the reference rail's pitch.
 *   content   px 32, title row fixed, 720px reading column centered in the
 *             pane — the title row and the page body share it (the close
 *             button stays on the pane's right edge), so wide windows keep
 *             every row's label→control distance short instead of
 *             stretching it edge to edge. The page itself scrolls when
 *             taller than the shell.
 *
 * Rail groups are Codex-style sections: a muted heading over an item list,
 * spaced 24px apart on the md+ rail (list gap 20px + the group's 4px top
 * padding). A group opts into folding with `collapsible` (the CLI 管理 rail
 * and its two buckets) — its heading becomes a toggle whose chevron trails
 * the label, so heading text keeps the rail's left inset (the same column as
 * a static heading) instead of sitting in the item-icon column. The buckets
 * also set `nested`: their gap to the group above drops to 12px so they read
 * as part of CLI 管理 instead of as a new section. Every other group stays
 * static, matching the reference rail. The fold is session-local (no
 * localStorage) and only applies to the md+ vertical rail, which owns the
 * headings; the mobile rail keeps every item. Search renders two lanes and
 * suspends drag-sort — a filtered list has no stable reorder axis. The 命中行
 * lane (`searchEntries`, see `settings-search.ts`) lists the rows *inside* the
 * pages, grouped under the page title with the row's card heading as its
 * second line — 通用 › 桌面宠物 › 显示桌面宠物; choosing one opens that page,
 * scrolls the row into view and flashes it. The page-title lane is the plain
 * label filter it always was. Escape
 * closes the page (the search box consumes it first to clear the query).
 */

type IconComponent = ComponentType<{
  className?: string;
  "aria-hidden"?: boolean | "true" | "false";
}>;

/** Default for a shell that was handed no index (tests, future pages). */
const NO_SEARCH_ENTRIES: readonly SettingsSearchEntry[] = [];

export interface SettingsNavItem {
  key: string;
  label: string;
  icon: IconComponent;
  /** Disabled entry (a CLI the user turned off): grayed icon and label. */
  disabled?: boolean;
}

export interface SettingsNavGroup {
  /** Stable id used as the rail key; falls back to the label (localized —
   *  unstable across languages). */
  id?: string;
  /** Muted section heading; omit for an unlabeled group. */
  label?: string;
  /** Foldable rail section: the heading becomes a chevron toggle and the
   *  item list folds away on the md+ vertical rail. */
  collapsible?: boolean;
  /** Sub-section of the group above (the CLI 管理 buckets): the md+ rail
   *  tightens the gap above it (12px instead of the 24px section gap) so it
   *  reads as part of that group. A nested group can never be the rail's
   *  first row. */
  nested?: boolean;
  /** Initial state of a collapsible group the user hasn't toggled yet
   *  (default: folded). */
  defaultExpanded?: boolean;
  /** 可选的受控折叠状态，由调用方负责持久化；当前页在本组时仍会展开，
   *  直到用户在本次打开期间手动折叠。 */
  expanded?: boolean;
  onExpandedChange?: (expanded: boolean) => void;
  /** When set, the group's items render as a drag-sortable list (the item
   *  icon becomes the grip, md+ vertical rail only) and a drop reports the
   *  new key order. */
  onReorderItems?: (orderedKeys: string[]) => void;
  /** aria-label/title for the drag grip; required with onReorderItems. */
  dragHandleLabel?: string;
  items: SettingsNavItem[];
}

export interface SettingsShellProps {
  /** Called by the back button, close button, and Escape key. */
  onClose: () => void;
  /** Page selected when the shell mounts (the ?page= deep link). A deep
   *  link that changes while the shell is open remounts it via a key at the
   *  call site, so the shell treats this as mount-time state only. */
  defaultPage?: string;
  /** Rail/dialog label (visible title row uses the page title). */
  ariaLabel: string;
  groups: SettingsNavGroup[];
  titles: Record<string, string>;
  renderPage: (key: string) => ReactNode;
  /** Optional per-page action cluster rendered next to the title (e.g. the
   *  CLI 管理 docs/version/update controls). */
  renderHeaderActions?: (key: string) => ReactNode;
  /** Declarative index of the rows inside the pages (`settings-search.ts`).
   *  The shell owns the matching and the rendering so the index stays plain
   *  data; a page without entries is searchable by title only. */
  searchEntries?: readonly SettingsSearchEntry[];
}

function useSettingsDialog(onClose: () => void) {
  // A dialog above Settings owns its Escape regardless of window listener order.
  const shellRef = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || isImeKey(event)) return;
      const dialog = event.target instanceof Element && event.target.closest("dialog");
      if (dialog && dialog !== shellRef.current) return;
      onClose();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  // Fade in on mount; no exit transition (the route unmounts immediately).
  const [entered, setEntered] = useState(false);
  useEffect(() => {
    const id = requestAnimationFrame(() => setEntered(true));
    return () => cancelAnimationFrame(id);
  }, []);

  return { shellRef, entered };
}

function useSettingsNavigation(initialPage: string) {
  const [page, setPage] = useState(initialPage);
  const [anchorRequest, setAnchorRequest] = useState<AnchorRequest | null>(null);
  /** Fold state of collapsible groups, keyed by group id; session-local, so
   *  reopening settings starts from each group's default again. */
  const [expandedGroups, setExpandedGroups] = useState<
    Record<string, boolean>
  >({});
  // Top fade over the scrolling page so rows dissolve under the title row
  // instead of cutting sharply (same recipe as the medical alerts feed).
  const [contentScrolled, setContentScrolled] = useState(false);
  /** Rail counterpart of contentScrolled: drives the group list's top fade
   *  now that the list scrolls on its own under the fixed header. */
  const [railScrolled, setRailScrolled] = useState(false);
  // A page reached inside a folded group (deep link, page change) unfolds
  // that group so the selected row is never hidden; the fold stays
  // user-owned, so an explicit fold is never re-opened. Computed during
  // render in RailGroupSection instead of mirrored into state by an effect.

  const toggleGroup = useCallback(
    (groupKey: string, nextExpanded: boolean) => {
      setExpandedGroups((prev) => ({ ...prev, [groupKey]: nextExpanded }));
    },
    [],
  );
  const selectPage = useCallback((key: string) => {
    setPage(key);
    setContentScrolled(false);
    // A plain rail click ends any search reveal still in flight.
    setAnchorRequest(null);
  }, []);
  /** Open the page a search hit lives on and reveal that row. The query stays
   *  in the box (the rail keeps the results up, so the next hit is one click
   *  away); the page title row already names where the jump landed. */
  const selectHit = useCallback((hit: SettingsSearchHit) => {
    setPage(hit.entry.page);
    setContentScrolled(false);
    setAnchorRequest({
      anchor: hit.entry.anchor,
      activatorAnchor: hit.entry.activatorAnchor,
    });
  }, []);

  return {
    page,
    anchorRequest,
    contentScrolled,
    setContentScrolled,
    railScrolled,
    setRailScrolled,
    expandedGroups,
    toggleGroup,
    selectPage,
    selectHit,
  };
}

export function SettingsShell({
  onClose,
  defaultPage,
  ariaLabel,
  groups,
  titles,
  renderPage,
  renderHeaderActions,
  searchEntries = NO_SEARCH_ENTRIES,
}: SettingsShellProps) {
  // macOS Overlay titlebar: the system traffic lights float over the
  // rail's top-left; Windows 仿 mac mode draws its own controls instead.
  // Both need the rail's first content row pushed below them.
  const titlebarStyle = useTitlebarStyle();
  const customControls = needsWindowControls(titlebarStyle);
  const trafficLightInset = IS_MAC || customControls;
  const firstKey = groups[0]?.items[0]?.key ?? "general";
  // The page renders above any surface, including the native browser
  // webview — which must hide for HTML to paint over it.
  useBrowserOcclusion(true);
  /** Page selected on mount (the ?page= deep link), General otherwise. */
  const {
    page,
    anchorRequest,
    contentScrolled,
    setContentScrolled,
    railScrolled,
    setRailScrolled,
    expandedGroups,
    toggleGroup,
    selectPage,
    selectHit,
  } = useSettingsNavigation(defaultPage ?? firstKey);
  const { shellRef, entered } = useSettingsDialog(onClose);
  const { query, setQuery, searching, visibleGroups, resultGroups } =
    useSettingsSearch(groups, titles, searchEntries);

  return (
    <dialog
      ref={shellRef}
      open
      aria-label={ariaLabel}
      className={cx(
        "fixed inset-0 z-100 m-0 flex h-full max-h-none w-full max-w-none flex-col border-0 bg-background-full p-0 md:flex-row",
        "transition-opacity duration-200 ease-out",
        entered ? "opacity-100" : "opacity-0",
      )}
    >
      <SettingsRail
        ariaLabel={ariaLabel}
        customControls={customControls}
        trafficLightInset={trafficLightInset}
        query={query}
        onQueryChange={setQuery}
        onClose={onClose}
        searching={searching}
        visibleGroups={visibleGroups}
        resultGroups={resultGroups}
        page={page}
        expandedGroups={expandedGroups}
        onToggleGroup={toggleGroup}
        onSelect={selectPage}
        onSelectHit={selectHit}
        railScrolled={railScrolled}
        onRailScrolled={setRailScrolled}
      />
      <SettingsContent
        ariaLabel={ariaLabel}
        page={page}
        titles={titles}
        renderHeaderActions={renderHeaderActions}
        renderPage={renderPage}
        anchorRequest={anchorRequest}
        contentScrolled={contentScrolled}
        onContentScrolled={setContentScrolled}
        onClose={onClose}
      />
    </dialog>
  );
}
