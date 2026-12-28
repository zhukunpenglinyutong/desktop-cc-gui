import type { KeyboardEvent as ReactKeyboardEvent, MutableRefObject } from "react";
import { useTranslation } from "react-i18next";
import type { EditorView } from "@codemirror/view";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import ChevronUp from "lucide-react/dist/esm/icons/chevron-up";
import TextSelect from "lucide-react/dist/esm/icons/text-select";
import X from "lucide-react/dist/esm/icons/x";
import { Button } from "@/components/base/buttons/button";
import { Collapsible } from "@/components/application/collapsible/collapsible";
import { cx } from "@/utils/cx";
import {
  FIND_FIELD_CLASS,
  FIND_ICON_BUTTON_CLASS,
  FIND_INPUT_CLASS,
  FIND_PANEL_ANIMATION_CLASS,
  FIND_PANEL_CARD_CLASS,
  findToggleClass,
  keepFindInputFocus,
} from "@/components/base/find-panel/find-panel-ui";
import { EDITOR_SEARCH_MATCH_LIMIT } from "./editor-search";
import {
  useEditorSearchMatches,
  useSearchCommands,
  useSearchFields,
  useSearchInputFocus,
} from "./useEditorSearchMatches";

export type EditorSearchDirection = "next" | "prev";

export interface EditorSearchFocusRequest {
  target: "find" | "replace";
  /** Bumped on every open request so focusing the already-open panel works. */
  token: number;
}

export interface EditorSearchPanelProps {
  view: EditorView | null;
  open: boolean;
  showReplace: boolean;
  readOnly: boolean;
  isMac: boolean;
  focusRequest: EditorSearchFocusRequest;
  /** Current editor text; a change refreshes the match counter while open. */
  documentText: string;
  onShowReplaceChange: (show: boolean) => void;
  onClose: () => void;
  /** Filled with this panel's match stepping so editor-side F3 / Mod-G move
   *  through the same query and keep the counter current. */
  navigateRef?: MutableRefObject<((direction: EditorSearchDirection) => void) | null>;
}

type SearchFields = ReturnType<typeof useSearchFields>;
type SearchCommands = ReturnType<typeof useSearchCommands>;
type SearchFocus = ReturnType<typeof useSearchInputFocus>;
type Matches = ReturnType<typeof useEditorSearchMatches>;

function panelKeys(
  { onClose, isMac, readOnly, onShowReplaceChange }: EditorSearchPanelProps,
  { goToMatch, replaceCurrent }: SearchCommands,
  { findInputRef, focusReplace }: SearchFocus,
) {
  const handleSearchKeyDown = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      goToMatch(event.shiftKey ? "prev" : "next");
      return;
    }
    const key = event.key.toLowerCase();
    // The editor keymap cannot see keys typed in this input; keep the replace
    // shortcut working while the find field owns focus. On macOS Option turns
    // F into "ƒ" (WKWebView reports key "ƒ", keyCode 70), so fall back to the
    // key code like CodeMirror's own keymap does.
    const replaceShortcut = isMac
      ? event.metaKey && event.altKey && !event.shiftKey && (key === "f" || event.keyCode === 70)
      : event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey && key === "h";
    if (replaceShortcut) {
      event.preventDefault();
      if (readOnly) return;
      onShowReplaceChange(true);
      focusReplace();
      return;
    }
    // Cmd/Ctrl+F is already handled by the editor keymap when the editor has
    // focus; with focus in this field it should just reselect the query.
    if (key === "f" && (event.metaKey || event.ctrlKey) && !event.altKey) {
      event.preventDefault();
      findInputRef.current?.select();
    }
  };

  const handleReplaceKeyDown = (event: ReactKeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
    } else if (event.key === "Enter") {
      event.preventDefault();
      replaceCurrent();
    }
  };

  const handlePanelKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose();
      return;
    }
    // F3 / Mod-G step through matches from anywhere in the card, like the
    // same keys in the editor.
    const mod = isMac ? event.metaKey : event.ctrlKey;
    const stepKey =
      event.key === "F3" || (mod && !event.altKey && event.key.toLowerCase() === "g");
    if (!stepKey) return;
    event.preventDefault();
    goToMatch(event.shiftKey ? "prev" : "next");
  };

  return { handleSearchKeyDown, handleReplaceKeyDown, handlePanelKeyDown };
}

type PanelKeys = ReturnType<typeof panelKeys>;

function ReplaceToggle({ showReplace, onShowReplaceChange }: EditorSearchPanelProps) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      className={FIND_ICON_BUTTON_CLASS}
      onClick={() => onShowReplaceChange(!showReplace)}
      onMouseDown={keepFindInputFocus}
      aria-expanded={showReplace}
      aria-label={t(
        showReplace
          ? "files.editorSearch.collapseReplace"
          : "files.editorSearch.expandReplace",
      )}
      title={t(
        showReplace
          ? "files.editorSearch.collapseReplace"
          : "files.editorSearch.expandReplace",
      )}
    >
      <ChevronRight
        className={cx(
          "size-3.5 transition-transform duration-150 motion-reduce:transition-none",
          showReplace && "rotate-90",
        )}
        aria-hidden
      />
    </button>
  );
}

function FindField({ fields, focus, keys }: {
  fields: SearchFields;
  focus: SearchFocus;
  keys: PanelKeys;
}) {
  const { t } = useTranslation();
  const {
    searchText, setSearchText, composingRef, setSearchNonce,
    caseSensitive, setCaseSensitive, wholeWord, setWholeWord, useRegex, setUseRegex,
  } = fields;
  const { findInputRef } = focus;
  const { handleSearchKeyDown } = keys;
  return (
    <div className={FIND_FIELD_CLASS}>
      <input
        ref={findInputRef}
        value={searchText}
        onChange={(event) => setSearchText(event.target.value)}
        onKeyDown={handleSearchKeyDown}
        onCompositionStart={() => {
          composingRef.current = true;
        }}
        onCompositionEnd={() => {
          composingRef.current = false;
          setSearchNonce((value) => value + 1);
        }}
        autoCapitalize="off"
        autoCorrect="off"
        spellCheck={false}
        placeholder={t("files.editorSearch.find")}
        aria-label={t("files.editorSearch.find")}
        className={FIND_INPUT_CLASS}
      />
      <button
        type="button"
        className={findToggleClass(caseSensitive)}
        onClick={() => setCaseSensitive((value) => !value)}
        onMouseDown={keepFindInputFocus}
        aria-pressed={caseSensitive}
        aria-label={t("files.editorSearch.caseSensitive")}
        title={t("files.editorSearch.caseSensitive")}
      >
        Aa
      </button>
      <button
        type="button"
        className={findToggleClass(wholeWord)}
        onClick={() => setWholeWord((value) => !value)}
        onMouseDown={keepFindInputFocus}
        aria-pressed={wholeWord}
        aria-label={t("files.editorSearch.wholeWord")}
        title={t("files.editorSearch.wholeWord")}
      >
        W
      </button>
      <button
        type="button"
        className={cx(findToggleClass(useRegex), "mr-1 font-mono")}
        onClick={() => setUseRegex((value) => !value)}
        onMouseDown={keepFindInputFocus}
        aria-pressed={useRegex}
        aria-label={t("files.editorSearch.regex")}
        title={t("files.editorSearch.regex")}
      >
        .*
      </button>
    </div>
  );
}

function MatchNavigation({ matches, commands, hasQuery, onClose }: {
  matches: Matches;
  commands: SearchCommands;
  hasQuery: boolean;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const { matchInfo, selectionLimited } = matches;
  const { selectAllMatches, goToMatch } = commands;
  const noMatches = hasQuery && matchInfo.total === 0;
  const statusText = selectionLimited
    ? t("files.editorSearch.selectionLimitSummary", { limit: EDITOR_SEARCH_MATCH_LIMIT })
    : hasQuery && matchInfo.total > 0
      ? `${matchInfo.index}/${matchInfo.total}${matchInfo.truncated ? "+" : ""}`
      : t("files.editorSearch.noResults");

  return (
    <>
      <span
        role="status"
        aria-live="polite"
        className={cx(
          "min-w-[3.4rem] shrink-0 text-center text-caption-1-regular",
          noMatches ? "text-text-error-primary" : "text-text-tertiary",
        )}
      >
        {statusText}
      </span>
      <button
        type="button"
        className={FIND_ICON_BUTTON_CLASS}
        onClick={selectAllMatches}
        onMouseDown={keepFindInputFocus}
        disabled={!hasQuery || matchInfo.total === 0}
        aria-label={t("files.editorSearch.selectAllMatches")}
        title={t("files.editorSearch.selectAllMatches")}
      >
        <TextSelect className="size-3.5" aria-hidden />
      </button>
      <button
        type="button"
        className={FIND_ICON_BUTTON_CLASS}
        onClick={() => goToMatch("prev")}
        onMouseDown={keepFindInputFocus}
        disabled={!hasQuery || matchInfo.total === 0}
        aria-label={t("files.editorSearch.previousMatch")}
        title={t("files.editorSearch.previousMatch")}
      >
        <ChevronUp className="size-3.5" aria-hidden />
      </button>
      <button
        type="button"
        className={FIND_ICON_BUTTON_CLASS}
        onClick={() => goToMatch("next")}
        onMouseDown={keepFindInputFocus}
        disabled={!hasQuery || matchInfo.total === 0}
        aria-label={t("files.editorSearch.nextMatch")}
        title={t("files.editorSearch.nextMatch")}
      >
        <ChevronDown className="size-3.5" aria-hidden />
      </button>
      <button
        type="button"
        className={FIND_ICON_BUTTON_CLASS}
        onClick={onClose}
        onMouseDown={keepFindInputFocus}
        aria-label={t("files.editorSearch.close")}
        title={t("files.editorSearch.close")}
      >
        <X className="size-3.5" aria-hidden />
      </button>
    </>
  );
}

function ReplacementRow({ fields, focus, keys, commands, showReplace, readOnly, canReplace }: {
  fields: SearchFields;
  focus: SearchFocus;
  keys: PanelKeys;
  commands: SearchCommands;
  showReplace: boolean;
  readOnly: boolean;
  canReplace: boolean;
}) {
  const { t } = useTranslation();
  const { replaceText, handleReplaceTextChange, composingRef } = fields;
  const { replaceInputRef } = focus;
  const { handleReplaceKeyDown } = keys;
  const { replaceCurrent, replaceEvery } = commands;
  return (
    <Collapsible open={showReplace && !readOnly} seconds={0.15}>
      <div className="flex items-center gap-1 pt-0.5">
        <span className="size-6 shrink-0" aria-hidden />
        <div className={FIND_FIELD_CLASS}>
          <input
            ref={replaceInputRef}
            value={replaceText}
            onChange={(event) => handleReplaceTextChange(event.target.value)}
            onKeyDown={handleReplaceKeyDown}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={() => {
              composingRef.current = false;
            }}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            placeholder={t("files.editorSearch.replace")}
            aria-label={t("files.editorSearch.replace")}
            className={FIND_INPUT_CLASS}
          />
        </div>
        <Button
          variant="secondary"
          size="xs"
          onMouseDown={keepFindInputFocus}
          disabled={!canReplace}
          onClick={replaceCurrent}
        >
          {t("files.editorSearch.replace")}
        </Button>
        <Button
          variant="secondary"
          size="xs"
          onMouseDown={keepFindInputFocus}
          disabled={!canReplace}
          onClick={replaceEvery}
        >
          {t("files.editorSearch.replaceAll")}
        </Button>
      </div>
    </Collapsible>
  );
}

/**
 * Floating find/replace card for the file code editor, modelled on dbx.
 *
 * CodeMirror owns the search state, match highlighting and navigation
 * commands; this component owns the visible UI. The native CodeMirror panel is
 * suppressed by `createEditorSearchExtensions`, and the host opens/closes the
 * panel state (`openSearchPanel` / `closeSearchPanel`) alongside this flag.
 */
export function EditorSearchPanel(props: EditorSearchPanelProps) {
  const { t } = useTranslation();
  const { onClose, open, showReplace, readOnly } = props;
  const fields = useSearchFields(props);
  const matches = useEditorSearchMatches(props, fields);
  const focus = useSearchInputFocus(props, fields, matches);
  const commands = useSearchCommands(props, fields, matches);
  const keys = panelKeys(props, commands, focus);
  const hasQuery = fields.searchText.length > 0;

  return (
    <div
      role="search"
      aria-label={t("files.editorSearch.panelLabel")}
      onKeyDown={keys.handlePanelKeyDown}
      className={cx(
        FIND_PANEL_CARD_CLASS,
        open ? FIND_PANEL_ANIMATION_CLASS : "hidden",
      )}
    >
      <div className="flex items-center gap-1">
        {!readOnly && <ReplaceToggle {...props} />}
        <FindField fields={fields} focus={focus} keys={keys} />
        <MatchNavigation matches={matches} commands={commands} hasQuery={hasQuery} onClose={onClose} />
      </div>
      <ReplacementRow
        fields={fields}
        focus={focus}
        keys={keys}
        commands={commands}
        showReplace={showReplace}
        readOnly={readOnly}
        canReplace={!readOnly && hasQuery && matches.matchInfo.total > 0}
      />
    </div>
  );
}
