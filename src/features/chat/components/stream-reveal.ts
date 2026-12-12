/** Presentation-only cursor: stored messages always retain the complete text.
 *
 * The cursor is anchored to the TAIL of the text — a `holdback` of trailing
 * characters still hidden — instead of an absolute prefix index. Markdown
 * re-parsing rewrites the rendered text constantly (syntax markers are
 * consumed: `# `, `- `, backticks, `**`, link targets), so a prefix cursor
 * had to reset whenever the text changed shape, and at high token rates that
 * reset dumped the whole unrevealed backlog in a single frame (measured:
 * 20–62 chars/frame at 200 tok/s, up to 140 at 400 tok/s; only ≤15 at
 * 40 tok/s, which is why slow streams never showed it).
 *
 * The holdback is drained linearly so everything received is on screen by
 * `REVEAL_MAX_LAG_MS`: a provider burst (OMP writes ~100 characters every
 * ~144ms at 200 tok/s) is spread across the frames of its own arrival
 * cadence, and continuous output advances at the arrival rate with a bounded
 * lag. Done/hidden/reduced-motion paths bypass the animation entirely.
 */
export interface RevealClock {
  now(): number;
  frame(callback: () => void): number;
  cancelFrame(id: number): void;
  timeout(callback: () => void, ms: number): ReturnType<typeof setTimeout>;
  clearTimeout(id: ReturnType<typeof setTimeout>): void;
}
const browserClock: RevealClock = {
  now: () => performance.now(),
  frame: callback => requestAnimationFrame(callback),
  cancelFrame: id => cancelAnimationFrame(id),
  timeout: (callback, ms) => setTimeout(callback, ms),
  clearTimeout: id => clearTimeout(id),
};

/** Every appended prefix is due on the first frame at or after this age. */
export const REVEAL_MAX_LAG_MS = 240;
/** Sparse provider bursts need room to animate between arrivals. A continuous
 * stream already supplies that motion. Keep at least one 60Hz frame of
 * interpolation even when packets arrive faster than that. */
const BURST_MS = 80;
const FAST_SPREAD_MIN_MS = 20;
/** A backlog this large is a wholesale dump (tab restore, session switch,
 *  first paint of a long snapshot), not a stream: show it at once instead of
 *  animating for seconds. */
const MAX_HOLDBACK = 600;
/** No frame for this long means rAF is suspended (occluded window, background
 *  tab): settle rather than leaving text half-revealed behind the scenes. */
const STALL_MS = 100;

/** A wholesale swap shares almost nothing with what came before: replaying a
 *  different message character by character is not "smooth", it is wrong.
 *  Only the head can diverge during markdown re-parsing (a construct at the
 *  start of the text completing), so a generous head threshold is enough. */
function isReplacement(previous: string, next: string): boolean {
  // A longer common prefix cannot change the decision. In particular, don't
  // scan the entire conversation on each one-character append.
  const threshold = Math.min(24, Math.min(previous.length, next.length) / 2);
  for (let i = 0; i < threshold; i++) if (previous[i] !== next[i]) return true;
  return false;
}

export class StreamReveal {
  private text = "";
  /** Published visible prefix of `text`; Infinity = historical instance that
   *  has not received a live update yet (everything is already visible). */
  private visible: number;
  /** Trailing characters already rendered but not published yet. */
  private holdback = 0;
  private drainRate = 0;
  private minRate = 0;
  private lastProgress = 0;
  /** Measured arrival: cadence (ms between text changes) and rate (characters
   *  per ms). A burst is spread over the cadence that produced it, so the
   *  drain finishes as the next burst lands instead of leaving the text
   *  frozen in between; a rate-matching drain keeps a long fast stream from
   *  accumulating unbounded lag. */
  private cadence = BURST_MS;
  private rate = 0;
  private sustainedRate = 0;
  private sampleStart: number | undefined;
  private sampleSize = 0;
  private frame: number | undefined;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private lastTick = 0;
  private listeners = new Set<{ start: number; end: number; notify: () => void }>();
  private clock: RevealClock;
  constructor(live: boolean, clock: RevealClock = browserClock) {
    this.clock = clock;
    this.visible = live ? 0 : Infinity;
  }
  read(start: number, length: number) {
    return Math.max(0, Math.min(length, this.visible - start));
  }
  subscribe(start: number, length: number, notify: () => void) {
    const listener = { start, end: start + length, notify };
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }
  private publish(next: number) {
    const previous = this.visible;
    this.visible = next;
    if (next === previous) return;
    for (const listener of this.listeners) {
      if (next < previous || (listener.end > previous && listener.start < next)) listener.notify();
    }
  }
  update(text: string, animate: boolean) {
    if (text === this.text) {
      // An empty mount is a real initial snapshot. Only existing history
      // bypasses animation, not the first batch that arrives afterwards.
      if (!animate || this.visible === Infinity) {
        this.finish();
        return;
      }
      // A pending drain must survive a cancelled frame loop (effect cleanup on
      // HMR/Fast Refresh, StrictMode's double effect, a remount that keeps the
      // controller). Re-arm it without moving the deadline, so an unchanged
      // snapshot can never leave half-revealed text on screen.
      if (this.holdback > 0) this.run(this.clock.now());
      return;
    }
    const now = this.clock.now();
    const previous = this.text;
    this.text = text;
    if (!animate || this.visible === Infinity || isReplacement(previous, text)) {
      this.finish();
      return;
    }
    // The rendered text may change shape without being a literal extension
    // (markdown consumed `**`, `# `, a link target…). The new characters are
    // what needs revealing — not the whole snapshot — so track the cursor
    // relative to the end and let a reshape move it with the text.
    const gained = text.length - previous.length;
    // Elapsed time belongs to the old backlog, never to a just-arrived batch.
    this.advance(now);
    this.holdback += gained;
    if (this.holdback > MAX_HOLDBACK) {
      this.finish();
      return;
    }
    const gap = now - (this.sampleStart ?? now);
    // Combine sub-frame appends into one sample. Resetting the timestamp
    // on each append would leave a 120Hz stream without a rate estimate.
    if (this.sampleStart === undefined) this.sampleStart = now;
    else if (gained > 0) this.sampleSize += gained;
    if (gap >= 16 && this.sampleSize > 0) {
      const measured = this.sampleSize / gap;
      this.cadence = (this.cadence + Math.min(gap, 220)) / 2;
      // Neither a spike nor the tiny packet immediately after it should
      // drain a large burst in one frame. Keep the limit for the whole
      // sample, including any additional appends less than 16ms later.
      this.sustainedRate = gap < BURST_MS ? Math.min(this.rate, measured) : 0;
      this.rate = this.rate > 0 ? (this.rate + measured) / 2 : measured;
      this.sampleStart = now;
      this.sampleSize = 0;
    }
    if (this.holdback < 0.5) {
      this.finish();
      return;
    }
    // Each arrival with H units pending needs at least H / MAX_LAG units/ms
    // until that prefix is visible. Keep the strongest such lower bound
    // until the queue empties. A later tiny append can change the preferred
    // pace but can never postpone an older prefix. No per-burst queue.
    this.minRate = Math.max(this.minRate, this.holdback / REVEAL_MAX_LAG_MS);
    // At a sustained high cadence, matching the input rate exactly preserves
    // the initial backlog indefinitely. Leave a little headroom for the next
    // frame. A pause or a slow provider keeps the longer burst pacing.
    let spread = REVEAL_MAX_LAG_MS;
    if (this.sustainedRate > 0 && this.cadence < BURST_MS) {
      spread = Math.max(FAST_SPREAD_MIN_MS, this.cadence * 0.8, this.holdback / (2 * this.sustainedRate));
    } else if (this.rate > 0) {
      spread = Math.max(BURST_MS, this.cadence * 1.1, this.holdback / this.rate);
    }
    this.drainRate = Math.max(this.minRate, this.holdback / spread);
    this.run(now);
  }
  /** Start (or keep) the single drain loop plus its stalled-frame watchdog.
   *  One continuous loop per burst beats restarting an animation per commit:
   *  restarts recompute the pacing and produce uneven steps. */
  private run(now: number) {
    if (this.frame === undefined) {
      this.lastTick = now;
      this.frame = this.clock.frame(() => this.tick());
    }
    if (this.timer === undefined) {
      const watchdog = () => {
        this.timer = undefined;
        const idle = this.clock.now() - this.lastTick;
        if (idle >= STALL_MS) {
          this.finish();
          return;
        }
        this.timer = this.clock.timeout(watchdog, STALL_MS - idle);
      };
      this.timer = this.clock.timeout(watchdog, STALL_MS);
    }
  }
  /** Updates can advance the estimate, but only a frame resets the watchdog. */
  private advance(now: number) {
    this.holdback = Math.max(0, this.holdback - this.drainRate * (now - this.lastProgress));
    this.lastProgress = now;
    if (this.holdback === 0) this.minRate = 0;
  }
  private tick() {
    this.frame = undefined;
    this.lastTick = this.clock.now();
    this.advance(this.lastTick);
    if (this.holdback < 0.5) {
      this.finish();
      return;
    }
    this.frame = this.clock.frame(() => this.tick());
    // Never step backwards inside the loop; only shrinking text may do that
    // (handled by update()).
    const target = this.text.length - Math.round(this.holdback);
    if (target > this.visible) this.publish(target);
  }
  finish() {
    this.cancel();
    this.holdback = 0;
    this.minRate = 0;
    this.publish(this.text.length);
  }
  cancel() {
    if (this.frame !== undefined) this.clock.cancelFrame(this.frame);
    if (this.timer !== undefined) this.clock.clearTimeout(this.timer);
    this.frame = undefined;
    this.timer = undefined;
  }
}

const segmenter = typeof Intl.Segmenter === "function"
  ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;
/** Never show half an emoji, combining sequence, or surrogate pair. */
export function visiblePrefix(text: string, count: number) {
  return createVisibleTextReader(text).prefix(count);
}

/** Window follows the revealed cursor, not the received tail, so a large
 * thinking chunk cannot hide all content while the cursor catches up. */
export function visibleWindow(text: string, count: number, limit: number) {
  return createVisibleTextReader(text).window(count, limit);
}

/** Same contract as `visibleWindow`, but the window starts on a LINE boundary.
 * Pre-wrapped thinking text re-wraps when its first character changes, so a
 * character cut makes the whole paragraph shift; dropping whole rows keeps
 * the block's line count stable while the cursor drains a burst. */
export function visibleLineWindow(text: string, count: number, limit: number) {
  return createVisibleTextReader(text).lineWindow(count, limit);
}

/** One segmentation handle per text snapshot, shared by all reveal frames.
 * In particular, long thinking text must not recreate both full-text and
 * prefix segmentation handles on every frame. Boundaries still use the
 * platform grapheme algorithm, including joined emoji and combining marks. */
export function createVisibleTextReader(text: string) {
  let segments: ReturnType<Intl.Segmenter["segment"]> | undefined;
  const boundary = (count: number) => {
    if (count >= text.length) return text.length;
    if (count <= 0) return 0;
    segments ??= segmenter?.segment(text);
    return segments?.containing?.(count)?.index ?? text.length;
  };
  return {
    prefix: (count: number) => text.slice(0, boundary(count)),
    window(count: number, limit: number) {
      const end = boundary(count);
      if (end <= limit) return text.slice(0, end);
      const start = boundary(end - limit);
      // Without grapheme support, show complete text rather than split emoji.
      return text.slice(start > end - limit ? 0 : start, end);
    },
    lineWindow(count: number, limit: number): { text: string; truncated: boolean } {
      const end = boundary(count);
      if (end <= limit) return { text: text.slice(0, end), truncated: false };
      const cut = end - limit;
      const newline = text.indexOf("\n", cut);
      // No line boundary inside the window (one enormous line) or the only
      // newline after the cut is past the revealed cursor: fall back to a
      // grapheme-safe character cut — there is no row to drop as a whole.
      const start = newline === -1 || newline >= end ? boundary(cut) : newline + 1;
      return { text: text.slice(start, end), truncated: true };
    },
  };
}
