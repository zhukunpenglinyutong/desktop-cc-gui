import { useCallback, useEffect, useRef, useState } from "react";
import type { EditorSearchDirection, EditorSearchPanelProps } from "./EditorSearchPanel";
import { EditorSelection } from "@codemirror/state";
import { findNext, findPrevious, replaceAll, replaceNext } from "@codemirror/search";
import {
  EDITOR_SEARCH_MATCH_LIMIT,
  EMPTY_EDITOR_SEARCH_MATCH_INFO,
  collectEditorSearchMatches,
  createEditorSearchQuery,
  dispatchEditorSearchQuery,
  editorSearchMatchInfo,
  selectEditorSearchMatchFromCursor,
  type EditorSearchMatchInfo,
  type EditorSearchQueryOptions,
} from "./editor-search";

/** Typing debounce before the query is written to CodeMirror and the first
 *  match is selected. */
const SEARCH_DEBOUNCE_MS = 120;
/** Edits elsewhere in the document only refresh the match counter. */
const DOCUMENT_SEARCH_DEBOUNCE_MS = 400;
/** Ignore very long selections when seeding the find field. */
const SEED_SELECTION_MAX_CHARS = 200;

function requestIdle(callback: () => void): number {
  if (typeof window !== "undefined" && typeof window.requestIdleCallback === "function") {
    return window.requestIdleCallback(callback, { timeout: 500 });
  }
  return window.setTimeout(callback, 0);
}

function cancelIdle(handle: number) {
  if (typeof window !== "undefined" && typeof window.cancelIdleCallback === "function") {
    window.cancelIdleCallback(handle);
  } else {
    window.clearTimeout(handle);
  }
}


export function useSearchFields({ view, open }: EditorSearchPanelProps) {
  const [searchText, setSearchText] = useState("");
  const [replaceText, setReplaceText] = useState("");
  const [caseSensitive, setCaseSensitive] = useState(false);
  const [wholeWord, setWholeWord] = useState(false);
  const [useRegex, setUseRegex] = useState(false);
  // Bumped after IME composition so the debounced search runs even when no
  // further input event follows compositionend.
  const [searchNonce, setSearchNonce] = useState(0);
  const composingRef = useRef(false);

  const queryOptions = useCallback(
    (): EditorSearchQueryOptions => ({
      search: searchText,
      replace: replaceText,
      caseSensitive,
      regexp: useRegex,
      wholeWord,
    }),
    [searchText, replaceText, caseSensitive, useRegex, wholeWord],
  );

  const handleReplaceTextChange = (value: string) => {
    setReplaceText(value);
    if (!view || !open) return;
    dispatchEditorSearchQuery(view, { ...queryOptions(), replace: value });
  };

  return {
    searchText, setSearchText,
    replaceText, handleReplaceTextChange,
    caseSensitive, setCaseSensitive,
    wholeWord, setWholeWord,
    useRegex, setUseRegex,
    searchNonce, setSearchNonce, composingRef,
    queryOptions,
  };
}

type SearchFields = ReturnType<typeof useSearchFields>;

function useMatchTimer() {
  const timerRef = useRef<number | null>(null);
  const idleRef = useRef<number | null>(null);

  const clearTimers = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    if (idleRef.current !== null) {
      cancelIdle(idleRef.current);
      idleRef.current = null;
    }
  }, []);

  const schedule = useCallback((delay: number, update: () => void) => {
    clearTimers();
    timerRef.current = window.setTimeout(() => {
      timerRef.current = null;
      idleRef.current = requestIdle(() => {
        idleRef.current = null;
        update();
      });
    }, delay);
  }, [clearTimers]);

  useEffect(() => clearTimers, [clearTimers]);
  return { schedule, clearTimers };
}

export function useEditorSearchMatches(
  { open, view, documentText }: EditorSearchPanelProps,
  fields: SearchFields,
) {
  const { searchText, caseSensitive, useRegex, wholeWord, searchNonce, composingRef, queryOptions } = fields;
  const { schedule, clearTimers } = useMatchTimer();
  const [matchInfo, setMatchInfo] = useState<EditorSearchMatchInfo>(
    EMPTY_EDITOR_SEARCH_MATCH_INFO,
  );
  const [selectionLimited, setSelectionLimited] = useState(false);

  // Declared before the query effect: when both the document and the query
  // change, the query effect runs last and wins (auto-select + shorter delay).
  useEffect(() => {
    if (!open || !view) return;
    const options = queryOptions();
    if (!options.search) return;
    const query = createEditorSearchQuery(options);
    if (!query.valid) return;
    schedule(DOCUMENT_SEARCH_DEBOUNCE_MS, () => {
      setMatchInfo(editorSearchMatchInfo(view.state, query));
    });
    // `queryOptions` is intentionally omitted: it is read from the render in
    // which the document changed, and including it would re-run on typing.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [documentText, open, view, schedule]);

  useEffect(() => {
    if (!open || !view || composingRef.current) return;
    const query = dispatchEditorSearchQuery(view, queryOptions());
    setSelectionLimited(false);
    if (!searchText) {
      clearTimers();
      setMatchInfo(EMPTY_EDITOR_SEARCH_MATCH_INFO);
      return;
    }
    schedule(SEARCH_DEBOUNCE_MS, () => {
      selectEditorSearchMatchFromCursor(view, query);
      setMatchInfo(editorSearchMatchInfo(view.state, query));
    });
    // `replaceText` is intentionally omitted: editing the replacement must
    // not move the selection to the next match.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, view, searchText, caseSensitive, useRegex, wholeWord, searchNonce, schedule, clearTimers, composingRef]);

  return { matchInfo, setMatchInfo, selectionLimited, setSelectionLimited, clearTimers };
}

type Matches = ReturnType<typeof useEditorSearchMatches>;

export function useSearchInputFocus(
  { open, view, focusRequest }: EditorSearchPanelProps,
  { searchText, setSearchText }: SearchFields,
  { setMatchInfo, setSelectionLimited, clearTimers }: Matches,
) {
  const findInputRef = useRef<HTMLInputElement | null>(null);
  const replaceInputRef = useRef<HTMLInputElement | null>(null);
  const wasOpenRef = useRef(false);
  // Seeding the query from a selection updates `searchText` after the open
  // render; select the value once it is actually in the input.
  const pendingSeedRef = useRef<string | null>(null);
  const focusTargetRef = useRef<"find" | "replace">("find");

  useEffect(() => {
    if (open === wasOpenRef.current) return;
    wasOpenRef.current = open;
    if (!open) {
      clearTimers();
      setMatchInfo(EMPTY_EDITOR_SEARCH_MATCH_INFO);
      setSelectionLimited(false);
      return;
    }
    setSelectionLimited(false);
    if (!view) return;
    const selection = view.state.selection.main;
    if (selection.empty) return;
    const selected = view.state.sliceDoc(selection.from, selection.to);
    if (
      selected !== searchText &&
      selected &&
      !selected.includes("\n") &&
      selected.length <= SEED_SELECTION_MAX_CHARS
    ) {
      pendingSeedRef.current = selected;
      setSearchText(selected);
    }
    // `searchText` is read only on the open transition; adding it to the deps
    // would re-seed while the user is typing.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, view, clearTimers]);

  // Runs after the seeded value is rendered. It deliberately does not depend
  // on `open`: on the open commit the input still holds the old text, so
  // selecting there would leave the stale value highlighted. The effect may
  // also run in the same commit as the seed (mount with `open` already true),
  // so wait until the rendered value actually matches the pending seed.
  useEffect(() => {
    const pending = pendingSeedRef.current;
    if (!open || pending === null || searchText !== pending) return;
    pendingSeedRef.current = null;
    const input =
      focusTargetRef.current === "replace" ? replaceInputRef.current : findInputRef.current;
    input?.focus();
    input?.select();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [searchText]);

  useEffect(() => {
    if (!open) return;
    focusTargetRef.current = focusRequest.target;
    const input = focusRequest.target === "replace" ? replaceInputRef.current : findInputRef.current;
    input?.focus();
    input?.select();
  }, [open, focusRequest.token, focusRequest.target]);

  const frame = useRef<number | null>(null);
  const cancelFocus = useCallback(() => {
    if (frame.current !== null) cancelAnimationFrame(frame.current);
    frame.current = null;
  }, []);
  useEffect(() => cancelFocus, [open, cancelFocus]);

  function focusReplace() {
    cancelFocus();
    frame.current = requestAnimationFrame(() => {
      frame.current = null;
      replaceInputRef.current?.focus();
      replaceInputRef.current?.select();
    });
  }
  return { findInputRef, replaceInputRef, focusReplace };
}

export function useSearchCommands(
  { view, readOnly, navigateRef }: EditorSearchPanelProps,
  { queryOptions }: SearchFields,
  { setMatchInfo, setSelectionLimited }: Matches,
) {
  const goToMatch = (direction: EditorSearchDirection) => {
    if (!view) return;
    const query = createEditorSearchQuery(queryOptions());
    if (!query.valid) return;
    const moved = direction === "next" ? findNext(view) : findPrevious(view);
    if (moved) setMatchInfo(editorSearchMatchInfo(view.state, query));
  };
  // Assigned after every commit so the editor keymap always steps with the
  // query currently in the field.
  useEffect(() => {
    if (!navigateRef) return;
    navigateRef.current = goToMatch;
    return () => {
      navigateRef.current = null;
    };
  });

  const replaceCurrent = () => {
    if (!view || readOnly) return;
    const query = createEditorSearchQuery(queryOptions());
    if (!query.valid) return;
    replaceNext(view);
    setMatchInfo(editorSearchMatchInfo(view.state, query));
  };

  const replaceEvery = () => {
    if (!view || readOnly) return;
    const query = createEditorSearchQuery(queryOptions());
    if (!query.valid) return;
    replaceAll(view);
    setMatchInfo(editorSearchMatchInfo(view.state, query));
  };

  const selectAllMatches = () => {
    if (!view) return;
    const query = createEditorSearchQuery(queryOptions());
    if (!query.valid) return;
    const matches = collectEditorSearchMatches(
      view.state,
      query,
      EDITOR_SEARCH_MATCH_LIMIT + 1,
    );
    if (matches.length === 0) return;
    const limited = matches.length > EDITOR_SEARCH_MATCH_LIMIT;
    const selected = limited ? matches.slice(0, EDITOR_SEARCH_MATCH_LIMIT) : matches;
    view.dispatch({
      selection: EditorSelection.create(
        selected.map((match) => EditorSelection.range(match.from, match.to)),
      ),
      scrollIntoView: true,
    });
    setSelectionLimited(limited);
    setMatchInfo(editorSearchMatchInfo(view.state, query));
    view.focus();
  };

  return { goToMatch, replaceCurrent, replaceEvery, selectAllMatches };
}
