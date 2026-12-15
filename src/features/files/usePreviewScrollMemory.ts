import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  forgetPreviewScroll,
  recallPreviewScroll,
  rememberPreviewScroll,
} from "./preview-scroll-memory";

/**
 * Keeps one scroll offset per open Markdown preview and restores it when the
 * file tab becomes visible again. Inactive file tabs stay mounted but their
 * keep-alive surface collapses the preview's scroll box, which resets
 * `scrollTop` to 0 (see ChatCenterPane's SurfaceItem) — so the offset has to
 * be remembered while the tab is still visible and written back afterwards.
 *
 * Returns the callback ref for the preview's scroll container.
 */
export function usePreviewScrollMemory(
  path: string,
  active: boolean,
  suspended: boolean,
): (node: HTMLDivElement | null) => void {
  const [node, setNode] = useState<HTMLDivElement | null>(null);
  const visibleRef = useRef(active);

  useLayoutEffect(() => {
    visibleRef.current = active;
  }, [active]);

  // Only the visible tab may record: hiding it clamps scrollTop to 0.
  useEffect(() => {
    if (!node) return;
    const remember = () => {
      if (visibleRef.current) rememberPreviewScroll(path, node.scrollTop);
    };
    node.addEventListener("scroll", remember, { passive: true });
    return () => node.removeEventListener("scroll", remember);
  }, [node, path]);

  // Forget when the editor remounts (reload / close) or its path changes.
  useEffect(() => () => forgetPreviewScroll(path), [path]);

  useLayoutEffect(() => {
    if (!node || !active || suspended) return;
    const target = recallPreviewScroll(path);
    if (target === undefined || target <= 0) return;
    const apply = () => {
      node.scrollTop = target;
      return Math.abs(node.scrollTop - target) < 1;
    };
    if (apply()) return;
    // The content can still be settling (deferred Streamdown render, images).
    // Retry as its height grows and stop on the first successful write.
    const content = node.firstElementChild;
    const observer =
      typeof ResizeObserver === "undefined" || !content
        ? null
        : new ResizeObserver(() => {
            if (apply()) observer?.disconnect();
          });
    observer?.observe(content!);
    let remaining = 120;
    let raf = requestAnimationFrame(function retry() {
      if (apply()) {
        observer?.disconnect();
        return;
      }
      remaining -= 1;
      if (remaining > 0) raf = requestAnimationFrame(retry);
    });
    return () => {
      observer?.disconnect();
      cancelAnimationFrame(raf);
    };
  }, [node, active, suspended, path]);

  return setNode;
}
