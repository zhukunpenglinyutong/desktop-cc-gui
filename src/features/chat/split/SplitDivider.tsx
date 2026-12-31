import { useCallback, useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { cx } from "@/utils/cx";
import { useOptionalSplitDrag } from "./drag";
import { MAX_RATIO, MIN_RATIO, type DividerRect } from "./tree";

/** 拖动分隔条时两侧各自保留的最小像素（小于它就把比例夹回去）。 */
export const MIN_PANE_PX = 220;
const MIN_PANE_PX_COLUMN = 140;
const KEYBOARD_RATIO_STEP = 0.02;

function ratioBounds(sizePx: number, minPanePx: number): [number, number] {
  if (!(sizePx > 0)) return [MIN_RATIO, MAX_RATIO];
  const min = minPanePx / sizePx;
  // 分支本身比两倍最小格子还小：退回全局比例下限，别再互相挤压。
  if (min * 2 >= 1) return [MIN_RATIO, MAX_RATIO];
  return [Math.max(MIN_RATIO, min), Math.min(MAX_RATIO, 1 - min)];
}

function clampTo(ratio: number, [lo, hi]: [number, number]): number {
  if (!Number.isFinite(ratio)) return (lo + hi) / 2;
  return Math.min(hi, Math.max(lo, ratio));
}

const containerBox = (element: HTMLElement) =>
  element.parentElement?.getBoundingClientRect() ?? null;

// Body styles belong to one pointer, even when different input devices
// each report a primary pointer over different dividers.
let resizingDivider = false;

function useDividerResize(divider: DividerRect, setRatio: (ratio: number) => void) {
  const stop = useRef<(() => void) | null>(null);
  useEffect(() => () => stop.current?.(), [divider.branchId]);
  const drag = useOptionalSplitDrag();
  const isRow = divider.direction === "row";

  const handlePointerDown = useCallback(
    (event: React.PointerEvent<HTMLDivElement>) => {
      if (event.button !== 0 || event.isPrimary === false || resizingDivider) return;
      const box = containerBox(event.currentTarget);
      if (!box) return;
      event.preventDefault();
      event.stopPropagation();
      const pointerId = event.pointerId;
      // Keep receiving the drag when the pointer crosses an HTML preview iframe.
      const handle = event.currentTarget;
      if (event.isTrusted) handle.setPointerCapture(pointerId);
      resizingDivider = true;
      const { userSelect, cursor } = document.body.style;
      drag?.setResizing(true);
      document.body.style.userSelect = "none";
      document.body.style.cursor = isRow ? "col-resize" : "row-resize";
      const branch = divider.branchRect;
      const onMove = (moveEvent: PointerEvent) => {
        if (moveEvent.pointerId !== pointerId) return;
        if (divider.direction === "row") {
          const left = box.left + branch.x * box.width;
          const size = branch.w * box.width;
          const bounds = ratioBounds(size, MIN_PANE_PX);
          setRatio(clampTo((moveEvent.clientX - left) / size, bounds));
          return;
        }
        const top = box.top + branch.y * box.height;
        const size = branch.h * box.height;
        const bounds = ratioBounds(size, MIN_PANE_PX_COLUMN);
        setRatio(clampTo((moveEvent.clientY - top) / size, bounds));
      };
      const onUp = (endEvent?: PointerEvent) => {
        if (endEvent && endEvent.pointerId !== pointerId) return;
        if (handle.hasPointerCapture?.(pointerId)) handle.releasePointerCapture(pointerId);
        resizingDivider = false;
        stop.current = null;
        drag?.setResizing(false);
        Object.assign(document.body.style, { userSelect, cursor });
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        window.removeEventListener("pointercancel", onUp);
        window.removeEventListener("blur", cancel);
        window.removeEventListener("keydown", onKeyDown, true);
      };
      const cancel = () => onUp();
      const onKeyDown = (e: KeyboardEvent) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        setRatio(divider.ratio);
        cancel();
      };
      stop.current = cancel;
      window.addEventListener("keydown", onKeyDown, true);
      window.addEventListener("blur", cancel);
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
      window.addEventListener("pointercancel", onUp);
    },
    [divider, drag, isRow, setRatio],
  );

  const handleKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>) => {
      const forward = isRow ? "ArrowRight" : "ArrowDown";
      const backward = isRow ? "ArrowLeft" : "ArrowUp";
      if (event.key !== forward && event.key !== backward) return;
      event.preventDefault();
      const box = containerBox(event.currentTarget);
      if (!box) return;
      const size = isRow
        ? divider.branchRect.w * box.width
        : divider.branchRect.h * box.height;
      const bounds = ratioBounds(size, isRow ? MIN_PANE_PX : MIN_PANE_PX_COLUMN);
      const delta = event.key === forward ? KEYBOARD_RATIO_STEP : -KEYBOARD_RATIO_STEP;
      setRatio(clampTo(divider.ratio + delta, bounds));
    },
    [divider, isRow, setRatio],
  );

  return { handlePointerDown, handleKeyDown };
}

export function SplitDivider({ divider, onResize, onReset }: {
  divider: DividerRect;
  onResize: (ratio: number) => void;
  onReset?: () => void;
}) {
  const { t } = useTranslation();
  const isRow = divider.direction === "row";
  const { handlePointerDown, handleKeyDown } = useDividerResize(divider, onResize);
  return (
    <div
      role="separator"
      data-split-divider=""
      aria-orientation={isRow ? "vertical" : "horizontal"}
      aria-label={onReset ? t("files.resizeSplit") : t("chat.resizePane")}
      title={onReset ? t("files.resizeSplit") : undefined}
      aria-valuenow={Math.round(divider.ratio * 100)}
      tabIndex={0}
      onPointerDown={handlePointerDown}
      onKeyDown={handleKeyDown}
      onDoubleClick={onReset}
      className={cx(
        "group/divider absolute z-10 touch-none outline-none",
        isRow ? "cursor-col-resize -translate-x-1/2" : "cursor-row-resize -translate-y-1/2",
      )}
      style={
        isRow
          ? {
              left: `${divider.rect.x * 100}%`,
              top: `${divider.rect.y * 100}%`,
              height: `${divider.rect.h * 100}%`,
              width: 9,
            }
          : {
              left: `${divider.rect.x * 100}%`,
              top: `${divider.rect.y * 100}%`,
              width: `${divider.rect.w * 100}%`,
              height: 9,
            }
      }
    >
      {onReset && (
        <span className="absolute top-1/2 left-1/2 z-10 h-9 w-1 -translate-x-1/2 -translate-y-1/2 rounded-full bg-foreground-icon-tertiary ring-2 ring-background-primary-default group-hover/divider:bg-border-focus-ring group-focus-visible/divider:bg-border-focus-ring" />
      )}
      <span
        className={cx(
          "absolute bg-separator-border transition-colors duration-150 group-hover/divider:bg-border-focus-ring group-focus-visible/divider:bg-border-focus-ring",
          isRow ? "top-0 bottom-0 left-1/2 w-px -translate-x-1/2" : "left-0 right-0 top-1/2 h-px -translate-y-1/2",
        )}
      />
    </div>
  );
}
