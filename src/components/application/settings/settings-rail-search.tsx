"use client";

import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { createSettingsSearch, type SettingsSearchEntry, type SettingsSearchHit } from "@/features/settings/settings-search";
import { cx } from "@/utils/cx";
import type { SettingsNavGroup, SettingsNavItem } from "./settings-shell";

/** One page's search hits, rendered as a rail group: the page title is the
 *  heading and every hit a two-line row (label over its card heading), so the
 *  result reads as the path 通用 › 桌面宠物 › 显示桌面宠物. */
export interface SearchResultGroup {
  page: string;
  title: string;
  icon?: SettingsNavItem["icon"];
  hits: SettingsSearchHit[];
}

// Builtins switch language in place. Plugin bundles may also change while
// a search is open, without changing the active language.
const searchTranslationEvents = { bindI18n: "languageChanged loaded", bindI18nStore: "added removed" };

export function useSettingsSearch(
  groups: SettingsNavGroup[],
  titles: Record<string, string>,
  searchEntries: readonly SettingsSearchEntry[],
) {
  const { t, i18n } = useTranslation(undefined, searchTranslationEvents);
  const match = useMemo(
    () => createSettingsSearch(searchEntries, t),
    [searchEntries, searchEntries.length, t, i18n.language],
  );
  // Rail search, two lanes: rows inside the pages (`resultGroups`, built
  // below from `searchEntries`) and page titles (the label filter below,
  // groups keep their headings as context and empty buckets drop entirely).
  const [query, setQuery] = useState("");
  const searching = query.trim().length > 0;
  const visibleGroups = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return groups;
    return groups.flatMap((group) => {
      const items = group.items.filter((item) =>
        item.label.toLowerCase().includes(needle),
      );
      return items.length > 0 ? [{ ...group, items }] : [];
    });
  }, [groups, query]);

  /** Page key → its rail icon, so a hit row shows the page's own mark. */
  const iconByPage = useMemo(() => {
    const map = new Map<string, SettingsNavItem["icon"]>();
    for (const group of groups) {
      for (const item of group.items) map.set(item.key, item.icon);
    }
    return map;
  }, [groups]);

  /** Rows *inside* the pages matching the query, grouped by page in rail
   *  order (the shell owns the matching so `searchEntries` stays data —
   *  `settings-search.ts` documents the index). Pages are only listed when
   *  the rail knows them: a page whose title the rail cannot render must not
   *  produce a hit that opens nowhere. */
  const resultGroups = useMemo(() => {
    if (!searching) return [];
    const hits = match(query);
    if (hits.length === 0) return [];
    const byPage = new Map<string, SettingsSearchHit[]>();
    for (const hit of hits) {
      const bucket = byPage.get(hit.entry.page);
      if (bucket) bucket.push(hit);
      else byPage.set(hit.entry.page, [hit]);
    }
    const ordered: SearchResultGroup[] = [];
    for (const group of groups) {
      for (const item of group.items) {
        const pageHits = byPage.get(item.key);
        if (!pageHits) continue;
        ordered.push({
          page: item.key,
          title: titles[item.key] ?? item.label,
          icon: iconByPage.get(item.key),
          hits: pageHits,
        });
      }
    }
    return ordered;
  }, [searching, query, match, groups, titles, iconByPage]);

  return { query, setQuery, searching, visibleGroups, resultGroups };
}

/** One search hit: the row label over the card heading it sits under (the page
 *  name is the group heading above), so the result reads as a path. */
function SearchHitRow({
  hit,
  icon: Icon,
  onSelect,
}: {
  hit: SettingsSearchHit;
  icon?: SettingsNavItem["icon"];
  onSelect: (hit: SettingsSearchHit) => void;
}) {
  return (
    <button
      type="button"
      onClick={() => onSelect(hit)}
      className={cx(
        "flex w-auto shrink-0 cursor-pointer items-start gap-1.5 rounded-lg p-1.5 text-left md:w-full",
        "outline-none transition-colors duration-150 ease hover:bg-background-secondary-hover/60 focus-visible:ring-2 focus-visible:ring-border-focus-ring",
      )}
    >
      <span className="flex shrink-0 pt-0.5">
        {Icon && (
          <Icon className="size-4 text-foreground-icon-primary" aria-hidden />
        )}
      </span>
      <span className="flex min-w-0 flex-col">
        <span className="truncate text-body-regular text-text-primary">
          {hit.label}
        </span>
        <span className="truncate text-body-2-regular text-text-tertiary">
          {hit.section}
        </span>
      </span>
    </button>
  );
}

export function SearchResults({
  resultGroups,
  onSelectHit,
}: {
  resultGroups: SearchResultGroup[];
  onSelectHit: (hit: SettingsSearchHit) => void;
}) {
  return (
    <>
      {resultGroups.map((group) => (
        <div
          key={group.page}
          className="flex w-auto shrink-0 flex-row gap-1.5 pt-1 md:w-full md:flex-col md:gap-1"
        >
          <span className="hidden truncate pl-1.5 text-body-regular text-text-tertiary md:block">
            {group.title}
          </span>
          <div className="flex w-auto flex-row gap-1 md:w-full md:flex-col md:gap-0">
            {group.hits.map((hit) => (
              <SearchHitRow
                key={hit.entry.anchor}
                hit={hit}
                icon={group.icon}
                onSelect={onSelectHit}
              />
            ))}
          </div>
        </div>
      ))}
    </>
  );
}
