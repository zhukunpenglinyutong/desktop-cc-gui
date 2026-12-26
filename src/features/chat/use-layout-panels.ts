import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { MOBILE_MEDIA } from "@/hooks/use-media-query";
import { readStoredBool, readStoredNumber, writeStored } from "@/lib/storage";
import {
  CHAT_MIN_WIDTH,
  clampWidth,
  resizedWidth,
  resizeRange,
  resolvePanelLayout,
  WIDTH_LIMITS,
  type ResizeTarget,
} from "./panel-layout";

const KEYBOARD_STEP = 16;
const PANEL_COLLAPSED_KEY = "ccgui-next.panelCollapsed";
const SIDEBAR_COLLAPSED_KEY = "ccgui-next.sidebarCollapsed";
const WIDTH_KEYS = {
  panel: "ccgui-next.panelWidth",
  sidebar: "ccgui-next.sidebarWidth",
};

/** Stored width, validated against the live min/max before use. */
function readStoredWidth(target: ResizeTarget, fallback: number): number {
  const { min, max } = WIDTH_LIMITS[target];
  const raw = readStoredNumber(WIDTH_KEYS[target], fallback);
  return raw >= min && raw <= max ? raw : fallback;
}

interface Drag {
  target: ResizeTarget;
  separator: HTMLDivElement;
  pointerId: number;
  startX: number;
  startWidth: number;
}

/** Sidebar + side-panel chrome: persisted widths and collapse flags, the
 * files/changes panel tab, and full-height edge drag-resizing. Both edges
 * resize the same way: press anywhere on the strip, drag, release. Width is
 * mutated directly during the drag; committing to state once on pointerup
 * avoids a re-render per pointermove. */
export function useLayoutPanels({ narrowPanel, isWeb }: { narrowPanel: boolean; isWeb: boolean }) {
  const [storedWidths, setStoredWidths] = useState(() => ({
    panel: readStoredWidth("panel", WIDTH_LIMITS.panel.min),
    sidebar: readStoredWidth("sidebar", 228),
  }));
  const [panelCollapsed, setPanelCollapsed] = useState(
    () => readStoredBool(PANEL_COLLAPSED_KEY, false),
  );
  const togglePanelCollapsed = useCallback(() => {
    setPanelCollapsed((prev) => {
      writeStored(PANEL_COLLAPSED_KEY, prev ? "0" : "1");
      return !prev;
    });
  }, []);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(
    () => readStoredBool(SIDEBAR_COLLAPSED_KEY, false),
  );
  const toggleSidebarCollapsed = useCallback(() => {
    setSidebarCollapsed((prev) => {
      writeStored(SIDEBAR_COLLAPSED_KEY, prev ? "0" : "1");
      return !prev;
    });
  }, []);
  // Drawer behavior on phones: selecting anything dismisses the overlay.
  const collapseSidebarOnMobile = useCallback(() => {
    if (!window.matchMedia(MOBILE_MEDIA).matches) return;
    setSidebarCollapsed((prev) => {
      if (prev) return prev;
      writeStored(SIDEBAR_COLLAPSED_KEY, "1");
      return true;
    });
  }, []);
  const [drag, setDrag] = useState<Drag | null>(null);
  const dragX = useRef(0);
  const [panelTab, setPanelTab] = useState("files");
  const centerRowRef = useRef<HTMLDivElement>(null);
  const panelRef = useRef<HTMLDivElement>(null);
  const panelHeaderRef = useRef<HTMLDivElement>(null);
  const sidebarRef = useRef<HTMLElement>(null);
  const sidebarResizerRef = useRef<HTMLDivElement>(null);

  const [row, setRow] = useState<{ center: number; sidebarSpace: number } | null>(null);
  useEffect(() => {
    const el = centerRowRef.current;
    if (!el) return;
    const observer = new ResizeObserver(() => {
      const center = el.getBoundingClientRect().width;
      // Use the live sidebar width, including the in-progress drag or transition.
      // On phones the drawer floats above the row and takes no layout space.
      const sidebarSpace = window.matchMedia(MOBILE_MEDIA).matches
        ? center
        : center + (sidebarRef.current?.getBoundingClientRect().width ?? 0) - CHAT_MIN_WIDTH;
      setRow(center > 0 ? { center, sidebarSpace } : null);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const { panelWidth, range: panelRange, overlay: panelOverlay } = resolvePanelLayout({
    storedWidth: storedWidths.panel,
    centerRowWidth: row?.center ?? 0,
    narrowPanel,
    isWeb,
  });
  const sidebarRange = row ? resizeRange("sidebar", row.sidebarSpace) : WIDTH_LIMITS.sidebar;
  const sidebarWidth = clampWidth(storedWidths.sidebar, sidebarRange);
  const widths = { sidebar: sidebarWidth, panel: panelWidth };
  const ranges = { sidebar: sidebarRange, panel: panelRange };

  // Only explicit changes replace the saved preference. A forced width below
  // the stored minimum has a one-point range, so neither input can change it.
  const commitWidth = useCallback((target: ResizeTarget, current: number, next: number) => {
    if (current === next) return;
    setStoredWidths((prev) => ({ ...prev, [target]: next }));
    writeStored(WIDTH_KEYS[target], next);
  }, []);

  function handleResizeKeyDown(target: ResizeTarget): React.KeyboardEventHandler<HTMLDivElement> {
    return (event) => {
      if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
      event.preventDefault();
      if (drag) return;
      const delta = event.key === "ArrowLeft" ? -KEYBOARD_STEP : KEYBOARD_STEP;
      const width = widths[target];
      commitWidth(target, width, resizedWidth(target, width, delta, ranges[target]));
    };
  }

  function handleResizeStart(target: ResizeTarget): React.PointerEventHandler<HTMLDivElement> {
    return (event) => {
      if (event.button !== 0 || drag) return;
      event.preventDefault();
      dragX.current = event.clientX;
      setDrag({
        target,
        separator: event.currentTarget,
        pointerId: event.pointerId,
        startX: event.clientX,
        startWidth: widths[target],
      });
    };
  }

  const dragRange = drag && ranges[drag.target];
  const dragMin = dragRange?.min;
  const dragMax = dragRange?.max;
  const currentWidth = drag && widths[drag.target];
  // Responsive collapse or closing the last tab removes the target before
  // pointerup. Cancel before paint so a reopened divider accepts input.
  useLayoutEffect(() => {
    if (drag && !drag.separator.isConnected) setDrag(null);
  });
  useLayoutEffect(() => {
    if (!drag || dragMin == null || dragMax == null || currentWidth == null) return;
    const { target, separator, pointerId, startX, startWidth } = drag;
    const isPanel = target === "panel";
    const sized = isPanel ? panelRef.current : sidebarRef.current;
    // The panel's titlebar header tracks live drags so its border never
    // lags the panel edge on pointerup.
    const header = isPanel ? panelHeaderRef.current : null;
    const previewWidth = () => resizedWidth(target, startWidth, dragX.current - startX, { min: dragMin, max: dragMax });
    const paint = (width: number) => {
      if (sized) sized.style.width = `${width}px`;
      if (!isPanel) separator.style.left = `${width}px`;
      if (header) header.style.width = `${width}px`;
      separator.setAttribute("aria-valuenow", String(width));
    };
    // A ResizeObserver update can change the bounds between move and up.
    // Re-clamp the same pointer position instead of resetting the preview.
    paint(previewWidth());
    const onMove = (e: PointerEvent) => {
      if (e.pointerId !== pointerId || !separator.isConnected) return;
      dragX.current = e.clientX;
      paint(previewWidth());
    };
    const cancel = () => {
      if (separator.isConnected) paint(currentWidth);
      setDrag(null);
    };
    const onEnd = (e: PointerEvent) => {
      if (e.pointerId !== pointerId) return;
      if (e.type === "pointercancel") return cancel();
      if (separator.isConnected) commitWidth(target, currentWidth, previewWidth());
      setDrag(null);
    };
    window.addEventListener("blur", cancel);
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onEnd);
    window.addEventListener("pointercancel", onEnd);
    return () => {
      window.removeEventListener("blur", cancel);
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onEnd);
      window.removeEventListener("pointercancel", onEnd);
    };
  }, [drag, dragMin, dragMax, currentWidth, commitWidth]);

  return {
    centerRowRef,
    panelOverlay,
    panelRange,
    sidebarRange,
    panelWidth,
    panelCollapsed,
    togglePanelCollapsed,
    panelTab,
    setPanelTab,
    sidebarCollapsed,
    toggleSidebarCollapsed,
    collapseSidebarOnMobile,
    sidebarWidth,
    dragging: drag?.target ?? null,
    handleResizeStart,
    handleResizeKeyDown,
    panelRef,
    panelHeaderRef,
    sidebarRef,
    sidebarResizerRef,
  };
}
