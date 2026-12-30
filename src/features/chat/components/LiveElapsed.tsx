import { useContext, useSyncExternalStore } from "react";
import { ChatSurfaceVisibleContext } from "./timeline-visibility";

export function formatElapsedMs(ms: number): string {
  const clamped = Math.max(0, ms);
  if (clamped < 60_000) return `${(clamped / 1000).toFixed(1)}s`;
  const totalSec = Math.floor(clamped / 1000);
  const hours = Math.floor(totalSec / 3600);
  const minutes = Math.floor((totalSec % 3600) / 60);
  const seconds = totalSec % 60;
  if (hours > 0) return `${hours}h ${minutes}m`;
  return `${minutes}m ${seconds}s`;
}

function formatClock(ms: number): string {
  const totalSeconds = Math.floor(Math.max(0, ms) / 1000);
  const minutes = Math.floor(totalSeconds / 60);
  return `${minutes}:${String(totalSeconds % 60).padStart(2, "0")}`;
}

const listeners = new Set<() => void>();
let timer: number | undefined;
let now = Date.now();

function tick() {
  now = Date.now();
  for (const listener of listeners) listener();
}

// All mounted clocks share a tick. Idle views and hidden windows use no timer.
function updateClock() {
  if (timer !== undefined) window.clearInterval(timer);
  timer = undefined;
  if (listeners.size && !document.hidden) {
    timer = window.setInterval(tick, 500);
    tick();
  }
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  if (listeners.size === 1) {
    document.addEventListener("visibilitychange", updateClock);
    updateClock();
  }
  return () => {
    listeners.delete(listener);
    if (!listeners.size) {
      document.removeEventListener("visibilitychange", updateClock);
      updateClock();
    }
  };
}

function RunningElapsed({ startedAtMs, format }: {
  startedAtMs: number;
  format: (ms: number) => string;
}) {
  const read = () => format(now - startedAtMs);
  return useSyncExternalStore(subscribe, read, read);
}

export function LiveElapsed({
  startedAtMs,
  endedAtMs,
  active,
  clock = false,
}: {
  startedAtMs: number;
  endedAtMs?: number;
  active: boolean;
  clock?: boolean;
}) {
  const visible = useContext(ChatSurfaceVisibleContext);
  const format = clock ? formatClock : formatElapsedMs;
  return active && visible
    ? <RunningElapsed startedAtMs={startedAtMs} format={format} />
    : format((endedAtMs ?? Date.now()) - startedAtMs);
}
