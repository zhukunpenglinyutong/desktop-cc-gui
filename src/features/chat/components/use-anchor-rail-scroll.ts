import { useCallback, useLayoutEffect, useRef, useState, type MutableRefObject, type RefObject } from "react";
import type { Virtualizer } from "@tanstack/react-virtual";
import type { AnchorRow } from "./timeline-anchors";

type TurnJump = { id: string; rowIndex: number; behavior: ScrollBehavior };

function hasReachedTurn(
  virtualizer: Virtualizer<HTMLDivElement, Element>,
  viewport: HTMLDivElement,
  rowIndex: number,
): boolean {
  const target = virtualizer.getOffsetForIndex(rowIndex, "start");
  return !target || Math.abs(viewport.scrollTop - target[0]) <= 1;
}

/** Both timeline navigators follow the same virtual rows, including user
 * prompts whose DOM nodes are outside the rendered window. */
export function useAnchorRailScroll({
  scrollRef,
  anchors,
  virtualizer,
  rowCount,
  visible,
  atBottomRef,
  userPausedRef,
}: {
  scrollRef: RefObject<HTMLDivElement | null>;
  anchors: readonly Pick<AnchorRow, "id" | "rowIndex">[];
  virtualizer: Virtualizer<HTMLDivElement, Element>;
  rowCount: number;
  visible: boolean;
  atBottomRef: MutableRefObject<boolean>;
  userPausedRef: MutableRefObject<boolean>;
}) {
  const [activeAnchorId, setActiveAnchorId] = useState<string | null>(null);
  const pendingJumpRef = useRef<TurnJump | null>(null);

  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!visible) {
      // Stop an in-flight glide before keep-alive saves the scroll position.
      if (el && pendingJumpRef.current) {
        virtualizer.scrollToOffset(el.scrollTop, { behavior: "instant" });
      }
      pendingJumpRef.current = null;
      return;
    }
    if (!el || anchors.length === 0) {
      pendingJumpRef.current = null;
      setActiveAnchorId(null);
      return;
    }
    // An earlier page can arrive while a native smooth scroll is still
    // using its original index. Resolve the same prompt in the new rows.
    const jump = pendingJumpRef.current;
    if (jump) {
      const row = anchors.find((anchor) => anchor.id === jump.id);
      if (!row) pendingJumpRef.current = null;
      else if (row.rowIndex !== jump.rowIndex) {
        jump.rowIndex = row.rowIndex;
        virtualizer.scrollToIndex(row.rowIndex, { align: "start", behavior: jump.behavior });
      }
    }

    const clearJump = () => { pendingJumpRef.current = null; };
    let raf = 0;
    const update = () => {
      raf = 0;
      const pending = pendingJumpRef.current;
      if (pending && hasReachedTurn(virtualizer, el, pending.rowIndex)) clearJump();
      if (el.scrollHeight - el.scrollTop - el.clientHeight <= 1) {
        setActiveAnchorId(anchors[anchors.length - 1].id);
        return;
      }
      const anchorY = el.scrollTop + Math.min(96, el.clientHeight * 0.32);
      let rowIndex = 0;
      for (const item of virtualizer.getVirtualItems()) {
        if (item.start <= anchorY) rowIndex = item.index;
        else break;
      }
      let next = anchors[0].id;
      for (const anchor of anchors) {
        if (anchor.rowIndex <= rowIndex) next = anchor.id;
        else break;
      }
      setActiveAnchorId(next);
    };
    const onScroll = () => {
      if (!raf) raf = requestAnimationFrame(update);
    };
    onScroll();
    el.addEventListener("scroll", onScroll, { passive: true });
    const wrapper = el.parentElement;
    wrapper?.addEventListener("wheel", clearJump, { passive: true });
    wrapper?.addEventListener("pointerdown", clearJump, { passive: true });
    wrapper?.addEventListener("keydown", clearJump);
    return () => {
      el.removeEventListener("scroll", onScroll);
      wrapper?.removeEventListener("wheel", clearJump);
      wrapper?.removeEventListener("pointerdown", clearJump);
      wrapper?.removeEventListener("keydown", clearJump);
      if (raf) cancelAnimationFrame(raf);
    };
  }, [anchors, virtualizer, scrollRef, visible]);

  const handleScrollToAnchor = useCallback(
    (anchorId: string, behavior?: ScrollBehavior) => {
      if (!visible) return;
      const anchor = anchors.find((entry) => entry.id === anchorId);
      if (!anchor) return;
      // An explicit TOC jump stays on the prompt, even when it is the last
      // row and the next streaming append would otherwise pull it away.
      const isTail = behavior === undefined && anchor.rowIndex >= rowCount - 1;
      userPausedRef.current = !isTail;
      atBottomRef.current = isTail;
      const el = scrollRef.current;
      pendingJumpRef.current = el && behavior && !hasReachedTurn(virtualizer, el, anchor.rowIndex)
        ? { id: anchorId, rowIndex: anchor.rowIndex, behavior }
        : null;
      setActiveAnchorId(anchorId);
      virtualizer.scrollToIndex(anchor.rowIndex, { align: "start", behavior });
    },
    [anchors, visible, rowCount, virtualizer, scrollRef, atBottomRef, userPausedRef],
  );

  return { activeAnchorId, handleScrollToAnchor };
}
