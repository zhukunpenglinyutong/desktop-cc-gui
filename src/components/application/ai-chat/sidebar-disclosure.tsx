"use client";

import type { ReactNode } from "react";
import { useLayoutEffect, useRef, useState } from "react";
import { cx } from "@/utils/cx";

/** Sidebar disclosure close animation length. Content unmounts when it ends,
 *  so the next expand remounts thread pagination at page 0. */
const SIDEBAR_COLLAPSE_MS = 300;

function prefersReducedMotion(): boolean {
  return typeof window !== "undefined"
    && typeof window.matchMedia === "function"
    && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

/** Height disclosure shared by the sidebar's expandable regions (repo thread
 *  lists, the WORKTREES group, workspace groups): measured height transitions
 *  grow and shrink the region's real box so the rows below
 *  are pushed smoothly. Content stays mounted until the close animation ends
 *  (instant unmount pops; unmount + opacity fade leaves a compositor ghost),
 *  then drops out of the DOM and the a11y tree. Reduced motion cuts straight
 *  to the end.
 *
 *  `keepMounted` is for regions whose rows must keep their DOM identity —
 *  workspace groups (their row avatars re-decode and flash the folder glyph
 *  when a remount recreates the `<img>`): once shown, the closed rows stay in
 *  the DOM behind `inert` + `aria-hidden`. A group that starts collapsed is
 *  still mounted lazily on its first expand, so never-seen rows cost nothing
 *  at startup. */
export function SidebarDisclosure({
  expanded,
  keepMounted = false,
  as: Tag = "div",
  className,
  children,
}: {
  expanded: boolean;
  keepMounted?: boolean;
  /** Use phrasing content for disclosures inside a session button. */
  as?: "div" | "span";
  className?: string;
  children: ReactNode;
}) {
  const [mounted, setMounted] = useState(expanded);
  const regionRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const previousExpanded = useRef(expanded);
  const transition = useRef<{ start: number; duration: number } | null>(null);
  const reducedMotion = prefersReducedMotion();

  useLayoutEffect(() => {
    const region = regionRef.current!;
    const changed = previousExpanded.current !== expanded;
    previousExpanded.current = expanded;

    // Fully open lists must resize in the same layout as pagination, including
    // nested engine groups. Only pin a pixel height while toggling.
    const settle = () => {
      transition.current = null;
      region.style.transitionDuration = "0ms";
      region.style.height = expanded ? "auto" : "0px";
    };
    if (expanded) setMounted(true);
    if (!changed || reducedMotion) {
      settle();
      if (!expanded && !keepMounted) setMounted(false);
      return;
    }

    const from = region.getBoundingClientRect().height;
    // An inline preview may reserve the first line. Animating below its CSS
    // minimum would make the visible part of the collapse finish too early.
    const to = expanded
      ? contentRef.current!.scrollHeight
      : parseFloat(getComputedStyle(region).minHeight) || 0;
    const previous = transition.current;
    const now = performance.now();
    const remaining = previous
      ? Math.max(0, 1 - (now - previous.start) / previous.duration)
      : 0;
    const distance = Math.abs(to - from) / Math.max(from, to, 1);
    const duration = previous
      ? Math.round(160 + 120 * distance * remaining)
      : expanded ? 240 : 160;
    transition.current = { start: now, duration };

    // Freeze the live height before starting or reversing a CSS transition.
    // Flushing once also establishes the 0px start for lazily mounted rows.
    region.style.transitionDuration = "0ms";
    region.style.height = from + "px";
    void region.offsetHeight;
    region.style.transitionDuration = duration + "ms";
    region.style.height = to + "px";

    const onEnd = (event: TransitionEvent) => {
      if (event.target === region && event.propertyName === "height") settle();
    };
    region.addEventListener("transitionend", onEnd);
    // A zero-distance or interrupted transition may never emit transitionend.
    // Retain closing rows for the full reversal window before recycling them.
    const timer = window.setTimeout(() => {
      settle();
      if (!expanded && !keepMounted) setMounted(false);
    }, SIDEBAR_COLLAPSE_MS);
    return () => {
      region.removeEventListener("transitionend", onEnd);
      window.clearTimeout(timer);
    };
  }, [expanded, keepMounted, reducedMotion]);

  return (
    <Tag
      ref={regionRef}
      aria-hidden={!expanded}
      {...(!expanded ? { inert: "" } : {})}
      className={cx(
        "block min-h-0 w-full overflow-clip motion-reduce:transition-none",
        "transition-[height]",
        "ease-[cubic-bezier(0.22,1,0.36,1)]",
        className,
      )}
    >
      <Tag ref={contentRef} className="block min-h-0 min-w-0">
        {expanded || mounted ? children : null}
      </Tag>
    </Tag>
  );
}
