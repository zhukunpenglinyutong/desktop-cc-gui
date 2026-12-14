import { useEffect, type RefObject } from "react";

/** Prefetch older history when the top sentinel comes into range.
 * The virtualizer preserves the viewport by row key when the page lands. */
export function useLoadEarlier({
  scrollRef,
  visible,
  nextBefore,
  onLoadEarlier,
}: {
  scrollRef: RefObject<HTMLDivElement | null>;
  visible: boolean;
  nextBefore: number | null;
  onLoadEarlier: () => void;
}) {
  useEffect(() => {
    if (!visible || !nextBefore) return;
    const el = scrollRef.current;
    const sentinel = el?.querySelector("[data-sentinel]");
    if (!el || !sentinel) return;
    const observer = new IntersectionObserver(
      ([entry]) => {
        if (entry?.isIntersecting) onLoadEarlier();
      },
      { root: el, rootMargin: "400px 0px 0px 0px" },
    );
    observer.observe(sentinel);
    return () => observer.disconnect();
  }, [nextBefore, onLoadEarlier, scrollRef, visible]);
}
