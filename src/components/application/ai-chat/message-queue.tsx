import { useTranslation } from "react-i18next";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import ChevronUp from "lucide-react/dist/esm/icons/chevron-up";
import ImageIcon from "lucide-react/dist/esm/icons/image";
import ListOrdered from "lucide-react/dist/esm/icons/list-ordered";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import SendHorizontal from "lucide-react/dist/esm/icons/send-horizontal";
import X from "lucide-react/dist/esm/icons/x";
import type { QueuedMessage, QueueMoveDirection } from "@/features/chat/store";
import { cx } from "@/utils/cx";

/**
 * Card above the composer listing messages queued while a turn streams.
 * Numbering follows the send order: #1 sits closest to the input and drains
 * first. Rows render newest-first so the next message to send is at the
 * bottom, matching the reference desktop-cc-gui queue card. Layout classes
 * (width, alignment) come from the caller via `className`.
 */

const PREVIEW_LIMIT = 120;

/** Reorder arrows share the row-action look; the end-of-list one is disabled
 *  (cursor + dim) rather than unmounted so the control keeps its place. */
const REORDER_BUTTON =
  "flex size-5 cursor-pointer items-center justify-center rounded-full text-foreground-icon-tertiary transition-colors motion-reduce:transition-none hover:bg-background-secondary-hover hover:text-foreground-icon-primary disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent disabled:hover:text-foreground-icon-tertiary";

function preview(text: string): string {
  const normalized = text.replace(/\s+/g, " ").trim();
  return normalized.length <= PREVIEW_LIMIT
    ? normalized
    : `${normalized.slice(0, PREVIEW_LIMIT - 1)}…`;
}

export interface MessageQueueProps {
  queue: QueuedMessage[];
  onRemove: (id: string) => void;
  onEdit?: (id: string, text: string, convert?: boolean) => void;
  onFinishEdit?: (id: string, save: boolean) => void;
  /** Send one row now instead of waiting the turn out; a running turn is
   *  stopped first, since an engine takes one prompt at a time. Row button
   *  only renders when provided. */
  onSendNow?: (id: string) => void;
  /** Move one row a single step inside the card; arrows only render when
   *  provided and more than one message is queued. Directions are
   *  screen-relative ("up" = toward the top of the card = sent later). */
  onMove?: (id: string, direction: QueueMoveDirection) => void;
  /** Clear every queued message; header button only renders when provided. */
  onClear?: () => void;
  className?: string;
}

function QueuedMessagePreview({ item }: { item: QueuedMessage }) {
  const { t } = useTranslation();
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-x-2">
      {item.computerUse && <strong className="max-w-full basis-full break-words @[24rem]:basis-auto">{t("chat.queueComputerUse")}</strong>}
      <span
        className="min-w-0 max-w-full flex-[1_1_6rem] truncate text-body-regular text-text-primary"
        title={item.text}
        aria-label={item.text}
      >
        {item.images.length > 0 && (
          <span
            className="mr-1.5 inline-flex items-center gap-0.5 rounded-md bg-background-tertiary-default px-1 py-px align-middle text-caption-1-medium text-text-secondary"
            title={t("chat.queueImages", { count: item.images.length })}
          >
            <ImageIcon className="size-3" aria-hidden />
            {item.images.length}
          </span>
        )}
        {preview(item.text)}
      </span>
    </div>
  );
}

type QueuedRowProps = Pick<MessageQueueProps, "onRemove" | "onMove" | "onSendNow" | "onEdit" | "onFinishEdit"> & {
  item: QueuedMessage;
  reversedIndex: number;
  count: number;
};

function QueuedRow({ item, reversedIndex, count, onMove, onSendNow, onRemove, onEdit, onFinishEdit }: QueuedRowProps) {
  const { t } = useTranslation();
  const position = count - reversedIndex;
  // Top row is the last queued message, bottom row the next to send.
  const canMoveUp = reversedIndex > 0;
  const canMoveDown = reversedIndex < count - 1;
  if (item.editText !== undefined && onEdit && onFinishEdit) {
    const valid = !!item.editText.trim() || item.images.length > 0;
    return (
      <div className="flex flex-col gap-2 rounded-xl bg-background-primary-default p-2">
        {item.computerUse && (
          <label className="flex items-center gap-2 text-body-regular text-text-primary">
            <strong>{t("chat.queueComputerUse")}</strong>
            <input type="checkbox" checked={item.convertToText ?? false}
              onChange={event => onEdit(item.id, item.editText ?? "", event.target.checked)} />
            {t("chat.queueConvert")}
          </label>
        )}
        <textarea
          autoFocus
          onCompositionStart={event => { event.currentTarget.dataset.composing = "true"; }}
          onCompositionEnd={event => {
            delete event.currentTarget.dataset.composing;
            if (event.currentTarget.value !== item.editText) onEdit(item.id, event.currentTarget.value);
          }}
          rows={3}
          aria-label={t("chat.queueEdit")}
          className="w-full resize-y rounded-lg border border-separator-border bg-transparent p-2 text-body-regular text-text-primary focus-visible:outline-border-focus-ring"
          value={item.editText}
          onChange={event => onEdit(item.id, event.currentTarget.value)}
          onKeyDown={event => {
            if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229 ||
                event.currentTarget.dataset.composing) {
              event.stopPropagation();
              return;
            }
            if (event.key === "Escape") {
              event.stopPropagation();
              onFinishEdit(item.id, false);
            }
            if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
              event.stopPropagation();
              event.preventDefault();
              if (valid) onFinishEdit(item.id, true);
            }
          }}
        />
        {(item.manualOnly || item.waitingForEdit) && (
          <span role="status" className="text-caption-1-medium text-text-secondary">
            {t(item.manualOnly ? "chat.queuePaused" : "chat.queueWaiting")}
          </span>
        )}
        <div className="flex flex-wrap items-center gap-2 text-caption-1-medium">
          <span className="mr-auto text-text-secondary">
            #{position} {item.images.length > 0 && t("chat.queueImages", { count: item.images.length })}
          </span>
          <button type="button" className={REORDER_BUTTON} aria-label={t("chat.queueRemove")}
            title={t("chat.queueRemove")} onClick={() => onRemove(item.id)}>
            <X className="size-3.5" aria-hidden />
          </button>
          <button type="button" className="shrink-0 rounded-lg px-2 py-1 text-text-secondary hover:bg-background-tertiary-hover" onClick={() => onFinishEdit(item.id, false)}>
            {t("common.cancel")}
          </button>
          <button type="button" className="shrink-0 rounded-lg bg-button-primary px-3 py-1 text-text-white disabled:opacity-40" disabled={!valid} onClick={() => onFinishEdit(item.id, true)}>
            {t("common.save")}
          </button>
        </div>
      </div>
    );
  }
  return (
    <div
      className="group grid grid-cols-[18px_minmax(0,1fr)] @[24rem]:grid-cols-[18px_minmax(0,1fr)_auto] items-center gap-2 rounded-xl px-2 py-1.5 transition-colors hover:bg-background-tertiary-hover"
    >
      <span className="flex size-[18px] shrink-0 items-center justify-center rounded-full bg-button-primary text-caption-2-medium text-text-white">
        {position}
      </span>
      <QueuedMessagePreview item={item} />
      <span className="col-span-2 flex flex-wrap items-center justify-end gap-0.5 @[24rem]:col-span-1">
        {onMove && count > 1 && (
          <>
            <button
              type="button"
              aria-label={t("chat.queueMoveUp")}
              title={t("chat.queueMoveUp")}
              disabled={!canMoveUp}
              onClick={() => onMove(item.id, "up")}
              className={REORDER_BUTTON}
            >
              <ChevronUp className="size-3.5" aria-hidden />
            </button>
            <button
              type="button"
              aria-label={t("chat.queueMoveDown")}
              title={t("chat.queueMoveDown")}
              disabled={!canMoveDown}
              onClick={() => onMove(item.id, "down")}
              className={REORDER_BUTTON}
            >
              <ChevronDown className="size-3.5" aria-hidden />
            </button>
          </>
        )}
        {onEdit && onFinishEdit && (
          <button type="button" className={REORDER_BUTTON} aria-label={t("chat.queueEdit")}
            title={t("chat.queueEdit")} onClick={() => onEdit(item.id, item.text)}>
            <Pencil className="size-3.5" aria-hidden />
          </button>
        )}
        {onSendNow && (
          <button
            type="button"
            aria-label={t("chat.queueSendNow")}
            title={t("chat.queueSendNow")}
            onClick={() => onSendNow(item.id)}
            className="flex size-5 cursor-pointer items-center justify-center rounded-full text-foreground-icon-tertiary transition-colors hover:bg-background-secondary-hover hover:text-foreground-icon-primary"
          >
            <SendHorizontal className="size-3.5" aria-hidden />
          </button>
        )}
        <button
          type="button"
          aria-label={t("chat.queueRemove")}
          title={t("chat.queueRemove")}
          onClick={() => onRemove(item.id)}
          className="flex size-5 cursor-pointer items-center justify-center rounded-full text-foreground-icon-tertiary transition-colors hover:bg-background-secondary-hover hover:text-text-error-primary"
        >
          <X className="size-3.5" aria-hidden />
        </button>
      </span>
      {item.manualOnly && (
        <span role="status" className="col-span-full text-caption-1-medium text-text-secondary">
          {t("chat.queuePaused")}
        </span>
      )}
    </div>
  );
}

export function MessageQueue({ queue, onRemove, onEdit, onFinishEdit, onMove, onSendNow, onClear, className }: MessageQueueProps) {
  const { t } = useTranslation();
  if (queue.length === 0) return null;
  const editing = queue.some(item => item.editText !== undefined);

  return (
    <div
      className={cx(
        "@container flex flex-col rounded-2xl border border-separator-border bg-background-secondary-default shadow-dropdown",
        className,
      )}
    >
      <div className="flex items-center justify-between gap-2 px-3 pt-2 pb-1">
        <span className="flex min-w-0 items-center gap-1.5 text-caption-1-medium text-text-secondary">
          <ListOrdered className="size-3.5 shrink-0 text-foreground-icon-tertiary" aria-hidden />
          <span className="truncate">{t("chat.queueTitle")}</span>
          <span className="shrink-0 rounded-full bg-background-tertiary-default px-1.5 py-px text-caption-2-medium text-text-tertiary">
            {queue.length}
          </span>
        </span>
        {onClear && !editing && (
          <button
            type="button"
            onClick={onClear}
            className="shrink-0 cursor-pointer rounded-md px-1.5 py-0.5 text-caption-1-medium text-text-tertiary transition-colors hover:bg-background-tertiary-hover hover:text-text-error-primary"
          >
            {t("chat.queueClear")}
          </button>
        )}
      </div>
      <div className={cx("flex flex-col gap-0.5 overflow-y-auto px-1.5 pb-1.5", editing ? "max-h-64" : "max-h-28")}>
        {[...queue].reverse().map((item, reversedIndex) => (
          <QueuedRow
            key={item.id}
            item={item}
            reversedIndex={reversedIndex}
            count={queue.length}
            onEdit={!editing || item.editText !== undefined ? onEdit : undefined}
            onFinishEdit={onFinishEdit}
            onMove={editing ? undefined : onMove}
            onSendNow={editing ? undefined : onSendNow}
            onRemove={onRemove}
          />
        ))}
      </div>
    </div>
  );
}
