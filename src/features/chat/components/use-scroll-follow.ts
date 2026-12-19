import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  type MutableRefObject,
  type RefObject,
} from "react";
import type { Message } from "@/lib/ipc";

/** Distance from the scroll tail within which the user counts as "at bottom". */
const BOTTOM_THRESHOLD_PX = 100;

/** Momentum keeps firing scroll events after the finger lifts; hold the touch
 *  intent window open this long past the last one so the resting position is
 *  what decides follow vs. pause. */
const TOUCH_IDLE_MS = 150;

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

/** Whether the timeline should (re)pin to the latest message right now.
 *
 *  A fresh send is the one moment the viewport belongs at the tail: the user
 *  asked for a prompt there, so a deliberate history-browsing pause is
 *  overridden. Without a send, only an at-bottom viewport the user has not
 *  paused follows — scrolling up to read history is never yanked back. */
export function shouldReturnToTail({
  justSent,
  atBottom,
  userPaused,
}: {
  justSent: boolean;
  atBottom: boolean;
  userPaused: boolean;
}): boolean {
  return justSent || (atBottom && !userPaused);
}

/** Smooth edge jumps become instant jumps for motion-sensitive users. */
export function prefersReducedMotion(): boolean {
  return (
    typeof window !== "undefined"
    && typeof window.matchMedia === "function"
    && window.matchMedia("(prefers-reduced-motion: reduce)").matches
  );
}

/** Stick-to-bottom intent model (ported from the reference chat UI): wheel-up
 * pauses following, scrolling back down to the bottom resumes it; programmatic
 * scrolls are tagged and ignored. */
export function useScrollFollow({
  scrollRef,
}: {
  scrollRef: RefObject<HTMLDivElement | null>;
}): ScrollFollow {
  // Sampling geometry at content-change time misfires in a virtualized
  // list: a freshly mounted tool row still has the estimated height,
  // so scrollHeight is stale and a "near bottom" check reads wrong. Track
  // user intent instead: wheel-up pauses following, scrolling back down to
  // the bottom resumes it; programmatic scrolls are tagged and ignored.
  const atBottomRef = useRef(true);
  const userPausedRef = useRef(false);
  const autoScrollingRef = useRef(false);
  // down until it settles, or one stream flush mid-animation would hard-jump
  // the viewport and cut the transition short.
  const smoothPinRef = useRef(false);
  const smoothPinTokenRef = useRef(0);
  const smoothPinTimerRef = useRef<number | null>(null);

  const isFollowing = useCallback(
    () => atBottomRef.current && !userPausedRef.current,
    [],
  );

  const cancelSmoothPin = useCallback(() => {
    smoothPinTokenRef.current += 1;
    smoothPinRef.current = false;
    if (smoothPinTimerRef.current !== null) {
      clearTimeout(smoothPinTimerRef.current);
      smoothPinTimerRef.current = null;
    }
  }, []);

  // Pin by scrollTop, not scrollToIndex: index alignment recomputes offsets
  // from the virtualizer's measured sizes, so rows whose height is still
  // settling (live growth, tool rows measuring in) made the viewport jump.
  const scrollToBottom = useCallback(() => {
    const el = scrollRef.current;
    if (!el) return;
    // A user-initiated smooth slide owns the viewport until it settles.
    if (smoothPinRef.current) return;
    autoScrollingRef.current = true;
    el.scrollTop = el.scrollHeight - el.clientHeight;
    requestAnimationFrame(() => {
      autoScrollingRef.current = false;
    });
  }, [scrollRef]);
  const restoreScrollTop = useCallback(
    (top: number) => {
      const el = scrollRef.current;
      if (!el) return;
      cancelSmoothPin();
      autoScrollingRef.current = true;
      el.scrollTop = Math.max(0, top);
      requestAnimationFrame(() => {
        autoScrollingRef.current = false;
      });
    },
    [cancelSmoothPin, scrollRef],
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
  }, [cancelSmoothPin, scrollToBottom]);
  // Floating-control jump: wheel up asks for "top", wheel down for "bottom".
  // Both glide; the bottom leg clears the wheel-up pause so the pin effects
  // keep following afterwards, then hard-pins once the glide settles so
  // content that grew mid-animation still lands on the true tail.
  const scrollToEdge = useCallback(
    (edge: ScrollEdge) => {
      const el = scrollRef.current;
      if (!el) return;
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
      smoothPinRef.current = true;
      const token = smoothPinTokenRef.current;
      el.scrollTo({ top, behavior: "smooth" });
      const finish = () => {
        el.removeEventListener("scrollend", finish);
        if (token !== smoothPinTokenRef.current) return;
        cancelSmoothPin();
        // A wheel-up mid-slide is the user taking over; don't yank them back.
        if (userPausedRef.current) return;
        scrollToBottom();
      };
      el.addEventListener("scrollend", finish, { once: true });
      // scrollend is missing on older WebKit (and in jsdom): time-box the
      // settle by distance, like the reference client does.
      smoothPinTimerRef.current = window.setTimeout(
        finish,
        Math.min(1000, Math.max(350, Math.round((top - el.scrollTop) * 0.55))),
      );
    },
    [scrollRef, cancelSmoothPin, scrollToBottom],
  );

  useEffect(() => {
    const el = scrollRef.current;
    if (!el) return;
    const distanceFromBottom = () =>
      el.scrollHeight - el.scrollTop - el.clientHeight;

    // Only a scrollbar drag counts as scroll-event intent: the virtualizer's
    // measurement compensation also moves scrollTop (untagged), and reading
    // those programmatic shifts as intent silently unfollowed the tail right
    // after opening a session. Wheel pause/resume stays in the wheel handler.
    let scrollbarDrag = false;
    // Touch (the web-remote UI on a phone) produces neither wheel deltas nor
    // a scrollbar press, so without this branch the follow state stayed at
    // its initial "at bottom" forever and every append, stream flush and row
    // re-measurement yanked the viewport back to the tail while the user was
    // reading history. A touch drag IS user intent, and its direction carries
    // the same meaning as a wheel delta.
    let touchIntent = false;
    let touchIdle = 0;
    let lastScrollTop = el.scrollTop;
    const isTouch = (e: PointerEvent) =>
      e.pointerType === "touch" || e.pointerType === "pen";
    const clearTouchIdle = () => {
      clearTimeout(touchIdle);
      touchIdle = 0;
    };
    const armTouchIdle = () => {
      clearTouchIdle();
      touchIdle = window.setTimeout(() => {
        touchIdle = 0;
        touchIntent = false;
      }, TOUCH_IDLE_MS);
    };
    const handlePointerDown = (e: PointerEvent) => {
      if (isTouch(e)) {
        clearTouchIdle();
        touchIntent = true;
        lastScrollTop = el.scrollTop;
        return;
      }
      // Scrollbar chrome sits outside the padding box: a press with offsets
      // beyond clientWidth/clientHeight landed on the track or thumb.
      scrollbarDrag = e.offsetX > el.clientWidth || e.offsetY > el.clientHeight;
    };
    const endPointerDrag = (e: PointerEvent) => {
      // Lifting the finger does not end the gesture: momentum scrolling is
      // still the user's, so the window closes on scroll idle instead.
      if (isTouch(e)) {
        if (touchIntent) armTouchIdle();
        return;
      }
      scrollbarDrag = false;
    };

    let scrollRaf = 0;
    const handleScroll = () => {
      if (scrollRaf) return;
      scrollRaf = requestAnimationFrame(() => {
        scrollRaf = 0;
        // Programmatic pins must not read as user intent.
        if (autoScrollingRef.current) return;
        // Touch drag and its momentum tail: up pauses following, back down to
        // the bottom resumes it. Checked before the pause early-return so a
        // finger can undo its own pause, and gated on direction so the
        // virtualizer's measurement compensation cannot silently re-follow.
        if (touchIntent) {
          armTouchIdle();
          const top = el.scrollTop;
          const delta = top - lastScrollTop;
          lastScrollTop = top;
          if (delta < 0) {
            userPausedRef.current = true;
            atBottomRef.current = false;
          } else if (delta > 0 && distanceFromBottom() < BOTTOM_THRESHOLD_PX) {
            userPausedRef.current = false;
            atBottomRef.current = true;
          }
          return;
        }
        // An explicit wheel-up pause is cleared only by the wheel handler,
        // otherwise a scroll event from that same gesture (still within the
        // threshold) would immediately un-pause.
        if (userPausedRef.current) return;
        if (!scrollbarDrag) return;
        atBottomRef.current = distanceFromBottom() < BOTTOM_THRESHOLD_PX;
      });
    };

    // Wheel deltas are always user-initiated: up pauses following, down to
    // the bottom resumes it.
    let wheelRaf = 0;
    const resumeIfNearBottom = () => {
      if (distanceFromBottom() >= BOTTOM_THRESHOLD_PX) return false;
      userPausedRef.current = false;
      atBottomRef.current = true;
      return true;
    };
    const handleWheel = (e: WheelEvent) => {
      if (!e.deltaY) return;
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

    el.addEventListener("scroll", handleScroll, { passive: true });
    el.addEventListener("wheel", handleWheel, { passive: true });
    el.addEventListener("pointerdown", handlePointerDown, { passive: true });
    window.addEventListener("pointerup", endPointerDrag);
    window.addEventListener("pointercancel", endPointerDrag);
    return () => {
      el.removeEventListener("scroll", handleScroll);
      el.removeEventListener("wheel", handleWheel);
      el.removeEventListener("pointerdown", handlePointerDown);
      window.removeEventListener("pointerup", endPointerDrag);
      window.removeEventListener("pointercancel", endPointerDrag);
      if (scrollRaf) cancelAnimationFrame(scrollRaf);
      if (wheelRaf) cancelAnimationFrame(wheelRaf);
      clearTouchIdle();
      // Invalidate a glide still in flight so its settle cannot pin after unmount.
      cancelSmoothPin();
    };
  }, [scrollRef, cancelSmoothPin, isFollowing]);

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
  turnStartedAt,
  atBottomRef,
  userPausedRef,
  isFollowing,
  scrollToBottom,
  resumeFollow,
}: {
  scrollRef: RefObject<HTMLDivElement | null>;
  count: number;
  items: Message[];
  streaming: boolean;
  /** The session's turn start: a send stamps it, settling clears it. */
  turnStartedAt: number | null;
  atBottomRef: MutableRefObject<boolean>;
  userPausedRef: MutableRefObject<boolean>;
  isFollowing: () => boolean;
  scrollToBottom: () => void;
  resumeFollow: () => void;
}) {
  // Scroll to bottom when switching sessions (new page loaded), when a new
  // message is appended while following the tail, or when sending (the one
  // moment the viewport returns to the latest message even if the user was
  // reading history).
  const lastCountRef = useRef(0);
  const lastTurnStartRef = useRef<number | null | undefined>(undefined);
  useLayoutEffect(() => {
    const startedAt = turnStartedAt ?? null;
    // `undefined` is the first observation, not a send: a cold mount into a
    // live turn lands on the tail through the switch branch below.
    const justSent =
      lastTurnStartRef.current !== undefined
      && startedAt !== null
      && startedAt !== lastTurnStartRef.current;
    lastTurnStartRef.current = startedAt;
    if (!scrollRef.current || count === 0) {
      lastCountRef.current = count;
      return;
    }
    const grew = count > lastCountRef.current;
    const switched = lastCountRef.current === 0;
    lastCountRef.current = count;
    if (switched) {
      scrollToBottom();
      return;
    }
    if (!grew && !justSent) return;
    if (
      !shouldReturnToTail({
        justSent,
        atBottom: atBottomRef.current,
        userPaused: userPausedRef.current,
      })
    ) {
      return;
    }
    // A send also clears the browsing pause, so the reply keeps following.
    if (justSent) resumeFollow();
    else scrollToBottom();
  }, [
    count,
    turnStartedAt,
    atBottomRef,
    userPausedRef,
    scrollToBottom,
    resumeFollow,
    scrollRef,
  ]);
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
    observer.observe(inner);
    return () => {
      observer.disconnect();
    };
  }, [isFollowing, scrollToBottom, scrollRef]);
}
