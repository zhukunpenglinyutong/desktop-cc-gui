import { formatElapsed } from "@/utils/format-elapsed";

/** Format turn duration: "12.3s", "2m12s", "1h23m". */
export function formatDuration(ms: number | null | undefined): string | null {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return null;
  return formatElapsed(ms / 1000, "compact");
}
