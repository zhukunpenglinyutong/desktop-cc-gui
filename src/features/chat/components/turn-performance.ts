import { hasReportedCacheRead, hasReportedInput, parseUsage } from "../usage";

export interface TurnPerformance {
  tokensPerSecond: number | null;
  cacheHitPercent: number | null;
  cacheReadTokens: number | null;
}

export function turnPerformance(
  usage: unknown,
  generationMs: number | null | undefined,
  cacheReadReported?: boolean,
  generationOutputTokens?: number | null,
): TurnPerformance {
  const parsed = parseUsage(usage);
  const validGenerationMs = typeof generationMs === "number" && Number.isFinite(generationMs) && generationMs > 0;
  const outputTokens = typeof generationOutputTokens === "number"
    ? generationOutputTokens
    : parsed?.output;
  const rate = outputTokens != null && validGenerationMs && outputTokens > 0
    ? outputTokens * 1000 / generationMs
    : null;
  const tokensPerSecond = rate != null && Number.isFinite(rate) ? rate : null;
  const hasCacheRead = cacheReadReported ?? hasReportedCacheRead(usage);
  const promptTokens = parsed ? parsed.input + parsed.cacheRead + parsed.cacheWrite : 0;
  const cacheHitPercent = parsed && hasCacheRead && hasReportedInput(usage) && promptTokens > 0
    ? parsed.cacheRead * 100 / promptTokens
    : null;
  return {
    tokensPerSecond,
    cacheHitPercent,
    cacheReadTokens: hasCacheRead ? parsed?.cacheRead ?? 0 : null,
  };
}
