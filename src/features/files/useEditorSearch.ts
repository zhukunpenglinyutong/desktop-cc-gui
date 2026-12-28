import { useCallback, useEffect, useMemo, useRef, useState, type RefObject } from "react";
import { EditorSelection } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";
import type { EditorSearchDirection, EditorSearchFocusRequest } from "./EditorSearchPanel";
import { IS_MAC } from "@/lib/platform";
import { closeSearchPanel, openSearchPanel } from "@codemirror/search";
import {
  clearEditorSearchQuery,
  createEditorSearchExtensions,
  type EditorSearchKeymapActions,
} from "./editor-search";

function useSearchKeymap(
  openEditorSearch: (view: EditorView, replace: boolean) => void,
  closeEditorSearch: () => boolean,
  readOnlyRef: RefObject<boolean>,
  editorSearchOpenRef: RefObject<boolean>,
  editorSearchNavigateRef: RefObject<((direction: EditorSearchDirection) => void) | null>,
) {
  // F3 / Mod-G: step through the card (keeps its counter current), or open it
  // when it is closed.
  const stepEditorSearch = useCallback(
    (view: EditorView, direction: EditorSearchDirection) => {
      if (!editorSearchOpenRef.current) {
        openEditorSearch(view, false);
        return true;
      }
      editorSearchNavigateRef.current?.(direction);
      return true;
    },
    [openEditorSearch],
  );

  // Stable source for the CodeMirror keymap, which is built once but must
  // always call the latest callbacks.
  const searchActionsRef = useRef<EditorSearchKeymapActions>({
    openFind: (view) => {
      openEditorSearch(view, false);
      return true;
    },
    openReplace: (view) => {
      // Consume the shortcut in read-only files without offering mutation.
      if (readOnlyRef.current) return true;
      openEditorSearch(view, true);
      return true;
    },
    findNext: (view) => stepEditorSearch(view, "next"),
    findPrevious: (view) => stepEditorSearch(view, "prev"),
    close: () => closeEditorSearch(),
  });
  return useMemo(
    () => createEditorSearchExtensions(searchActionsRef, IS_MAC),
    [],
  );
}

export function useEditorSearch(editorRef: RefObject<EditorView | null>, readOnly: boolean) {
  const [editorSearchOpen, setEditorSearchOpen] = useState(false);
  const [editorSearchReplace, setEditorSearchReplace] = useState(false);
  const [editorSearchFocus, setEditorSearchFocus] = useState<EditorSearchFocusRequest>({
    target: "find",
    token: 0,
  });
  const editorSearchOpenRef = useRef(false);
  const editorSearchNavigateRef = useRef<((direction: EditorSearchDirection) => void) | null>(null);
  const readOnlyRef = useRef(readOnly);
  useEffect(() => {
    readOnlyRef.current = readOnly;
  });

  const openEditorSearch = useCallback((view: EditorView, replace: boolean) => {
    if (replace && readOnlyRef.current) return;
    // Opening the CodeMirror panel state also enables cm-searchMatch
    // highlighting; the panel element itself is the hidden span.
    openSearchPanel(view);
    editorSearchOpenRef.current = true;
    setEditorSearchOpen(true);
    setEditorSearchReplace(replace);
    setEditorSearchFocus((current) => ({
      target: replace ? "replace" : "find",
      token: current.token + 1,
    }));
  }, []);

  const closeEditorSearchInternal = useCallback((focusEditor: boolean) => {
    if (!editorSearchOpenRef.current) return false;
    editorSearchOpenRef.current = false;
    setEditorSearchOpen(false);
    setEditorSearchReplace(false);
    const view = editorRef.current;
    if (view?.dom.isConnected) {
      closeSearchPanel(view);
      // Clear the query and collapse a single selection to its head like dbx
      // does, so the match highlight does not outlive the dismissed search.
      // Cursors from "select all matches" are kept: closing the card first
      // and then typing is how they get edited.
      clearEditorSearchQuery(view);
      const { selection } = view.state;
      if (selection.ranges.length === 1) {
        view.dispatch({ selection: EditorSelection.single(selection.main.head) });
      }
      // Switching tabs must not pull focus into the now-hidden editor.
      if (focusEditor) view.focus();
    }
    return true;
  }, [editorRef]);
  const closeEditorSearch = useCallback(
    () => closeEditorSearchInternal(true),
    [closeEditorSearchInternal],
  );
  const dismissEditorSearch = useCallback(
    () => closeEditorSearchInternal(false),
    [closeEditorSearchInternal],
  );

  const searchExtensions = useSearchKeymap(
    openEditorSearch,
    closeEditorSearch,
    readOnlyRef,
    editorSearchOpenRef,
    editorSearchNavigateRef,
  );

  return {
    searchExtensions,
    closeEditorSearch,
    dismissEditorSearch,
    panelProps: {
      open: editorSearchOpen,
      showReplace: editorSearchReplace,
      focusRequest: editorSearchFocus,
      onShowReplaceChange: setEditorSearchReplace,
      onClose: closeEditorSearch,
      navigateRef: editorSearchNavigateRef,
    },
  };
}
