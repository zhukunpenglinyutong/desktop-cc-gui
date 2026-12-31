/** Format turn duration: "12.3s", "2m12s", "1h23m". */
export function formatDuration(ms: number | null | undefined): string | null {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return null;
  // One decimal rounds 59.95s and up to "60.0s"; that is already a minute.
  if (ms < 59_950) return `${(ms / 1000).toFixed(1)}s`;
  const s = Math.max(60, Math.floor(ms / 1000));
  const m = Math.floor(s / 60);
  const remSec = s % 60;
  if (m < 60) return `${m}m${remSec ? `${remSec}s` : ""}`;
  const h = Math.floor(m / 60);
  const remMin = Math.floor(m % 60);
  return `${h}h${remMin ? `${remMin}m` : ""}`;
}
