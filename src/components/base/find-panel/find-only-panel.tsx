import type { KeyboardEvent as ReactKeyboardEvent, MutableRefObject } from "react";
import { useTranslation } from "react-i18next";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import ChevronUp from "lucide-react/dist/esm/icons/chevron-up";
import X from "lucide-react/dist/esm/icons/x";
import { cx } from "@/utils/cx";
import {
  FIND_FIELD_CLASS,
  FIND_ICON_BUTTON_CLASS,
  FIND_INPUT_CLASS,
  FIND_PANEL_ANIMATION_CLASS,
  FIND_PANEL_CARD_CLASS,
  findToggleClass,
  keepFindInputFocus,
} from "./find-panel-ui";

export interface FindOnlyPanelProps {
  inputRef: MutableRefObject<HTMLInputElement | null>;
  /** Surface-specific placeholder, e.g. "Search conversation". */
  placeholder: string;
  query: string;
  onQueryChange: (value: string) => void;
  caseSensitive: boolean;
  onCaseSensitiveChange: (value: boolean) => void;
  wholeWord: boolean;
  onWholeWordChange: (value: boolean) => void;
  useRegex: boolean;
  onUseRegexChange: (value: boolean) => void;
  /** 1-based current match; 0 when there is no match. */
  current: number;
  total: number;
  onPrev: () => void;
  onNext: () => void;
  onClose: () => void;
}

function FindToggle({
  active, onChange, label, children, className,
}: {
  active: boolean;
  onChange: (active: boolean) => void;
  label: string;
  children: string;
  className?: string;
}) {
  return (
    <button
      type="button"
      className={cx(findToggleClass(active), className)}
      onClick={() => onChange(!active)}
      onMouseDown={keepFindInputFocus}
      aria-pressed={active}
      aria-label={label}
      title={label}
    >
      {children}
    </button>
  );
}

function FindNavigation({
  query, current, total, onPrev, onNext, onClose,
}: Pick<FindOnlyPanelProps, "query" | "current" | "total" | "onPrev" | "onNext" | "onClose">) {
  const { t } = useTranslation();
  const hasQuery = query.length > 0;
  const noMatches = hasQuery && total === 0;
  const statusText =
    hasQuery && total > 0
      ? `${current}/${total}`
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
        onClick={onPrev}
        onMouseDown={keepFindInputFocus}
        disabled={!hasQuery || total === 0}
        aria-label={t("files.editorSearch.previousMatch")}
        title={t("files.editorSearch.previousMatch")}
      >
        <ChevronUp className="size-3.5" aria-hidden />
      </button>
      <button
        type="button"
        className={FIND_ICON_BUTTON_CLASS}
        onClick={onNext}
        onMouseDown={keepFindInputFocus}
        disabled={!hasQuery || total === 0}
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

function handleInputKeyDown(
  event: ReactKeyboardEvent<HTMLInputElement>,
  { onPrev, onNext, onClose }: Pick<FindOnlyPanelProps, "onPrev" | "onNext" | "onClose">,
) {
  if (event.key === "Escape") {
    event.preventDefault();
    event.stopPropagation();
    onClose();
  } else if (event.key === "Enter") {
    event.preventDefault();
    if (event.shiftKey) onPrev();
    else onNext();
  }
}

/**
 * Find-only version of the editor find card, shared by read-only surfaces
 * (Markdown preview, chat timeline). It keeps the same visual tokens as
 * `EditorSearchPanel` but has no replace row/chevron.
 */
export function FindOnlyPanel({
  inputRef,
  placeholder,
  query,
  onQueryChange,
  caseSensitive,
  onCaseSensitiveChange,
  wholeWord,
  onWholeWordChange,
  useRegex,
  onUseRegexChange,
  current,
  total,
  onPrev,
  onNext,
  onClose,
}: FindOnlyPanelProps) {
  const { t } = useTranslation();

  const handlePanelKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "Escape") return;
    event.preventDefault();
    event.stopPropagation();
    onClose();
  };

  return (
    <div
      role="search"
      aria-label={t("files.editorSearch.find")}
      onKeyDown={handlePanelKeyDown}
      className={cx(FIND_PANEL_CARD_CLASS, FIND_PANEL_ANIMATION_CLASS)}
    >
      <div className="flex items-center gap-1">
        <div className={FIND_FIELD_CLASS}>
          <input
            ref={inputRef}
            value={query}
            onChange={(event) => onQueryChange(event.target.value)}
            onKeyDown={(event) => handleInputKeyDown(event, { onPrev, onNext, onClose })}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            placeholder={placeholder}
            aria-label={placeholder}
            className={FIND_INPUT_CLASS}
          />
          <FindToggle
            active={caseSensitive}
            onChange={onCaseSensitiveChange}
            label={t("files.editorSearch.caseSensitive")}
          >
            Aa
          </FindToggle>
          <FindToggle
            active={wholeWord}
            onChange={onWholeWordChange}
            label={t("files.editorSearch.wholeWord")}
          >
            W
          </FindToggle>
          <FindToggle
            active={useRegex}
            onChange={onUseRegexChange}
            label={t("files.editorSearch.regex")}
            className="mr-1 font-mono"
          >
            .*
          </FindToggle>
        </div>
        <FindNavigation
          query={query}
          current={current}
          total={total}
          onPrev={onPrev}
          onNext={onNext}
          onClose={onClose}
        />
      </div>
    </div>
  );
}
