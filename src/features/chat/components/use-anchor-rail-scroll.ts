import { useCallback, useLayoutEffect, useRef, useState, type MutableRefObject, type RefObject } from "react";
import type { Virtualizer } from "@tanstack/react-virtual";
import type { AnchorRow } from "./timeline-anchors";

type TurnJump = { rowIndex: number; behavior: ScrollBehavior };

function hasReachedTurn(
  virtualizer: Virtualizer<HTMLDivElement, Element>,
  viewport: HTMLDivElement,
  rowIndex: number,
): boolean {
  const target = virtualizer.getOffsetForIndex(rowIndex, "start");
  return !target || Math.abs(viewport.scrollTop - target[0]) <= 1;
}

type AnchorScrollOptions = {
  scrollRef: RefObject<HTMLDivElement | null>;
  anchors: readonly Pick<AnchorRow, "id" | "rowIndex">[];
  virtualizer: Virtualizer<HTMLDivElement, Element>;
  rowCount: number;
  visible: boolean;
  onNavigate: () => void;
  atBottomRef: MutableRefObject<boolean>;
  userPausedRef: MutableRefObject<boolean>;
};

function visibleAnchorId(
  el: HTMLDivElement, anchors: AnchorScrollOptions["anchors"], virtualizer: AnchorScrollOptions["virtualizer"],
) {
  if (el.scrollHeight - el.scrollTop - el.clientHeight <= 1) return anchors[anchors.length - 1].id;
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
  return next;
}

function observeAnchorScroll(
  el: HTMLDivElement, { anchors, virtualizer }: Pick<AnchorScrollOptions, "anchors" | "virtualizer">,
  pendingJumpRef: MutableRefObject<TurnJump | null>, setActiveAnchorId: (id: string) => void,
  clearTurnSelection: () => void,
) {
  let raf = 0;
  const update = () => {
    raf = 0;
    const pending = pendingJumpRef.current;
    if (pending && hasReachedTurn(virtualizer, el, pending.rowIndex)) pendingJumpRef.current = null;
    setActiveAnchorId(visibleAnchorId(el, anchors, virtualizer));
  };
  const onScroll = () => {
    if (!raf) raf = requestAnimationFrame(update);
  };
  onScroll();
  el.addEventListener("scroll", onScroll, { passive: true });
  const onWheel = (event: WheelEvent) => {
    if (event.deltaY) clearTurnSelection();
  };
  const onPointerDown = (event: PointerEvent) => {
    if (event.target === el && event.offsetX >= el.clientWidth) clearTurnSelection();
  };
  const onKeyDown = (event: KeyboardEvent) => {
    if (["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "].includes(event.key)) clearTurnSelection();
  };
  el.addEventListener("wheel", onWheel, { passive: true });
  el.addEventListener("touchmove", clearTurnSelection, { passive: true });
  el.addEventListener("pointerdown", onPointerDown);
  el.addEventListener("keydown", onKeyDown);
  return () => {
    el.removeEventListener("scroll", onScroll);
    el.removeEventListener("wheel", onWheel);
    el.removeEventListener("touchmove", clearTurnSelection);
    el.removeEventListener("pointerdown", onPointerDown);
    el.removeEventListener("keydown", onKeyDown);
    if (raf) cancelAnimationFrame(raf);
  };
}

/** Both timeline navigators follow the same virtual rows, including user
 * prompts whose DOM nodes are outside the rendered window. */
export function useAnchorRailScroll(options: AnchorScrollOptions) {
  const {
    scrollRef, anchors, onNavigate, virtualizer, rowCount, visible, atBottomRef, userPausedRef,
  } = options;
  const [activeAnchorId, setActiveAnchorId] = useState<string | null>(null);
  // Several turns can share the last reachable scroll offset. Keep the
  // reader's explicit choice separate from the viewport's inferred turn.
  const [selectedTurnId, setSelectedTurnId] = useState<string | null>(null);
  const pendingJumpRef = useRef<TurnJump | null>(null);
  const clearTurnSelection = useCallback(() => {
    pendingJumpRef.current = null;
    setSelectedTurnId(null);
  }, []);

  useLayoutEffect(() => {
    const el = scrollRef.current;
    if (!visible) {
      // Stop an in-flight glide before keep-alive saves the scroll position.
      if (el && pendingJumpRef.current) {
        virtualizer.scrollToOffset(el.scrollTop, { behavior: "instant" });
        clearTurnSelection();
      }
      return;
    }
    if (!el || anchors.length === 0) {
      clearTurnSelection();
      setActiveAnchorId(null);
      return;
    }
    // An earlier page can arrive while a native smooth scroll is still
    // using its original index. Resolve the same prompt in the new rows.
    if (selectedTurnId) {
      const row = anchors.find((anchor) => anchor.id === selectedTurnId);
      const jump = pendingJumpRef.current;
      if (!row) clearTurnSelection();
      else if (jump && row.rowIndex !== jump.rowIndex) {
        jump.rowIndex = row.rowIndex;
        virtualizer.scrollToIndex(row.rowIndex, { align: "start", behavior: jump.behavior });
      }
    }

    return observeAnchorScroll(el, { anchors, virtualizer }, pendingJumpRef, setActiveAnchorId, clearTurnSelection);
  }, [anchors, virtualizer, scrollRef, visible, selectedTurnId, clearTurnSelection]);

  const handleScrollToAnchor = useCallback(
    (anchorId: string, behavior?: ScrollBehavior) => {
      if (!visible) return;
      const anchor = anchors.find((entry) => entry.id === anchorId);
      if (!anchor) return;
      onNavigate();
      // An explicit TOC jump stays on the prompt, even when it is the last
      // row and the next streaming append would otherwise pull it away.
      const isTail = behavior === undefined && anchor.rowIndex >= rowCount - 1;
      userPausedRef.current = !isTail;
      atBottomRef.current = isTail;
      const el = scrollRef.current;
      pendingJumpRef.current = el && behavior && !hasReachedTurn(virtualizer, el, anchor.rowIndex)
        ? { rowIndex: anchor.rowIndex, behavior }
        : null;
      setSelectedTurnId(behavior ? anchorId : null);
      setActiveAnchorId(anchorId);
      virtualizer.scrollToIndex(anchor.rowIndex, { align: "start", behavior });
    },
    [anchors, visible, rowCount, virtualizer, scrollRef, atBottomRef, userPausedRef, onNavigate],
  );

  return { activeAnchorId: selectedTurnId ?? activeAnchorId, handleScrollToAnchor, clearTurnSelection };
}
