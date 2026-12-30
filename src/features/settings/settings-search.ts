/**
 * Page-internal settings search: the index of the rows *inside* every
 * settings page, plus the pure matcher the shell runs per keystroke.
 *
 * The rail's own search only matches nav labels (page titles: 通用 / 网络代理
 * …), so a row such as 主题 inside 通用 was unfindable — typing 主题 answered
 * 没有匹配的设置 while the row sat right there. This module is the declarative
 * half of the fix (the shell renders the hits).
 *
 * The index is *declared*, never scraped: pre-rendering every page to read its
 * DOM would fire real side effects (GeneralSection reads app settings on
 * mount, PetSection also lists pet packages, plugin pages run arbitrary
 * code). Every builtin page's
 * list lives in one file (`builtin-search.ts`, one block per page, in rail
 * order) and is registered from `sections.tsx` where the pages register, so
 * "which pages are searchable" is one glance. Every entry's `anchor` must
 * exist as a `SettingsRow anchor=` on that page — `builtin-search.test.tsx`
 * renders each page and fails in both directions of drift (a declared row that
 * never renders, a rendered row nobody indexed).
 */

/** One searchable row. `page` + `anchor` are the coordinates the shell jumps
 *  to; the label keys resolve at query time so language flips re-match
 *  without re-registering. */
export interface SettingsSearchCoordinates {
  /** Target page: the settings registry key, i.e. the `?page=` value. */
  page: string;
  /** `anchor` prop of the target row (`settings-rows.tsx`). */
  anchor: string;
  /** Control the row only exists behind — a pane tab or a collapsed card —
   *  addressed by its own anchor. The shell opens it (one click) before
   *  waiting for the row, so a hit can never land on a pane that is not
   *  shown. */
  activatorAnchor?: string;
  /** i18n key of the card heading the row sits under; shown as the result's
   *  breadcrumb line (`通用 › 桌面宠物 › 显示桌面宠物`). Omitted on a page
   *  whose card has no heading (内测功能) or when it would just repeat the
   *  page title or the row label — the page name heading above is enough. */
  sectionKey?: string;
  /** Extra query aliases that are not rendered anywhere (「pet」 for the pet
   *  rows, so an English habit still finds them). */
  keywords?: readonly string[];
}

/** Row label: an i18n key (the common case), or literal text for a row that
 *  is genuinely not translated — brand names like 「CC GUI」. */
type SettingsSearchLabel =
  | { labelKey: string; labelText?: never }
  | { labelKey?: never; labelText: string };

export type SettingsSearchEntry = SettingsSearchCoordinates & SettingsSearchLabel;

/** One row a query matched, with its labels already resolved. */
export interface SettingsSearchHit {
  entry: SettingsSearchEntry;
  /** Row label as the result shows it (placeholders stripped). */
  label: string;
  /** Card heading above the row (result breadcrumb), or null on a page
   *  without one. */
  section: string | null;
}

const entries: SettingsSearchEntry[] = [];
const anchorsByPage = new Map<string, Set<string>>();

/** Add one page's rows; called from `sections.tsx` next to that page's
 *  `settingsRegistry.register`. Re-registering the same (page, anchor) is a
 *  no-op, so HMR re-runs stay harmless (same contract as the section
 *  registry). */
export function registerSettingsSearchEntries(
  next: readonly SettingsSearchEntry[],
): void {
  for (const entry of next) {
    let anchors = anchorsByPage.get(entry.page);
    if (!anchors) {
      anchors = new Set();
      anchorsByPage.set(entry.page, anchors);
    }
    if (anchors.has(entry.anchor)) continue;
    anchors.add(entry.anchor);
    entries.push(entry);
  }
}

/** Every indexed row in declaration order (page order, then row order). */
export function settingsSearchEntries(): readonly SettingsSearchEntry[] {
  return entries;
}

/** i18next placeholders drop out with their parentheses — 「管理历史记录
 *  ({{count}})」 becomes 「管理历史记录」: a result row names the setting, not
 *  a runtime counter. */
function resultLabel(text: string): string {
  return text.replace(/[\s(（]*\{\{[^{}]*\}\}[)）]?/g, "").trim();
}

/**
 * One lazy index per mounted rail and translation snapshot. Repeated CLI
 * labels and card headings translate once. Index fields separately so a
 * substring cannot match across a label/alias boundary.
 */
export function createSettingsSearch(
  entries: readonly SettingsSearchEntry[],
  translate: (key: string) => string,
) {
  function build() {
    const labels = new Map<string, string>();
    const resolve = (key: string) => {
      if (!labels.has(key)) labels.set(key, resultLabel(translate(key)));
      return labels.get(key)!;
    };
    return entries.map((entry) => {
      const label = entry.labelText == null ? resolve(entry.labelKey) : resultLabel(entry.labelText);
      const section = entry.sectionKey ? resolve(entry.sectionKey) : null;
      const terms = [label, section ?? "", ...(entry.keywords ?? [])].map((s) => s.toLowerCase());
      return { hit: { entry, label, section }, terms };
    });
  }

  let index: ReturnType<typeof build> | undefined;
  return (query: string): SettingsSearchHit[] => {
    const needle = query.trim().toLowerCase();
    if (!needle) return [];
    index ??= build();
    const hits: SettingsSearchHit[] = [];
    for (const { hit, terms } of index) {
      if (terms.some((text) => text.includes(needle))) hits.push(hit);
    }
    return hits;
  };
}
