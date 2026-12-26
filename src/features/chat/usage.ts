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
  total: number;
  /** Engine-reported window (Codex `model_context_window`). */
  contextWindow?: number;
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" ? (value as Record<string, unknown>) : null;
}

/** Whether a usage payload explicitly contains a cache-read counter. Zero is
 *  a valid reported value; absence means the engine does not expose the metric. */
export function hasReportedCacheRead(usage: unknown): boolean {
  const raw = asRecord(usage);
  const info = asRecord(raw?.info) ?? raw;
  const counters = asRecord(info?.last_token_usage) ?? info;
  return ["cache_read_input_tokens", "cache_read", "cacheRead", "cached_input_tokens", "cacheReadTokens"]
    .some((key) => typeof counters?.[key] === "number" && Number.isFinite(counters[key]) && counters[key] >= 0);
}

/** A cache percentage also needs its fresh-input denominator. */
export function hasReportedInput(usage: unknown): boolean {
  const raw = asRecord(usage);
  const info = asRecord(raw?.info) ?? raw;
  const counters = asRecord(info?.last_token_usage) ?? info;
  return ["input_tokens", "input", "inputTokens"].some((key) =>
    typeof counters?.[key] === "number" && Number.isFinite(counters[key]) && counters[key] >= 0,
  );
}

/** Zero output is measured; an omitted output counter is unknown. */
export function hasReportedOutput(usage: unknown): boolean {
  const raw = asRecord(usage);
  const info = asRecord(raw?.info) ?? raw;
  const counters = asRecord(info?.last_token_usage) ?? info;
  return ["output_tokens", "output", "outputTokens"].some((key) =>
    typeof counters?.[key] === "number" && Number.isFinite(counters[key]) && counters[key] >= 0,
  );
}

function reportedNumber(
  u: Record<string, unknown>,
  keys: readonly string[],
): { present: boolean; value: number } {
  for (const key of keys) {
    const value = u[key];
    if (typeof value === "number" && Number.isFinite(value)) {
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
      if (Number.isFinite(n) && n > 0) return n;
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
  return typeof u.cached_input_tokens === "number";
}

/** Normalize the per-engine usage shapes (snake_case for claude/codex, bare
 * keys for pi/omp) into one token breakdown. Returns null when no counter was
 * reported at all, while preserving explicit all-zero reports. */
export function parseUsage(usage: unknown): ParsedUsage | null {
  const raw = asRecord(usage);
  if (!raw) return null;
  // Codex token_count info: occupancy is last_token_usage; the sibling
  // total_token_usage is session-billed cumulative and must not fill the bar.
  const info = asRecord(raw.info) ?? raw;
  const nested = asRecord(info.last_token_usage);
  const u = nested ?? info;
  // DSH 的 TokenUsage 是 camelCase（inputTokens/outputTokens/cacheReadTokens/
  // cacheWriteTokens），语义与 claude 一样「互不重叠」：inputTokens 只算未命缓存
  // 的输入，缓存另计。缺这几个别名时四桶全为 0——只剩 totalTokens 撑起一个总量，
  // 于是弹层分桶退化成一行、每条消息的 token 读数不显示（formatUsage 全 0 时返回
  // null），台账更会把整行丢掉（后端在四桶和为 0 时不写行）。
  const inputReport = reportedNumber(u, ["input_tokens", "input", "inputTokens"]);
  const outputReport = reportedNumber(u, ["output_tokens", "output", "outputTokens"]);
  const reportedInput = inputReport.value;
  const output = outputReport.value;
  // Codex names its cache fields differently (cached_input_tokens /
  // cache_write_input_tokens): without them a codex report's cache hits land
  // in the ledger as zero.
  const cacheReadReport = reportedNumber(u, [
    "cache_read_input_tokens",
    "cache_read",
    "cacheRead",
    "cached_input_tokens",
    "cacheReadTokens",
  ]);
  const cacheWriteReport = reportedNumber(u, [
    "cache_creation_input_tokens",
    "cacheWrite",
    "cache_write_input_tokens",
    "cacheWriteTokens",
  ]);
  const cacheRead = cacheReadReport.value;
  const cacheWrite = cacheWriteReport.value;
  // Fold codex's cache counters out of its input so the four parts never
  // overlap. Adding them on top inflated every total by the whole cache
  // volume (a cache-heavy codex turn counted ~3x its real prompt).
  const input = cacheInsideInput(u)
    ? Math.max(0, reportedInput - cacheRead - cacheWrite)
    : reportedInput;
  const totalReport = reportedNumber(u, ["total_tokens", "totalTokens"]);
  // A report with explicit zero counters is a real terminal snapshot. A
  // window-only payload has none of these fields and remains unparseable so it
  // can refine the gauge without inheriting a previous turn's billing.
  const hasCounter = inputReport.present || outputReport.present || cacheReadReport.present ||
    cacheWriteReport.present || totalReport.present;
  if (!hasCounter) return null;
  const total = totalReport.present
    ? totalReport.value
    : input + output + cacheRead + cacheWrite;
  return {
    input,
    output,
    cacheRead,
    cacheWrite,
    total,
    contextWindow: reportedContextWindow(raw),
  };
}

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
