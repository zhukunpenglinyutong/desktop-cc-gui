/**
 * Denominator for the context gauge when nothing real is known: neither the
 * engine's own report nor the model catalog supplied a window.
 *
 * It is a last resort, not a default. Every engine that knows its window
 * reports it — Codex through its rollout/`debug models`, Claude through the
 * `modelUsage` map on its result line — so a value here means the engine said
 * nothing, and the gauge is a guess (pi, agy and dsh today).
 */
export const ASSUMED_CONTEXT_WINDOW = 200_000;

export interface ParsedUsage {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  /** Informational. Codex includes it in output, OpenCode supplies its own total. */
  reasoning?: number;
  total: number;
  /** Engine-reported window (Codex `model_context_window`). */
  contextWindow?: number;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" ? (value as Record<string, unknown>) : null;
}

const inputKeys = ["input_tokens", "input", "inputTokens"];
const outputKeys = ["output_tokens", "output", "outputTokens"];
const readKeys = ["cache_read_input_tokens", "cache_read", "cacheRead", "cached_input_tokens", "cacheReadTokens", "cachedReadTokens"];
const writeKeys = ["cache_creation_input_tokens", "cacheWrite", "cache_write_input_tokens", "cacheWriteTokens", "cachedWriteTokens", "cache_write"];
const reasoningKeys = ["reasoning_tokens", "reasoning_output_tokens", "reasoningTokens", "reasoningOutputTokens"];
const totalKeys = ["total_tokens", "totalTokens"];

function usageCounters(usage: unknown) {
  const raw = asRecord(usage);
  const info = asRecord(raw?.info) ?? raw;
  return asRecord(info?.last_token_usage) ?? info;
}

function reportedCounter(usage: unknown, keys: string[]): boolean {
  const counters = usageCounters(usage);
  return !!counters && reportedNumber(counters, keys).present;
}

/** Zero is evidence. Missing and invalid counters are not. A read alone is
 * still a count, but cannot establish the percentage without input. */
export function hasReportedCacheRead(usage: unknown): boolean {
  const counters = usageCounters(usage);
  if (!counters) return false;
  const read = reportedNumber(counters, readKeys);
  if (!read.present) return false;
  const input = reportedNumber(counters, inputKeys);
  if (!input.present) return true;
  const write = reportedNumber(counters, writeKeys).value;
  return cacheInsideInput(counters)
    ? read.value + write <= input.value
    : Number.isSafeInteger(input.value + read.value + write);
}

export const hasReportedInput = (usage: unknown) => reportedCounter(usage, inputKeys);
export const hasReportedOutput = (usage: unknown) => reportedCounter(usage, outputKeys);

/** Invalid explicit reads must not be repaired from an older measurement. */
export function hasCacheReadField(usage: unknown): boolean {
  const counters = usageCounters(usage);
  return !!counters && readKeys.some(key => Object.hasOwn(counters, key));
}

/** Check the original inclusive input before normalization can make an
 * impossible Codex read look like a fully cached prompt. */
export function hasConsistentCacheRead(usage: unknown): boolean {
  return hasReportedInput(usage) && hasReportedCacheRead(usage);
}

function reportedNumber(
  u: Record<string, unknown>,
  keys: readonly string[],
): { present: boolean; value: number } {
  for (const key of keys) {
    const value = u[key];
    if (typeof value === "number" && Number.isSafeInteger(value) && value >= 0) {
      return { present: true, value };
    }
  }
  return { present: false, value: 0 };
}

function reportedWindow(...sources: Array<Record<string, unknown> | null>): number | undefined {
  for (const source of sources) {
    for (const key of ["model_context_window", "context_window", "contextWindow"]) {
      const raw = source?.[key];
      const match = typeof raw === "string" ? raw.trim().match(/^(\d+(?:\.\d+)?)\s*([kKmM]?)$/) : null;
      const n = typeof raw === "number" ? raw : match
        ? Number(match[1]) * ({ k: 1000, m: 1000000 }[match[2].toLowerCase()] ?? 1) : 0;
      if (Number.isSafeInteger(n) && n > 0) return n;
    }
  }
  return undefined;
}

/** Window metadata is useful even before any tokens have been reported. */
export function reportedContextWindow(usage: unknown): number | undefined {
  const raw = asRecord(usage);
  const info = asRecord(raw?.info);
  return reportedWindow(raw, info, asRecord(raw?.last_token_usage), asRecord(info?.last_token_usage));
}

/** Engines whose cache counters sit *inside* `input_tokens`. Codex reports
 *  `cached_input_tokens` / `cache_write_input_tokens` as parts of the prompt
 *  it bills (`total_tokens` = input + output), while Claude and the pi family
 *  report `cache_read_input_tokens` / `cacheRead` outside it. */
function cacheInsideInput(u: Record<string, unknown>): boolean {
  return reportedNumber(u, ["cached_input_tokens", "cache_write_input_tokens"]).present;
}

/** Normalize the per-engine usage shapes (snake_case for claude/codex, bare
 * keys for pi/omp) into one token breakdown. Returns null when no counter was
 * reported at all, while preserving explicit all-zero reports. */
export function parseUsage(usage: unknown): ParsedUsage | null {
  return usageReport(usage)?.counts ?? null;
}

/** Keep presence distinct from zero through addition and step replacement. */
export function usageReport(usage: unknown) {
  // Codex token_count info: occupancy is last_token_usage; the sibling
  // total_token_usage is session-billed cumulative and must not fill the bar.
  const u = usageCounters(usage);
  if (!u) return null;
  // DSH 的 TokenUsage 是 camelCase（inputTokens/outputTokens/cacheReadTokens/
  // cacheWriteTokens），语义与 claude 一样「互不重叠」：inputTokens 只算未命缓存
  // 的输入，缓存另计。缺这几个别名时四桶全为 0——只剩 totalTokens 撑起一个总量，
  // 于是弹层分桶退化成一行、每条消息的 token 读数不显示（formatUsage 全 0 时返回
  // null），台账更会把整行丢掉（后端在四桶和为 0 时不写行）。
  const inputReport = reportedNumber(u, inputKeys);
  const outputReport = reportedNumber(u, outputKeys);
  const reportedInput = inputReport.value;
  const output = outputReport.value;
  // Codex names its cache fields differently (cached_input_tokens /
  // cache_write_input_tokens): without them a codex report's cache hits land
  // in the ledger as zero.
  const cacheReadReport = reportedNumber(u, readKeys);
  const cacheWriteReport = reportedNumber(u, writeKeys);
  const inclusive = cacheInsideInput(u);
  // Preserve a known prompt total even when its reported split is impossible.
  const contradictory = inclusive && inputReport.present &&
    cacheReadReport.value + cacheWriteReport.value > reportedInput;
  const cacheRead = contradictory ? 0 : cacheReadReport.value;
  const cacheWrite = contradictory ? 0 : cacheWriteReport.value;
  // Fold codex's cache counters out of its input so the four parts never
  // overlap. Adding them on top inflated every total by the whole cache
  // volume (a cache-heavy codex turn counted ~3x its real prompt).
  const input = inclusive
    ? Math.max(0, reportedInput - cacheRead - cacheWrite)
    : reportedInput;
  const totalReport = reportedNumber(u, totalKeys);
  const reasoning = reportedNumber(u, reasoningKeys);
  // A report with explicit zero counters is a real terminal snapshot. A
  // window-only payload has none of these fields and remains unparseable so it
  // can refine the gauge without inheriting a previous turn's billing.
  const hasCounter = inputReport.present || outputReport.present || cacheReadReport.present ||
    cacheWriteReport.present || totalReport.present || reasoning.present;
  if (!hasCounter) return null;
  const total = totalReport.present
    ? totalReport.value
    : input + output + cacheRead + cacheWrite;
  return {
    counts: {
      input, output, cacheRead, cacheWrite, total,
      ...(reasoning.present && { reasoning: reasoning.value }),
      contextWindow: reportedContextWindow(usage),
    },
    reported: {
      input: Number(inputReport.present),
      output: Number(outputReport.present),
      cacheRead: Number(cacheReadReport.present && !contradictory),
      cacheWrite: Number(cacheWriteReport.present && !contradictory),
      reasoning: Number(reasoning.present),
      total: Number(totalReport.present),
    },
  };
}

export type UsageReport = NonNullable<ReturnType<typeof usageReport>>;

/** Extract the dedicated context-occupancy payload when an engine reports
 *  both the turn's billed total and the current window occupancy in one event
 *  (OMP ACP attaches `usage_update { used, size }` as `context_usage` beside
 *  the top-level multi-step billing sum). Returns the original payload for
 *  every other engine so callers stay engine-agnostic. */
export function occupancyUsageOf(usage: unknown): unknown {
  const raw = asRecord(usage);
  const nested = asRecord(raw?.context_usage);
  if (!nested) return usage;
  const window = reportedContextWindow(nested) ?? reportedContextWindow(raw);
  return window && !reportedContextWindow(nested)
    ? { ...nested, model_context_window: window }
    : nested;
}

/** Select the newest persisted usage report and reduce it to context
 * occupancy. The billing counters on a history row must not become the
 * session gauge when the row carries a dedicated `context_usage` snapshot.
 * A previously known window is retained when the selected report omits it. */
export function historyOccupancy(
  messages: readonly { usage?: unknown }[],
  latestUsage: unknown,
  previous: unknown,
): unknown {
  // A window update and the newest counters can be on different rows.
  // Walk backwards only until both are known, without copying the transcript.
  let counters: unknown;
  let window: number | undefined;
  for (let i = messages.length - 1; i >= 0; i--) {
    if (messages[i].usage == null) continue;
    const reading = occupancyUsageOf(messages[i].usage);
    window ??= reportedContextWindow(reading);
    if (!counters && parseUsage(reading)) counters = reading;
    if (counters && window) break;
  }
  if (!counters || !window) {
    const fallback = occupancyUsageOf(latestUsage);
    window ??= reportedContextWindow(fallback);
    if (!counters && parseUsage(fallback)) counters = fallback;
  }
  // An edited transcript may have lost its last report altogether. Only an
  // explicit window-only report should carry forward the previous numerator.
  if (!counters) return window ? mergeUsage({ model_context_window: window }, previous) : null;
  if (window && window !== reportedContextWindow(counters)) {
    return { ...asRecord(counters), model_context_window: window };
  }
  return mergeUsage(counters, previous);
}

/** Keep a previously reported context window when a later snapshot omits it. */
export function mergeUsage(next: unknown, prev: unknown): unknown {
  if (!next) return prev ?? null;
  const nextObj = asRecord(next);
  const prevObj = asRecord(prev);
  if (!nextObj || !prevObj) return next;
  const nextWindow = reportedContextWindow(nextObj);
  if (!nextWindow && !parseUsage(nextObj)) return prev;
  if (nextWindow) {
    // A window-only report (no token counters — e.g. a turn whose done payload
    // carries just the host-announced window) refines the denominator, not the
    // numerator: fold it into prev instead of dropping prev's tokens.
    if (!parseUsage(nextObj) && parseUsage(prevObj)) {
      return { ...prevObj, model_context_window: nextWindow };
    }
    return next;
  }
  const window = reportedContextWindow(prevObj);
  if (!window) return next;
  return { ...nextObj, model_context_window: window };
}
