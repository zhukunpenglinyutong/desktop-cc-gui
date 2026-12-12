import type { RevealClock } from "../../src/features/chat/components/stream-reveal.ts";

export function clock() {
  let now = 0, id = 0;
  const frames = new Map<number, () => void>();
  const timers = new Map<number, { time: number; callback: () => void }>();
  const api: RevealClock = {
    now: () => now,
    frame: cb => { frames.set(++id, cb); return id; },
    cancelFrame: id => { frames.delete(id); },
    timeout: (callback, ms) => {
      timers.set(++id, { time: now + ms, callback });
      return id as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimeout: id => { timers.delete(id as unknown as number); },
  };
  return {
    api,
    pending: () => frames.size + timers.size,
    advance(ms: number, raf = true) {
      now += ms;
      if (raf) {
        const callbacks = [...frames.values()];
        frames.clear();
        for (const callback of callbacks) callback();
      }
      for (const [id, timer] of [...timers]) {
        if (timer.time > now) continue;
        timers.delete(id);
        timer.callback();
      }
    },
  };
}
