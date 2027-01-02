/** Live timers keep trailing zero units ("1m0s"), compact labels omit them ("1m"). */
export function formatElapsed(seconds: number, style: "live" | "compact"): string {
  // At one decimal place, 59.95s would round to 60.0s. Carry into minutes instead.
  if (seconds < 59.95) return `${seconds.toFixed(1)}s`;

  const wholeSeconds = Math.max(60, Math.floor(seconds));
  const minutes = Math.floor(wholeSeconds / 60);
  if (minutes < 60) {
    const s = wholeSeconds % 60;
    return `${minutes}m${style === "live" || s ? `${s}s` : ""}`;
  }
  const m = minutes % 60;
  return `${Math.floor(minutes / 60)}h${style === "live" || m ? `${m}m` : ""}`;
}
