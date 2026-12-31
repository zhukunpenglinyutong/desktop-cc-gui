import { useEffect, useMemo, useRef, useState, type MutableRefObject, type RefObject } from "react";
import { type Virtualizer } from "@tanstack/react-virtual";
import { type TimelineRow } from "./timeline-rows";
import { type ProcessSearchTarget } from "./ProcessDisclosure";
import { registerShortcutHandler } from "@/features/shortcuts/runtime";
import {
  clearSearchHighlights,
  findTimelineMatches,
  paintSearchHighlights,
  processMatchRange,
  scrollMatchIntoView,
  searchHighlightSupported,
} from "./timeline-search";

type SearchOptions = {
  rows: TimelineRow[];
  scrollRef: RefObject<HTMLDivElement | null>;
  virtualizer: Virtualizer<HTMLDivElement, Element>;
  atBottomRef: MutableRefObject<boolean>;
  userPausedRef: MutableRefObject<boolean>;
  clearTurnSelection: () => void;
  onNavigate: () => void;
};

function useSearchState(onNavigate: () => void) {
  const [searchOpen, setSearchOpen] = useState(false);
  // A send supersedes the previous search jump. Keep counting and painting
  // matches, but don't navigate on a late page, optimistic row or delta.
  const [navigateSearch, setNavigateSearch] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [searchCursor, setSearchCursor] = useState(0);
  const [searchRevision, setSearchRevision] = useState(0);
  const [searchCaseSensitive, setSearchCaseSensitive] = useState(false);
  const [searchWholeWord, setSearchWholeWord] = useState(false);
  const [searchUseRegex, setSearchUseRegex] = useState(false);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const navigateToMatch = () => {
    onNavigate();
    setNavigateSearch(true);
    setSearchRevision((value) => value + 1);
  };
  const resetSearchCursor = () => {
    setSearchCursor(0);
    navigateToMatch();
  };
  const handleSearchQuery = (value: string) => {
    setSearchQuery(value);
    resetSearchCursor();
  };
  const handleSearchCaseSensitive = (value: boolean) => {
    setSearchCaseSensitive(value);
    resetSearchCursor();
  };
  const handleSearchWholeWord = (value: boolean) => {
    setSearchWholeWord(value);
    resetSearchCursor();
  };
  const handleSearchRegex = (value: boolean) => {
    setSearchUseRegex(value);
    resetSearchCursor();
  };
  return {
    searchOpen, setSearchOpen, navigateSearch, setNavigateSearch, searchInputRef,
    searchQuery, handleSearchQuery, searchCaseSensitive, handleSearchCaseSensitive,
    searchWholeWord, handleSearchWholeWord, searchUseRegex, handleSearchRegex,
    searchCursor, setSearchCursor, searchRevision, navigateToMatch,
  };
}

type SearchState = ReturnType<typeof useSearchState>;

function useSearchShortcut(
  { scrollRef, onNavigate }: SearchOptions,
  { searchOpen, setSearchOpen, setNavigateSearch, searchInputRef }: SearchState,
) {
  // 快捷键是开关：再按一次关闭（而不是浏览器式的重新聚焦）。Ref written
  // in an effect so render stays pure; the shortcut only fires post-commit.
  const searchOpenRef = useRef(false);
  useEffect(() => {
    searchOpenRef.current = searchOpen;
  }, [searchOpen]);
  useEffect(() => {
    let focusFrame = 0;
    const unregister = registerShortcutHandler("chatSearch", () => {
      // 对话面可能只是保活挂载（文件/浏览器等中心面在视）。不可见时让位，
      // 否则 ⌘F 会在看不到的对话里开关搜索（Markdown 预览的搜索同时点亮）。
      const el = scrollRef.current;
      if (!el || el.closest('[data-file-focus="editor"]') || getComputedStyle(el).visibility === "hidden") return;
      if (focusFrame) {
        cancelAnimationFrame(focusFrame);
        focusFrame = 0;
      }
      if (searchOpenRef.current) {
        setSearchOpen(false);
        return;
      }
      onNavigate();
      setNavigateSearch(true);
      setSearchOpen(true);
      focusFrame = requestAnimationFrame(() => {
        focusFrame = 0;
        searchInputRef.current?.focus();
        searchInputRef.current?.select();
      });
    });
    return () => {
      if (focusFrame) cancelAnimationFrame(focusFrame);
      unregister();
    };
  }, [scrollRef, onNavigate, searchInputRef, setNavigateSearch, setSearchOpen]);
}

function useSearchMatches(rows: TimelineRow[], {
  searchOpen, searchQuery, searchCaseSensitive, searchWholeWord, searchUseRegex,
  searchCursor, navigateSearch, searchRevision,
}: SearchState) {
  const searchMatches = useMemo(
    () =>
      searchOpen
        ? findTimelineMatches(rows, searchQuery, {
            caseSensitive: searchCaseSensitive,
            wholeWord: searchWholeWord,
            regexp: searchUseRegex,
          })
        : [],
    [searchOpen, rows, searchQuery, searchCaseSensitive, searchWholeWord, searchUseRegex],
  );
  // 流式追加可能让命中总数变化；光标只钳位不重置，保留用户的浏览位置。
  const safeCursor =
    searchMatches.length > 0
      ? Math.min(searchCursor, searchMatches.length - 1)
      : 0;
  const currentSearchRow =
    searchMatches.length > 0 ? searchMatches[safeCursor].rowIndex : null;
  // 当前命中是所在行内的第几处：同一行有多个命中时，行号不变，必须靠它
  // 找到要滚动到的那个 Range。行内总数用来核对 DOM 上画出的命中是否一一
  // 对应（见 paintSearchHighlights）。
  const { occurrence: currentRowOccurrence, total: currentRowTotal } = useMemo(() => {
    if (currentSearchRow === null) return { occurrence: 0, total: 0 };
    const first = searchMatches.findIndex((match) => match.rowIndex === currentSearchRow);
    if (first < 0) return { occurrence: 0, total: 0 };
    let end = first;
    while (end < searchMatches.length && searchMatches[end].rowIndex === currentSearchRow) end++;
    return { occurrence: safeCursor - first, total: end - first };
  }, [currentSearchRow, searchMatches, safeCursor]);
  const processMatch = useMemo(() => {
    if (currentSearchRow === null) return undefined;
    const row = rows[currentSearchRow];
    const match = searchMatches[safeCursor];
    if (row.kind === "curtain" && row.summary) {
      return { first: 0, last: 0, start: match.start, end: match.end, occurrence: currentRowOccurrence };
    }
    if (row.kind !== "process") return undefined;
    const range = processMatchRange(row.items, match);
    if (!range) return undefined;
    const itemStart = match.start - range.start;
    let occurrence = 0;
    for (let i = safeCursor - 1; i >= safeCursor - currentRowOccurrence && searchMatches[i].start >= itemStart; i--) {
      occurrence++;
    }
    return { ...range, occurrence };
  }, [currentSearchRow, currentRowOccurrence, rows, safeCursor, searchMatches]);
  const currentSearchItem = processMatch?.first;
  const processSearchTarget = useMemo<ProcessSearchTarget | undefined>(
    () => !navigateSearch || currentSearchItem === undefined ? undefined : {
      itemIndex: currentSearchItem,
      requestKey: JSON.stringify([currentSearchRow, currentSearchItem, searchQuery, safeCursor, searchRevision]),
    },
    [navigateSearch, currentSearchRow, currentSearchItem, searchQuery, safeCursor, searchRevision],
  );
  // A growing regexp match may reach another thought. Keep navigation stable
  // on ordinary text deltas, even when the in-item offsets change.
  const lastItemIndex = processMatch?.last;
  const processRangeTarget = useMemo(() => {
    if (!processSearchTarget || lastItemIndex === processSearchTarget.itemIndex) return processSearchTarget;
    return {
      ...processSearchTarget,
      lastItemIndex,
      requestKey: `${processSearchTarget.requestKey}:${lastItemIndex}`,
    };
  }, [processSearchTarget, lastItemIndex]);
  return {
    searchMatches, safeCursor, currentSearchRow, currentRowOccurrence, currentRowTotal,
    processMatch, processSearchTarget, processRangeTarget,
  };
}

type SearchPosition = ReturnType<typeof useSearchMatches>;

function useSearchHighlights(
  scrollRef: SearchOptions["scrollRef"],
  { searchOpen, navigateSearch, searchQuery, searchRevision, searchCaseSensitive, searchWholeWord, searchUseRegex }: SearchState,
  { currentSearchRow, currentRowOccurrence, currentRowTotal, processMatch, safeCursor }: SearchPosition,
) {
  // 命中底色：虚拟列表挂载/卸载与流式增改都会触发重绘；rAF 合帧。
  // 仅在“跳到另一处命中”时滚动一次：流式重绘不能反复把视口拽回命中。
  const lastScrolledSearchKeyRef = useRef<string | null>(null);
  useEffect(() => {
    const el = scrollRef.current;
    if (!searchOpen || !el || !searchHighlightSupported()) {
      lastScrolledSearchKeyRef.current = null;
      return;
    }
    // searchRevision bumps on every query change and next/prev, so returning
    // to an earlier match (or stepping a single match) scrolls again.
    const searchKey = [
      searchRevision,
      searchQuery,
      safeCursor,
      searchCaseSensitive,
      searchWholeWord,
      searchUseRegex,
    ].join("\u0000");
    let raf = 0;
    const paint = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        const active = paintSearchHighlights(
          el,
          searchQuery,
          currentSearchRow,
          {
            caseSensitive: searchCaseSensitive,
            wholeWord: searchWholeWord,
            regexp: searchUseRegex,
          },
          currentRowOccurrence,
          currentRowTotal,
          processMatch,
        );
        // 行刚被虚拟器挂载时 Range 还不存在；MutationObserver 会再画一次。
        if (navigateSearch && lastScrolledSearchKeyRef.current !== searchKey) {
          if (active) {
            lastScrolledSearchKeyRef.current = searchKey;
            scrollMatchIntoView(el, active);
          } else if (
            currentSearchRow !== null &&
            el.querySelector(`[data-index="${currentSearchRow}"]`)
          ) {
            // 行已挂载却定位不到具体词（DOM 与数据计数对不上）：这一跳只按行
            // 定位，也记为已处理，之后流式重绘让计数对上时不再晚到地抢视口。
            lastScrolledSearchKeyRef.current = searchKey;
          }
        }
      });
    };
    paint();
    const observer = new MutationObserver(paint);
    observer.observe(el, {
      childList: true,
      subtree: true,
      characterData: true,
    });
    return () => {
      cancelAnimationFrame(raf);
      observer.disconnect();
      clearSearchHighlights();
    };
  }, [
    searchOpen,
    navigateSearch,
    searchQuery,
    currentSearchRow,
    currentRowOccurrence,
    currentRowTotal,
    processMatch,
    safeCursor,
    searchRevision,
    searchCaseSensitive,
    searchWholeWord,
    searchUseRegex,
    scrollRef,
  ]);
}

function useSearchNavigation(
  { atBottomRef, userPausedRef, virtualizer, clearTurnSelection }: SearchOptions,
  { navigateSearch, setNavigateSearch, searchRevision }: SearchState,
  { currentSearchRow, processSearchTarget }: SearchPosition,
) {
  // 搜索跳转即用户阅读意图：暂停尾部跟随，流式追加不再把视口拽回底部
  // （回到底部按钮/向下滚到底会恢复跟随）。
  useEffect(() => {
    if (!navigateSearch) return;
    // A query with no results must not turn a later stream or remote
    // message into a navigation command. Next/previous re-arms it.
    if (currentSearchRow == null) {
      setNavigateSearch(false);
      return;
    }
    clearTurnSelection();
    userPausedRef.current = true;
    atBottomRef.current = false;
    virtualizer.scrollToIndex(currentSearchRow, { align: "auto" });
  }, [navigateSearch, setNavigateSearch, searchRevision, currentSearchRow, processSearchTarget, virtualizer, userPausedRef, atBottomRef, clearTurnSelection]);
}

/** 对话内搜索（⌘F / Ctrl+F）：匹配走数据层（全量行，含未挂载的），
 * 高亮走 DOM（Custom Highlight API，仅已挂载行），互不改渲染管线。 */
export function useTimelineSearch(options: SearchOptions) {
  const { scrollRef, rows, onNavigate } = options;
  const state = useSearchState(onNavigate);
  const {
    searchOpen, setSearchOpen, setNavigateSearch, searchInputRef, navigateToMatch, setSearchCursor,
    searchQuery, handleSearchQuery, searchCaseSensitive, handleSearchCaseSensitive,
    searchWholeWord, handleSearchWholeWord, searchUseRegex, handleSearchRegex,
  } = state;
  useSearchShortcut(options, state);
  const position = useSearchMatches(rows, state);
  const { safeCursor, searchMatches, currentSearchRow, processRangeTarget } = position;
  const gotoNextMatch = () => {
    navigateToMatch();
    if (searchMatches.length > 0)
      setSearchCursor((safeCursor + 1) % searchMatches.length);
  };
  const gotoPrevMatch = () => {
    navigateToMatch();
    if (searchMatches.length > 0)
      setSearchCursor(
        (safeCursor - 1 + searchMatches.length) % searchMatches.length,
      );
  };
  useSearchNavigation(options, state, position);
  useSearchHighlights(scrollRef, state, position);

  // Esc 关闭不能依赖焦点：点过时间线/按钮后焦点可能已经离开查找框。只在
  // 对话面可见时监听，并让已经处理过 Esc 的弹层（defaultPrevented）优先。
  useEffect(() => {
    if (!searchOpen) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing) return;
      const el = scrollRef.current;
      if (!el || getComputedStyle(el).visibility === "hidden") return;
      setSearchOpen(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [searchOpen, scrollRef, setSearchOpen]);
  return {
    setNavigateSearch,
    currentSearchRow,
    processSearchTarget: processRangeTarget,
    panel: searchOpen ? {
      inputRef: searchInputRef,
      query: searchQuery,
      onQueryChange: handleSearchQuery,
      caseSensitive: searchCaseSensitive,
      onCaseSensitiveChange: handleSearchCaseSensitive,
      wholeWord: searchWholeWord,
      onWholeWordChange: handleSearchWholeWord,
      useRegex: searchUseRegex,
      onUseRegexChange: handleSearchRegex,
      current: searchMatches.length > 0 ? safeCursor + 1 : 0,
      total: searchMatches.length,
      onPrev: gotoPrevMatch,
      onNext: gotoNextMatch,
      onClose: () => setSearchOpen(false),
    } : null,
  };
}
