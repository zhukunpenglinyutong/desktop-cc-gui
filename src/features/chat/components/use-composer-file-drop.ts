import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { isWeb } from "@/lib/transport";

interface DropOptions {
  /** No active session, or the host opted out: ignore drops entirely. */
  disabled: boolean;
  /** Desktop drop: absolute native paths. */
  onDropPaths?: (paths: string[]) => void;
  /** Web drop: image File blobs (no path available in a browser). */
  onDropFiles?: (files: File[]) => void;
}

interface DropZone {
  element: HTMLDivElement;
  currentOptions: () => DropOptions;
  highlight: (inside: boolean) => void;
}

function containsPosition(element: HTMLDivElement, x: number, y: number) {
  const { left, top, right, bottom } = element.getBoundingClientRect();
  const contains = (x: number, y: number) => x >= left && x <= right && y >= top && y <= bottom;
  // Tauri positions may be logical or physical depending on platform.
  const scale = window.devicePixelRatio || 1;
  return contains(x, y) || (scale !== 1 && contains(x / scale, y / scale));
}

function subscribeNativeDrop({ element, currentOptions, highlight }: DropZone) {
  let unlisten: (() => void) | null = null;
  let disposed = false;
  // The webview can deliver events before the unlisten promise resolves.
  void getCurrentWebview()
    .onDragDropEvent(({ payload }) => {
      if (disposed || currentOptions().disabled) return;
      if (payload.type === "leave") {
        highlight(false);
        return;
      }
      const { x, y } = payload.position;
      const inside = containsPosition(element, x, y);
      if (payload.type !== "drop") {
        highlight(inside);
        return;
      }
      highlight(false);
      if (!inside) return;
      const paths = payload.paths.map((path) => path.trim()).filter(Boolean);
      if (paths.length > 0) currentOptions().onDropPaths?.(paths);
    })
    .then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    })
    .catch((error) => {
      if (!disposed) console.warn("[composer] Failed to subscribe to file drops", error);
    });
  return () => {
    disposed = true;
    unlisten?.();
  };
}

function subscribeWebDrop({ element: el, currentOptions, highlight }: DropZone) {
  // dragenter/dragleave bubble from children; a depth counter keeps the
  // hint from flickering while the pointer moves inside the zone.
  let depth = 0;
  const isFileDrag = (e: DragEvent) =>
    Array.from(e.dataTransfer?.types ?? []).includes("Files");
  const onDragEnter = (e: DragEvent) => {
    if (!isFileDrag(e)) return;
    e.preventDefault();
    depth += 1;
    highlight(true);
  };
  const onDragOver = (e: DragEvent) => {
    // preventDefault is required or the drop event never fires.
    if (isFileDrag(e)) e.preventDefault();
  };
  const onDragLeave = (e: DragEvent) => {
    if (!isFileDrag(e)) return;
    depth = Math.max(0, depth - 1);
    if (depth === 0) highlight(false);
  };
  const onDrop = (e: DragEvent) => {
    if (!isFileDrag(e)) return;
    e.preventDefault();
    depth = 0;
    highlight(false);
    if (currentOptions().disabled) return;
    const images = Array.from(e.dataTransfer?.files ?? []).filter((f) =>
      f.type.startsWith("image/"),
    );
    if (images.length > 0) currentOptions().onDropFiles?.(images);
  };
  el.addEventListener("dragenter", onDragEnter);
  el.addEventListener("dragover", onDragOver);
  el.addEventListener("dragleave", onDragLeave);
  el.addEventListener("drop", onDrop);
  return () => {
    el.removeEventListener("dragenter", onDragEnter);
    el.removeEventListener("dragover", onDragOver);
    el.removeEventListener("dragleave", onDragLeave);
    el.removeEventListener("drop", onDrop);
  };
}

/** Drag OS files onto the chat composer.
 *
 * Desktop: with Tauri's default `dragDropEnabled` the webview never sees
 * HTML5 drops — the window drag-drop stream reports absolute native paths
 * instead, so the same partition as the file picker applies (images become
 * attachments, everything else an @mention at the caret).
 *
 * Web bridge: no native paths exist, so the footer itself takes HTML5 drops
 * and only image File blobs make it through (paste pipeline).
 *
 * Returns the drop-zone ref plus `isDragOver` for the visual hint. */
export function useComposerFileDrop(options: DropOptions): {
  dropRef: RefObject<HTMLDivElement>;
  isDragOver: boolean;
} {
  const dropRef = useRef<HTMLDivElement>(null);
  const [isDragOver, setIsDragOver] = useState(false);

  const latest = useRef(options);
  useLayoutEffect(() => {
    latest.current = options;
  });

  const { disabled } = options;
  useEffect(() => {
    if (disabled) {
      setIsDragOver(false);
      return;
    }
    const element = dropRef.current;
    if (!element) return;
    const subscribe = isWeb ? subscribeWebDrop : subscribeNativeDrop;
    return subscribe({ element, currentOptions: () => latest.current, highlight: setIsDragOver });
  }, [disabled]);

  return { dropRef, isDragOver: !disabled && isDragOver };
}
