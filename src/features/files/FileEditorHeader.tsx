import { useTranslation } from "react-i18next";
import Eye from "lucide-react/dist/esm/icons/eye";
import PencilLine from "lucide-react/dist/esm/icons/pencil-line";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import Save from "lucide-react/dist/esm/icons/save";
import Search from "lucide-react/dist/esm/icons/search";
import { Select, SelectItem } from "@/components/base/select/select";
import WrapText from "lucide-react/dist/esm/icons/wrap-text";
import { ActionFeedbackIcon, type ActionFeedback } from "@/components/base/action-feedback";
import { Button } from "@/components/base/buttons/button";
import type { EditorViewMode } from "./editor-view-mode";
import { cx } from "@/utils/cx";

interface HeaderProps {
  path: string;
  name: string;
  encoding: "utf-8" | "gbk";
  decodeError: boolean;
  truncated: boolean;
  encodingChangeDisabled: boolean;
  onEncodingChange: (encoding: "utf-8" | "gbk") => void;
  dirty: boolean;
  readOnly: boolean;
  /** File kinds with a rendered preview (Markdown anywhere, HTML on desktop)
   *  get the 编辑 / 预览 toggle. */
  canPreview: boolean;
  /** Markdown preview additionally owns the find-bar toggle (⌘F). */
  isMarkdown: boolean;
  /** HTML preview owns the reload button. */
  isHtml: boolean;
  viewMode: EditorViewMode;
  onViewModeChange: (mode: EditorViewMode) => void;
  reloadFeedback: ActionFeedback;
  onReloadPreview: () => void;
  saving: boolean;
  onSave: () => void;
  /** Markdown preview find bar visibility / toggle (⌘F). */
  searchOpen: boolean;
  onToggleSearch: () => void;
  wordWrap: boolean;
  onToggleWordWrap: () => void;
  onQuoteSelection?: () => void;
  /** Why quoting is unavailable right now; the button stays hoverable to show it. */
  quoteBlockedReason?: string;
}

function EncodingSelect({ encoding, onEncodingChange, encodingChangeDisabled }: Pick<HeaderProps,
  "encoding" | "onEncodingChange" | "encodingChangeDisabled"
>) {
  const { t } = useTranslation();
  return (
    <Select
      aria-label={t("files.encoding")}
      selectedKey={encoding}
      onSelectionChange={(key) => {
        if (key === "utf-8" || key === "gbk") onEncodingChange(key);
      }}
      isDisabled={encodingChangeDisabled}
      size="sm"
      className="w-[100px] shrink-0"
      triggerClassName="h-6 rounded-md px-2 py-0 text-caption-1-medium shadow-none"
      popoverClassName="w-[140px]"
    >
      <SelectItem id="utf-8">UTF-8</SelectItem>
      <SelectItem id="gbk">GBK</SelectItem>
    </Select>
  );
}

function ReloadPreviewButton({ onReloadPreview, reloadFeedback }: Pick<HeaderProps,
  "onReloadPreview" | "reloadFeedback"
>) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      onClick={onReloadPreview}
      disabled={reloadFeedback === "running"}
      aria-label={t("common.refresh")}
      title={t("common.refresh")}
      className="flex h-6 shrink-0 items-center justify-center rounded-lg border border-border-button-default px-2 text-text-tertiary transition-colors duration-150 ease hover:text-text-primary"
    >
      <ActionFeedbackIcon
        icon={RefreshCw}
        feedback={reloadFeedback}
        spin
        iconClassName="size-3.5"
      />
    </button>
  );
}

function PreviewSearchButton({ onToggleSearch, searchOpen }: Pick<HeaderProps,
  "onToggleSearch" | "searchOpen"
>) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      onClick={onToggleSearch}
      aria-label={t("files.markdown.searchToggle")}
      title={t("files.markdown.searchToggle")}
      aria-pressed={searchOpen}
      className={cx(
        "flex h-6 shrink-0 items-center justify-center rounded-lg border border-border-button-default px-2 transition-colors duration-150 ease",
        searchOpen
          ? "bg-background-tertiary-default text-text-primary"
          : "text-text-tertiary hover:text-text-primary",
      )}
    >
      <Search className="size-3.5" aria-hidden />
    </button>
  );
}

function ViewModeToggle({ viewMode, onViewModeChange }: Pick<HeaderProps,
  "viewMode" | "onViewModeChange"
>) {
  const { t } = useTranslation();
  return (
    <div className="flex shrink-0 items-center rounded-lg border border-border-button-default">
      <button
        type="button"
        onClick={() => onViewModeChange("edit")}
        className={cx(
          "flex h-6 items-center gap-1 rounded-l-lg px-2 text-caption-1-medium",
          viewMode === "edit"
            ? "bg-background-tertiary-default text-text-primary"
            : "text-text-tertiary hover:text-text-primary",
        )}
      >
        <PencilLine className="size-3" aria-hidden />
        {t("files.editMode")}
      </button>
      <button
        type="button"
        onClick={() => onViewModeChange("preview")}
        className={cx(
          "flex h-6 items-center gap-1 rounded-r-lg px-2 text-caption-1-medium",
          viewMode === "preview"
            ? "bg-background-tertiary-default text-text-primary"
            : "text-text-tertiary hover:text-text-primary",
        )}
      >
        <Eye className="size-3" aria-hidden />
        {t("files.preview")}
      </button>
    </div>
  );
}

function SaveButton({ dirty, saving, onSave }: Pick<HeaderProps,
  "dirty" | "saving" | "onSave"
>) {
  const { t } = useTranslation();
  return (
    <Button
      variant="secondary"
      size="xs"
      leadingIcon={Save}
      disabled={!dirty || saving}
      onClick={() => void onSave()}
    >
      {t("files.saveFile")}
    </Button>
  );
}

export function FileEditorHeader(props: HeaderProps) {
  const {
    path, name, decodeError, dirty, truncated, readOnly,
    isHtml, isMarkdown, canPreview, viewMode, wordWrap,
    onQuoteSelection, quoteBlockedReason, onToggleWordWrap,
  } = props;
  const { t } = useTranslation();

  return (
    <div className="flex h-10 shrink-0 items-center gap-2 border-b border-border-button-default px-3">
      <span className="truncate text-body-medium text-text-primary" title={path}>
        {name}
      </span>
      {decodeError && (
        <span className="shrink-0 text-caption-1-regular text-text-error-primary">
          {t("files.encodingDecodeError")}
        </span>
      )}
      {dirty && (
        <span className="shrink-0 rounded-sm bg-badge-neutral-background px-1.5 py-0.5 text-caption-1-medium text-text-secondary">
          {t("files.unsavedChanges")}
        </span>
      )}
      {truncated && (
        <span className="shrink-0 text-caption-1-regular text-text-tertiary">
          {t("files.fileTruncated")}
        </span>
      )}
      <div className="flex-1" />
      <EncodingSelect {...props} />
      {onQuoteSelection && (
        <button
          type="button"
          onClick={quoteBlockedReason ? undefined : onQuoteSelection}
          aria-disabled={quoteBlockedReason ? true : undefined}
          title={quoteBlockedReason}
          className="shrink-0 rounded-lg border border-border-button-default px-2 py-0.5 text-caption-1-regular text-text-secondary hover:text-text-primary aria-disabled:cursor-not-allowed aria-disabled:opacity-50 aria-disabled:hover:text-text-secondary"
        >
          {t("files.quoteSelection")}
        </button>
      )}
      {isHtml && viewMode === "preview" && <ReloadPreviewButton {...props} />}
      {isMarkdown && viewMode === "preview" && <PreviewSearchButton {...props} />}
      {canPreview && <ViewModeToggle {...props} />}
      {viewMode === "edit" && (
        <Button
          variant="secondary"
          size="xs"
          iconOnly
          leadingIcon={WrapText}
          aria-label={t("files.wordWrap")}
          title={t("files.wordWrap")}
          aria-pressed={wordWrap}
          className={wordWrap ? "bg-background-tertiary-default text-text-primary" : "text-text-tertiary"}
          onClick={onToggleWordWrap}
        />
      )}
      {!readOnly && <SaveButton {...props} />}
    </div>
  );
}
