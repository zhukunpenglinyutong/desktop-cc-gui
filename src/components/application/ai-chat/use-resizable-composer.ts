import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type {
  ComponentPropsWithoutRef,
  PointerEvent as ReactPointerEvent,
} from "react";

/**
 * useResizableComposer — pointer-driven vertical resize of the composer,
 * ported from desktop-cc-gui's useResizableChatInputBox:
 * - drag the top handle up/down to resize the input area (min..max bounds)
 * - drag below min − overshoot (held 400ms) collapses the composer
 * - drag up from collapsed (held 400ms) expands it again
 * - size persists in localStorage and clamps on window resize
 */

interface SizeState {
  /** Explicit editable-area height chosen by dragging; null = auto-grow. */
  wrapperHeightPx: number | null;
  isCollapsed: boolean;
}

interface Bounds {
  minWrapperHeightPx: number;
  maxWrapperHeightPx: number;
}

const STORAGE_KEY = "composer:size-v1";

const VIEWPORT_HEIGHT_FALLBACK_PX = 800;
const MAX_WRAPPER_HEIGHT_VIEWPORT_RATIO = 0.55;
const MAX_WRAPPER_HEIGHT_CAP_PX = 520;
const MIN_MAX_WRAPPER_HEIGHT_PX = 140;
const DEFAULT_MIN_WRAPPER_HEIGHT_PX = 66;
const COLLAPSE_OVERSHOOT_PX = 36;
const EXPAND_DRAG_THRESHOLD_PX = 18;
const COLLAPSE_EXPAND_HOLD_MS = 400;
const EXPAND_RESIZE_HOLD_MS = 1000;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function getBounds(): Bounds {
  const viewportH =
    typeof window !== "undefined" ? window.innerHeight : VIEWPORT_HEIGHT_FALLBACK_PX;
  // Keep a sane cap so the input doesn't take over the UI.
  const maxWrapperHeightPx = Math.max(
    MIN_MAX_WRAPPER_HEIGHT_PX,
    Math.floor(
      Math.min(viewportH * MAX_WRAPPER_HEIGHT_VIEWPORT_RATIO, MAX_WRAPPER_HEIGHT_CAP_PX),
    ),
  );
  return {
    minWrapperHeightPx: Math.min(DEFAULT_MIN_WRAPPER_HEIGHT_PX, maxWrapperHeightPx),
    maxWrapperHeightPx,
  };
}

function readInitialSize(): SizeState {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) {
      const obj = JSON.parse(raw) as Record<string, unknown>;
      let wrapperHeightPx =
        typeof obj.wrapperHeightPx === "number" && Number.isFinite(obj.wrapperHeightPx)
          ? obj.wrapperHeightPx
          : null;
      if (wrapperHeightPx !== null && wrapperHeightPx < DEFAULT_MIN_WRAPPER_HEIGHT_PX) {
        wrapperHeightPx = null;
      }
      return { wrapperHeightPx, isCollapsed: obj.isCollapsed === true };
    }
  } catch {
    // fall through to default size
  }
  return { wrapperHeightPx: null, isCollapsed: false };
}

type SetSize = React.Dispatch<React.SetStateAction<SizeState>>;
type ResizeHold = "collapse" | "expand" | "unlock";
interface Drag {
  originY: number;
  height: number;
  phase: "resizing" | "collapsed" | "expanding";
}

function boundedHeight(height: number, bounds: Bounds): number {
  return clamp(Math.round(height), bounds.minWrapperHeightPx, bounds.maxWrapperHeightPx);
}

function nextNudge(size: SizeState, delta: number, measured: number, bounds: Bounds): SizeState {
  const current = size.wrapperHeightPx ?? measured;
  if (size.isCollapsed && delta <= 0) return size;
  if (delta < 0 && current <= bounds.minWrapperHeightPx) {
    return { ...size, isCollapsed: true };
  }
  const base = size.isCollapsed ? boundedHeight(current, bounds) : current;
  return { wrapperHeightPx: boundedHeight(base + delta, bounds), isCollapsed: false };
}

function usePersistedSize() {
  const [size, setSize] = useState<SizeState>(readInitialSize);
  // Persist size changes (best-effort).
  useEffect(() => {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(size));
    } catch {
      // ignore
    }
  }, [size]);

  // Clamp persisted size on window resize (e.g. user shrinks the window).
  useEffect(() => {
    const onResize = () => {
      const bounds = getBounds();
      setSize((prev) => {
        if (prev.wrapperHeightPx == null) return prev;
        const wrapperHeightPx = boundedHeight(prev.wrapperHeightPx, bounds);
        return wrapperHeightPx === prev.wrapperHeightPx ? prev : { ...prev, wrapperHeightPx };
      });
    };

    onResize();
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);
  return [size, setSize] as const;
}

function holdFor(drag: Drag, y: number, bounds: Bounds): ResizeHold | null {
  const distance = drag.originY - y;
  if (drag.phase === "resizing") {
    const threshold = bounds.minWrapperHeightPx - COLLAPSE_OVERSHOOT_PX;
    return drag.height + distance <= threshold ? "collapse" : null;
  }
  if (distance < EXPAND_DRAG_THRESHOLD_PX) return null;
  return drag.phase === "collapsed" ? "expand" : "unlock";
}

function resizeAt(drag: Drag, y: number, bounds: Bounds): SizeState {
  return {
    isCollapsed: false,
    wrapperHeightPx: boundedHeight(drag.height + drag.originY - y, bounds),
  };
}

function finishHold(drag: Drag, action: ResizeHold, y: number, setSize: SetSize) {
  const bounds = getBounds();
  if (action === "unlock") {
    drag.phase = "resizing";
    setSize(resizeAt(drag, y, bounds));
    return;
  }

  // The next gesture in this drag starts where the held transition completed.
  drag.originY = y;
  drag.height = bounds.minWrapperHeightPx;
  if (action === "collapse") {
    drag.phase = "collapsed";
    setSize((prev) => ({ ...prev, isCollapsed: true }));
  } else {
    drag.phase = "expanding";
    setSize({ wrapperHeightPx: drag.height, isCollapsed: false });
  }
}

/** Only one hold can be pending. Continued movement past the threshold
 * updates the position used by the timer without restarting its clock. */
function createResizeGesture(drag: Drag, setSize: SetSize) {
  let timer: number | undefined;
  let pending: ResizeHold | null = null;
  let latestY = drag.originY;

  function cancel() {
    if (timer !== undefined) window.clearTimeout(timer);
    timer = undefined;
    pending = null;
  }

  function move(y: number) {
    latestY = y;
    const bounds = getBounds();
    const hold = holdFor(drag, y, bounds);
    if (hold !== pending) {
      cancel();
      pending = hold;
      if (hold) {
        const delay = hold === "unlock" ? EXPAND_RESIZE_HOLD_MS : COLLAPSE_EXPAND_HOLD_MS;
        timer = window.setTimeout(() => {
          pending = null;
          timer = undefined;
          finishHold(drag, hold, latestY, setSize);
        }, delay);
      }
    }
    if (drag.phase === "resizing" && !hold) setSize(resizeAt(drag, y, bounds));
  }

  return { move, cancel };
}

/** Listen only during an active drag and release its styles and timer together. */
function trackPointer(
  id: number,
  gesture: ReturnType<typeof createResizeGesture>,
  onEnd: () => void,
) {
  const style = document.body.style;
  const { userSelect, cursor } = style;
  style.userSelect = "none";
  style.cursor = "ns-resize";

  function move(event: PointerEvent) {
    if (event.pointerId !== id) return;
    event.preventDefault();
    gesture.move(event.clientY);
  }

  function end(event: PointerEvent) {
    if (event.pointerId === id) stop();
  }

  function stop() {
    window.removeEventListener("pointermove", move);
    window.removeEventListener("pointerup", end);
    window.removeEventListener("pointercancel", end);
    window.removeEventListener("blur", stop);
    gesture.cancel();
    style.userSelect = userSelect;
    style.cursor = cursor;
    onEnd();
  }

  window.addEventListener("pointermove", move, { passive: false });
  window.addEventListener("pointerup", end);
  window.addEventListener("pointercancel", end);
  window.addEventListener("blur", stop);
  return stop;
}

export function useResizableComposer({
  editableRef,
}: {
  editableRef: React.RefObject<HTMLElement | null>;
}): {
  isResizing: boolean;
  isCollapsed: boolean;
  /** Explicit editable-area height; null = auto-grow layout. */
  manualHeightPx: number | null;
  getHandleProps: () => ComponentPropsWithoutRef<"div">;
  nudge: (delta: { wrapperHeightPx?: number }) => void;
} {
  const [size, setSize] = usePersistedSize();
  const [isResizing, setIsResizing] = useState(false);
  const stopDrag = useRef<(() => void) | null>(null);
  useLayoutEffect(() => () => { stopDrag.current?.(); }, []);

  const nudge = useCallback(({ wrapperHeightPx }: { wrapperHeightPx?: number }) => {
    if (wrapperHeightPx === undefined) return;
    const bounds = getBounds();
    const measured = editableRef.current?.getBoundingClientRect().height ?? bounds.minWrapperHeightPx;
    setSize((prev) => nextNudge(prev, wrapperHeightPx, measured, bounds));
  }, [editableRef, setSize]);

  const getHandleProps = useCallback((): ComponentPropsWithoutRef<"div"> => ({
    onPointerDown: (event: ReactPointerEvent<HTMLDivElement>) => {
      event.preventDefault();
      event.stopPropagation();
      if (stopDrag.current) return;
      const measured = editableRef.current?.getBoundingClientRect().height;
      const drag: Drag = {
        originY: event.clientY,
        height: size.wrapperHeightPx ?? (measured ? Math.round(measured) : getBounds().minWrapperHeightPx),
        phase: size.isCollapsed ? "collapsed" : "resizing",
      };
      const gesture = createResizeGesture(drag, setSize);
      stopDrag.current = trackPointer(event.pointerId, gesture, () => {
        stopDrag.current = null;
        setIsResizing(false);
      });
      setIsResizing(true);
    },
  }), [editableRef, size, setSize]);

  const manualHeightPx = size.isCollapsed ? null : size.wrapperHeightPx;

  return {
    isResizing,
    isCollapsed: size.isCollapsed,
    manualHeightPx,
    getHandleProps,
    nudge,
  };
}
