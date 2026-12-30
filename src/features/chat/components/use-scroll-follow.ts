import { useCallback, useEffect, useLayoutEffect, useRef, type MutableRefObject, type RefObject } from "react";
import type { Message } from "@/lib/ipc";

/** Distance from the scroll tail within which the user counts as "at bottom". */
const BOTTOM_THRESHOLD_PX = 100;

/** Momentum keeps firing scroll events after the finger lifts; hold the touch
 *  intent window open this long past the last one so the resting position is
 *  what decides follow vs. pause. */
const SCROLL_IDLE_MS = 150;

/** Tail-follow state and controls shared by the timeline's scroll consumers:
 *  the pin effects, the anchor rail and the floating edge-jump control. */
export type ScrollEdge = "top" | "bottom";

export interface ScrollFollow {
  /** Whether the viewport currently sits at the tail. */
  atBottomRef: MutableRefObject<boolean>;
  /** Set when the user deliberately scrolled away from the tail. */
  userPausedRef: MutableRefObject<boolean>;
  isFollowing: () => boolean;
  scrollToBottom: () => void;
  /** Restore an exact scrollTop programmatically without tripping user intent. */
  restoreScrollTop: (top: number) => void;
  /** Instant resume + pin (programmatic channel: send, fixtures) — no glide. */
  resumeFollow: () => void;
  /** User-initiated edge jump from the floating control; both legs glide. */
  scrollToEdge: (edge: ScrollEdge) => void;
}

/** Smooth edge jumps become instant jumps for motion-sensitive users. */
export function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined"
    && typeof window.matchMedia === "function"
    && window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

type Viewport = RefObject<HTMLDivElement | null>;
type ScrollIntent = Pick<ScrollFollow, "userPausedRef" | "atBottomRef" | "isFollowing"> & {
  lastScrollTop: MutableRefObject<number>;
  onNavigate?: () => void;
};

// The cleanup function's identity also serves as this glide's token. A late
// scrollend or timeout must never settle a more recent jump.
function useSmoothPin() {
  const smoothPinRef = useRef<(() => void) | null>(null);
  const cancelSmoothPin = useCallback(() => {
    const cleanup = smoothPinRef.current;
    smoothPinRef.current = null;
    cleanup?.();
  }, []);
  const glideToBottom = useCallback((el: HTMLDivElement, top: number, settle: () => void) => {
    let timer: number | null = null;
    const cleanup = () => {
      el.removeEventListener("scrollend", finish);
      if (timer !== null) clearTimeout(timer);
    };
    const finish = () => {
      if (smoothPinRef.current !== cleanup) return;
      cancelSmoothPin();
      settle();
    };
    smoothPinRef.current = cleanup;
    el.scrollTo({ top, behavior: "smooth" });
    if (smoothPinRef.current !== cleanup) return;
    el.addEventListener("scrollend", finish, { once: true });
    // scrollend is missing on older WebKit (and in jsdom): time-box the
    // settle by distance, like the reference client does.
    timer = window.setTimeout(
      finish,
      Math.min(1000, Math.max(350, Math.round((top - el.scrollTop) * 0.55))),
    );
  }, [cancelSmoothPin]);
  return { smoothPinRef, cancelSmoothPin, glideToBottom };
}

function useScrollCommands(
  scrollRef: Viewport,
  { userPausedRef, atBottomRef, lastScrollTop, onNavigate }: ScrollIntent,
) {
  const { smoothPinRef, cancelSmoothPin, glideToBottom } = useSmoothPin();
  // Pin by scrollTop, not scrollToIndex: index alignment recomputes offsets
  // from the virtualizer's measured sizes, so rows whose height is still
  // settling (live growth, tool rows measuring in) made the viewport jump.
  const scrollToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    // A user-initiated smooth slide owns the viewport until it settles.
    if (smoothPinRef.current) return;
    el.scrollTop = el.scrollHeight - el.clientHeight;
    lastScrollTop.current = el.scrollTop;
  }, [scrollRef, smoothPinRef, lastScrollTop]);
  const restoreScrollTop = useCallback(
    (top: number) => {
      const el = scrollRef.current;
      if (!el) return;
      cancelSmoothPin();
      el.scrollTop = Math.max(0, top);
      lastScrollTop.current = el.scrollTop;
    },
    [cancelSmoothPin, scrollRef, lastScrollTop],
  );
  // Explicit instant jump-to-bottom: clears the wheel-up pause so the pin
  // effects keep following afterwards. The user-facing glide lives in
  // scrollToEdge; programmatic callers (send, browser fixtures) want the
  // viewport on the tail immediately.
  const resumeFollow = useCallback(() => {
    cancelSmoothPin();
    userPausedRef.current = false;
    atBottomRef.current = true;
    scrollToBottom();
  }, [cancelSmoothPin, scrollToBottom, userPausedRef, atBottomRef]);
  // Floating-control jump: wheel up asks for "top", wheel down for "bottom".
  // Both glide; the bottom leg clears the wheel-up pause so the pin effects
  // keep following afterwards, then hard-pins once the glide settles so
  // content that grew mid-animation still lands on the true tail.
  const scrollToEdge = useCallback(
    (edge: ScrollEdge) => {
      const el = scrollRef.current;
      if (!el) return;
      onNavigate?.();
      cancelSmoothPin();
      if (edge === "top") {
        userPausedRef.current = true;
        atBottomRef.current = false;
        if (prefersReducedMotion()) el.scrollTop = 0;
        else el.scrollTo({ top: 0, behavior: "smooth" });
        return;
      }
      userPausedRef.current = false;
      atBottomRef.current = true;
      const top = Math.max(0, el.scrollHeight - el.clientHeight);
      // Already at the tail (or nothing to scroll): a hard pin is the same frame.
      if (prefersReducedMotion() || top - el.scrollTop <= 4) {
        scrollToBottom();
        return;
      }
      glideToBottom(el, top, () => {
        // A wheel-up mid-slide is the user taking over.
        if (!userPausedRef.current) scrollToBottom();
      });
    },
    [scrollRef, cancelSmoothPin, scrollToBottom, onNavigate, glideToBottom, userPausedRef, atBottomRef],
  );
  return { scrollToBottom, restoreScrollTop, resumeFollow, scrollToEdge, cancelSmoothPin };
}

function isScrollKey(e: KeyboardEvent) {
  if (e.defaultPrevented || e.isComposing || e.altKey || e.ctrlKey || e.metaKey) return false;
  if (!["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "].includes(e.key)) return false;
  const target = e.target;
  if (target instanceof HTMLElement) {
    if (target.isContentEditable || target.closest("input, textarea, select, [role=textbox]")) return false;
    if (e.key === " " && target.closest("button, [role=button]")) return false;
  }
  return true;
}

function distanceFromBottom(el: HTMLDivElement) {
  return el.scrollHeight - el.scrollTop - el.clientHeight;
}

function createGestureHandlers(
  el: HTMLDivElement, { userPausedRef, atBottomRef, lastScrollTop, onNavigate }: ScrollIntent,
  resumeFollow: () => void,
) {
  // Virtualizer compensation also moves scrollTop. Only interpret a scroll
  // event during a known user gesture. Wheel intent is handled separately.
  let scrollbarDrag = false;
  // Touch (the web-remote UI on a phone) produces neither wheel deltas nor
  // a scrollbar press, so without this branch the follow state stayed at
  // its initial "at bottom" forever and every append, stream flush and row
  // re-measurement yanked the viewport back to the tail while the user was
  // reading history. A touch drag IS user intent, and its direction carries
  // the same meaning as a wheel delta.
  let trackedGesture: "touch" | "keyboard" | null = null;
  let endTarget: number | null = null;
  let gestureIdle = 0;
  const isTouch = (e: PointerEvent) =>
    e.pointerType === "touch" || e.pointerType === "pen";
  const clearGestureIdle = () => {
    clearTimeout(gestureIdle);
    gestureIdle = 0;
  };
  const armGestureIdle = () => {
    clearGestureIdle();
    gestureIdle = window.setTimeout(() => {
      gestureIdle = 0;
      trackedGesture = null;
    }, SCROLL_IDLE_MS);
  };
  const handleKeyDown = (e: KeyboardEvent) => {
    if (!isScrollKey(e)) return;
    // Only movement of the timeline counts. A code block may consume the
    // key itself, and Page Up/Down can animate over several frames.
    // Chromium animates End to the offset at keydown. Virtual rows can
    // measure taller while it glides, leaving that target above the tail.
    endTarget = e.key === "End" ? el.scrollHeight - el.clientHeight : null;
    trackedGesture = "keyboard";
    lastScrollTop.current = el.scrollTop;
    armGestureIdle();
  };
  const handlePointerDown = (e: PointerEvent) => {
    if (isTouch(e)) {
      clearGestureIdle();
      trackedGesture = "touch";
      lastScrollTop.current = el.scrollTop;
      return;
    }
    // Scrollbar chrome sits outside the padding box: a press with offsets
    // beyond clientWidth/clientHeight landed on the track or thumb.
    scrollbarDrag = e.target === el && (e.offsetX >= el.clientWidth || e.offsetY >= el.clientHeight);
    if (scrollbarDrag) {
      trackedGesture = null;
      lastScrollTop.current = el.scrollTop;
    }
  };
  const handleScroll = () => {
    if (!trackedGesture && !scrollbarDrag) return;
    const top = el.scrollTop;
    const delta = top - lastScrollTop.current;
    lastScrollTop.current = top;
    if (delta === 0) return;
    if (trackedGesture) armGestureIdle();
    onNavigate?.();
    if (delta < 0) {
      userPausedRef.current = true;
      atBottomRef.current = false;
    } else if (trackedGesture === "keyboard" && endTarget !== null && top >= endTarget - 1) {
      trackedGesture = null;
      clearGestureIdle();
      resumeFollow();
    } else if (distanceFromBottom(el) < BOTTOM_THRESHOLD_PX) {
      // The drag/key can bring us back even if a wheel caused the pause.
      userPausedRef.current = false;
      atBottomRef.current = true;
    }
  };
  const endPointerDrag = (e: PointerEvent) => {
    // Lifting the finger does not end the gesture: momentum scrolling is
    // still the user's, so the window closes on scroll idle instead.
    if (isTouch(e)) {
      if (trackedGesture === "touch") armGestureIdle();
      return;
    }
    if (scrollbarDrag) handleScroll();
    scrollbarDrag = false;
  };
  const stopTracking = () => { trackedGesture = null; };
  return { handleKeyDown, handlePointerDown, handleScroll, endPointerDrag, stopTracking, clearGestureIdle };
}

function createWheelHandler(
  el: HTMLDivElement, { userPausedRef, atBottomRef, onNavigate, isFollowing }: ScrollIntent,
  stopTracking: () => void,
) {
  // Wheel deltas are always user-initiated: up pauses following, down to
  // the bottom resumes it.
  let wheelRaf = 0;
  const resumeIfNearBottom = () => {
    if (distanceFromBottom(el) >= BOTTOM_THRESHOLD_PX) return false;
    userPausedRef.current = false;
    atBottomRef.current = true;
    return true;
  };
  const handleWheel = (e: WheelEvent) => {
    if (!e.deltaY) return;
    onNavigate?.();
    stopTracking();
    if (wheelRaf) {
      cancelAnimationFrame(wheelRaf);
      wheelRaf = 0;
    }
    if (e.deltaY < 0) {
      userPausedRef.current = true;
      atBottomRef.current = false;
    } else if (!isFollowing() && !resumeIfNearBottom()) {
      // A passive wheel event may arrive after the browser reached the
      // tail but before a remounted reply increases scrollHeight. Honor
      // that position immediately. Check again if scrolling comes later.
      wheelRaf = requestAnimationFrame(() => {
        wheelRaf = 0;
        resumeIfNearBottom();
      });
    }
  };
  const cancelWheel = () => {
    if (wheelRaf) cancelAnimationFrame(wheelRaf);
  };
  return { handleWheel, cancelWheel };
}

/** Stick-to-bottom intent model (ported from the reference chat UI): wheel-up
 * pauses following, scrolling back down to the bottom resumes it; programmatic
 * pins update the baseline without changing intent. */
export function useScrollFollow({
  scrollRef,
  onNavigate,
}: {
  onNavigate?: () => void;
  scrollRef: RefObject<HTMLDivElement | null>;
}): ScrollFollow {
  // Sampling geometry at content-change time misfires in a virtualized
  // list: a freshly mounted tool row still has the estimated height,
  // so scrollHeight is stale and a "near bottom" check reads wrong. Track
  // user intent instead: wheel-up pauses following, scrolling back down to
  // the bottom resumes it; programmatic pins reset the gesture baseline.
  const atBottomRef = useRef(true);
  const userPausedRef = useRef(false);
  // Use the actual programmatic landing position as the gesture baseline.
  // Ignoring a whole frame would also discard a newer Page Up or touch drag.
  const lastScrollTop = useRef(0);
  const isFollowing = useCallback(
    () => atBottomRef.current && !userPausedRef.current,
    [],
  );

  const intent = { userPausedRef, atBottomRef, lastScrollTop, isFollowing, onNavigate };
  const { scrollToBottom, restoreScrollTop, resumeFollow, scrollToEdge, cancelSmoothPin } =
    useScrollCommands(scrollRef, intent);
  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const state = { userPausedRef, atBottomRef, lastScrollTop, isFollowing, onNavigate };
    const { handleKeyDown, handlePointerDown, handleScroll, endPointerDrag, stopTracking, clearGestureIdle } =
      createGestureHandlers(el, state, resumeFollow);
    const { handleWheel, cancelWheel } = createWheelHandler(el, state, stopTracking);

    el.addEventListener("keydown", handleKeyDown);
    el.addEventListener("scroll", handleScroll, { passive: true });
    el.addEventListener("wheel", handleWheel, { passive: true });
    el.addEventListener("pointerdown", handlePointerDown, { passive: true });
    window.addEventListener("pointerup", endPointerDrag);
    window.addEventListener("pointercancel", endPointerDrag);
    return () => {
      el.removeEventListener("keydown", handleKeyDown);
      el.removeEventListener("scroll", handleScroll);
      el.removeEventListener("wheel", handleWheel);
      el.removeEventListener("pointerdown", handlePointerDown);
      window.removeEventListener("pointerup", endPointerDrag);
      window.removeEventListener("pointercancel", endPointerDrag);
      cancelWheel();
      clearGestureIdle();
      // Invalidate a glide still in flight so its settle cannot pin after unmount.
      cancelSmoothPin();
    };
  }, [scrollRef, cancelSmoothPin, isFollowing, onNavigate, resumeFollow]);

  return {
    atBottomRef,
    userPausedRef,
    isFollowing,
    scrollToBottom,
    restoreScrollTop,
    resumeFollow,
    scrollToEdge,
  };
}

/** Keep the tail pinned while content grows: on append (when following), on
 * every stream flush, and on late row re-measurements that grow the virtual
 * total height after the append effects already ran. */
export function useTailPin({
  scrollRef,
  count,
  items,
  streaming,
  isFollowing,
  scrollToBottom,
}: {
  scrollRef: RefObject<HTMLDivElement | null>;
  count: number;
  items: Message[];
  streaming: boolean;
  isFollowing: () => boolean;
  scrollToBottom: () => void;
}) {
  // Scroll to bottom when switching sessions (new page loaded) or when a new
  // message is appended while following the tail.
  const lastCountRef = useRef(0);
  useLayoutEffect(() => {
    if (!scrollRef.current || count === 0) return;
    const grew = count > lastCountRef.current;
    const switched = lastCountRef.current === 0;
    if (switched || (grew && isFollowing())) {
      scrollToBottom();
    }
    lastCountRef.current = count;
  }, [count, isFollowing, scrollToBottom, scrollRef]);
  // Keep the tail pinned while stream rows grow, if the user is at bottom.
  // `items` changes identity on every flush, so this tracks both thinking
  // and text growth.
  useLayoutEffect(() => {
    if (!scrollRef.current || !streaming || !isFollowing()) return;
    scrollToBottom();
  }, [items, streaming, count, isFollowing, scrollToBottom, scrollRef]);

  // Rows re-measure after mount (tool calls render taller than the 72px
  // estimate); each measurement grows the virtual total height after the
  // count/items effects above already ran. Follow those late size changes
  // so the tail stays pinned while tools appear.
  useLayoutEffect(() => {
    const el = scrollRef.current;
    const inner = el?.querySelector<HTMLElement>("[data-virtual-inner]");
    if (!el || !inner || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      if (isFollowing()) scrollToBottom();
    });
    // A new queue card shrinks the viewport without changing any message.
    observer.observe(el);
    observer.observe(inner);
    return () => {
      observer.disconnect();
    };
  }, [isFollowing, scrollToBottom, scrollRef]);
}
