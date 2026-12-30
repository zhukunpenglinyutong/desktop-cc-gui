import { useCallback, useSyncExternalStore } from "react";
import { nextTimeChange, relativeTime } from "./time";

// One timeout for all mounted labels. Only check the snapshots that are due,
// leaving the session catalog and any open search untouched.
const labels = new Map<() => void, { ms: number; next: number }>();
let timer: number | undefined;
let wakeAt = Infinity;

function stop() {
  window.clearTimeout(timer);
  timer = undefined;
  wakeAt = Infinity;
}

function schedule(at: number) {
  if (document.hidden || at >= wakeAt) return;
  window.clearTimeout(timer);
  wakeAt = at;
  timer = window.setTimeout(tick, Math.max(0, at - Date.now()));
}

function tick(force = false) {
  const now = Date.now();
  // A focus/visibility event or a clock rollback invalidates all deadlines.
  const refreshAll = force || now < wakeAt;
  stop();
  if (document.hidden) return;
  let earliest = Infinity;
  for (const [notify, label] of labels) {
    if (refreshAll || label.next <= now) {
      label.next = nextTimeChange(label.ms, now);
      notify();
    }
    earliest = Math.min(earliest, label.next);
  }
  schedule(earliest);
}

function syncClock() {
  tick(true);
}

function subscribe(ms: number | string | null, notify: () => void) {
  if (typeof ms !== "number" || !ms || !Number.isFinite(ms)) return () => {};
  if (!labels.size) {
    document.addEventListener("visibilitychange", syncClock);
    window.addEventListener("focus", syncClock);
  }
  const next = nextTimeChange(ms, Date.now());
  labels.set(notify, { ms, next });
  schedule(next);
  return () => {
    labels.delete(notify);
    if (labels.size) return;
    stop();
    document.removeEventListener("visibilitychange", syncClock);
    window.removeEventListener("focus", syncClock);
  };
}

export function useRelativeTime(ms: number | string | null): string {
  const listen = useCallback((notify: () => void) => subscribe(ms, notify), [ms]);
  const read = () => relativeTime(ms);
  return useSyncExternalStore(listen, read, read);
}
