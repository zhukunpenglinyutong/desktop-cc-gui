import { useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  forgetPreviewScroll,
  recallPreviewScroll,
  rememberPreviewScroll,
} from "./preview-scroll-memory";

// Streamdown's lazy code blocks can replace their estimated heights during
// the first paint of a remounted preview. Let the explicit restore win that
// paint, then give scroll anchoring back to the browser. No later scroll writes.
function restoreOnce(node: HTMLDivElement, top: number) {
  const anchor = node.style.overflowAnchor;
  node.style.overflowAnchor = "none";
  node.scrollTop = top;
  const release = () => {
    node.style.overflowAnchor = anchor;
    frame = null;
  };
  let frame: number | null = requestAnimationFrame(() => {
    frame = requestAnimationFrame(release);
  });
  return () => {
    if (frame === null) return;
    cancelAnimationFrame(frame);
    release();
  };
}

/** Remember the visible Markdown preview while its file tab is open. */
export function usePreviewScrollMemory(
  path: string,
  active: boolean,
  suspended: boolean,
): (node: HTMLDivElement | null) => void {
  const [node, setNode] = useState<HTMLDivElement | null>(null);
  const visibleNode = useRef<HTMLDivElement | null>(null);

  useEffect(() => () => forgetPreviewScroll(path), [path]);

  useLayoutEffect(() => {
    const entering = visibleNode.current !== node;
    visibleNode.current = active ? node : null;
    if (!node || !active) return;

    const remember = () => rememberPreviewScroll(path, node.scrollTop);
    // Prefer the browser's position after reflow. Only restore a reset or
    // remounted preview, never on closing Find. Accept a shorter document's
    // new limit immediately so no later write can undo the reader's scroll.
    const target = entering && !suspended ? recallPreviewScroll(path) : undefined;
    const cleanup = target && node.scrollTop === 0 ? restoreOnce(node, target) : undefined;
    if (target !== undefined) remember();
    node.addEventListener("scroll", remember, { passive: true });
    return () => {
      node.removeEventListener("scroll", remember);
      cleanup?.();
    };
  }, [node, active, suspended, path]);

  return setNode;
}
