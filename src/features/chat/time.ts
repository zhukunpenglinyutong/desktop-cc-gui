import i18n from "@/lib/i18n";

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

function unitFor(age: number) {
  if (age < HOUR) return MINUTE;
  if (age < DAY) return HOUR;
  if (age < 30 * DAY) return DAY;
  return Infinity;
}

function nextMidnight(now: number) {
  return new Date(now).setHours(24, 0, 0, 0);
}

export type TimeFormat = "relative" | "calendar";

/** Creation times stay fixed. Only the current local day uses a clock. */
export function calendarTime(ms: number | string | null): string {
  if (typeof ms === "string") return ms;
  if (!ms || !Number.isFinite(ms)) return "";
  const date = new Date(ms);
  if (date.toDateString() === new Date(Date.now()).toDateString()) return date.toTimeString().slice(0, 5);
  return String(date.getMonth() + 1).padStart(2, "0") + "/" + String(date.getDate()).padStart(2, "0");
}

/** Next boundary for a mounted label. A future date becomes a clock time
 * at local midnight, then starts aging when the clock catches up. */
export function nextTimeChange(ms: number, now: number, format: TimeFormat = "relative"): number {
  if (format === "calendar") {
    const start = new Date(ms).setHours(0, 0, 0, 0);
    if (start > now) return start;
    const end = nextMidnight(ms);
    return end > now ? end : Infinity;
  }
  const age = now - ms;
  if (age < 0) return Math.min(ms, nextMidnight(now));
  const unit = unitFor(age);
  if (unit === Infinity) return Infinity;
  return ms + (Math.floor(age / unit) + 1) * unit;
}

/** Compact relative timestamp for sidebar rows ("now" / "5m" / "3h" / "2d",
 * localized via the time.* resource keys). Beyond 30 days, a locale date. */
export function relativeTime(ms: number | string | null): string {
  if (typeof ms === "string") return ms;
  if (!ms || !Number.isFinite(ms)) return "";
  const now = Date.now();
  const age = now - ms;
  // A clock correction or a remote host can put a transcript ahead of us.
  // Keep its recorded local time instead of guessing how long ago it was.
  if (age < 0) {
    const date = new Date(ms);
    return ms < nextMidnight(now) ? date.toTimeString().slice(0, 5) : date.toLocaleDateString();
  }
  if (age < MINUTE) return i18n.t("time.now");
  const unit = unitFor(age);
  if (unit === Infinity) return new Date(ms).toLocaleDateString();
  const key = unit === MINUTE ? "time.minutes" : unit === HOUR ? "time.hours" : "time.days";
  return i18n.t(key, { count: Math.floor(age / unit) });
}
