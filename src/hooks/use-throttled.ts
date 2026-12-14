import { useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { ThrottledText, nextParseInterval, streamParseInterval } from "./throttled-text";
import { performanceRecorder } from "@/lib/performance-diagnostics";

export { nextParseInterval, streamParseInterval };

/** Base the cadence on the previous displayed Markdown snapshot. While the
 * timer is pending the parent can render many times without parsing. Those
 * cheap commits must not overwrite the last real measurement. */
export function useLiveMarkdownText(source: string, live: boolean, allowFaster: boolean): string {
  const commitMs = useRef(0);
  const interval = live
    ? nextParseInterval(streamParseInterval(source.length), commitMs.current, allowFaster)
    : 0;
  const text = useThrottled(source, interval);
  // Timestamp taken in render and captured by this render's layout effect:
  // same render + commit measurement, without mutating a ref during render
  // (React may replay or discard render work).
  const renderStartedAt = performance.now();
  useLayoutEffect(() => {
    if (!live) {
      commitMs.current = 0;
      return;
    }
    const elapsed = performance.now() - renderStartedAt;
    // Coarse WebView clocks can report 0ms. Keep the last usable sample
    // for scheduling, but record the actual duration for diagnostics.
    if (elapsed > 0) commitMs.current = elapsed;
    performanceRecorder.duration("liveRenderCommit", elapsed);
  }, [live, text]);
  return text;
}

/** Coalesce streaming appends before expensive Markdown parsing. Completion,
 * replacements and truncation pass through in the current render. Publish
 * idle arrivals before paint, without queuing captured text in React state. */
export function useThrottled(value: string, ms: number): string {
  const [controller] = useState(() => new ThrottledText(value));
  const visible = useSyncExternalStore(controller.subscribe, controller.read, () => value);
  useLayoutEffect(() => { controller.update(value, ms); }, [controller, value, ms]);
  useLayoutEffect(() => () => controller.cancel(), [controller]);
  return controller.bypass(value, ms) ? value : visible;
}

/** Republish `value` at most once per `ms` while it keeps changing: the first
 *  change lands before paint, later ones coalesce into a trailing publish of
 *  the newest value. `isSame` reports inputs that no consumer can tell apart;
 *  those never republish and never schedule work. For consumers whose render
 *  cost scales with the input — a session-wide fold re-read on every stream
 *  flush — a status summary does not need a per-frame cadence. Not for text
 *  that must stay frame-accurate.
 *
 *  `resetKey` names the source of `value` (e.g. the session). A new source is
 *  not an update of the old one, so it is shown in the same render instead of
 *  waiting out the previous source's window. */
export function useCoalescedValue<T>(
  value: T,
  ms: number,
  isSame: (previous: T, next: T) => boolean = Object.is,
  resetKey?: unknown,
): T {
  const [visible, setVisible] = useState({ value, key: resetKey });
  const latest = useRef(value);
  const timer = useRef<number | null>(null);
  const publishedAt = useRef(Number.NEGATIVE_INFINITY);
  const sourceChanged = !Object.is(visible.key, resetKey);
  useLayoutEffect(() => {
    latest.current = value;
    if (sourceChanged) {
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = null;
      publishedAt.current = Date.now();
      setVisible({ value, key: resetKey });
      return;
    }
    if (isSame(visible.value, value)) return;
    const wait = publishedAt.current + ms - Date.now();
    if (wait <= 0) {
      publishedAt.current = Date.now();
      setVisible({ value, key: resetKey });
      return;
    }
    // A trailing publish is already scheduled; it reads the newest value.
    if (timer.current !== null) return;
    timer.current = window.setTimeout(() => {
      timer.current = null;
      publishedAt.current = Date.now();
      // A source change clears this timer, so `resetKey` is still current.
      setVisible({ value: latest.current, key: resetKey });
    }, wait);
  }, [value, visible, ms, isSame, resetKey, sourceChanged]);
  useLayoutEffect(
    () => () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = null;
    },
    [],
  );
  return sourceChanged ? value : visible.value;
}
