/**
 * Denominator for the context gauge when nothing real is known: neither the
 * engine's own report nor the model catalog supplied a window.
 *
 * It is a last resort, not a default. Every engine that knows its window
 * reports it — Codex through its rollout/`debug models`, Claude through the
 * `modelUsage` map on its result line, Antigravity through ACP `usage_update` —
 * so a value here means the engine said nothing, and the gauge is a guess
 * (pi and dsh today).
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

function num(u: Record<string, unknown>, k: string): number {
  return typeof u[k] === "number" ? (u[k] as number) : 0;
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
 *  it bills (`total_tokens` = input + output), and Antigravity stream-json
 *  reports `cache_read_tokens` inside `input_tokens` (`input_tokens +
 *  output_tokens = total_tokens`), while Claude and the pi family report
 *  `cache_read_input_tokens` / `cacheRead` outside it. */
function cacheInsideInput(u: Record<string, unknown>): boolean {
  return typeof u.cached_input_tokens === "number" || typeof u.cache_read_tokens === "number";
}

const EXPLICIT_TOKEN_KEYS = [
  "input_tokens",
  "input",
  "inputTokens",
  "output_tokens",
  "output",
  "outputTokens",
  "cache_read_input_tokens",
  "cache_read_tokens",
  "cacheRead",
  "cached_input_tokens",
  "cacheReadTokens",
  "cache_creation_input_tokens",
  "cacheWrite",
  "cache_write_input_tokens",
  "cacheWriteTokens",
  "total_tokens",
  "totalTokens",
] as const;

/** Distinguish an explicit zero-token occupancy reset (`{ input_tokens: 0, ... }`)
 *  from a window-only metadata report (`{ model_context_window: 1048576 }`). */
function hasExplicitTokenCounters(usage: Record<string, unknown>): boolean {
  const info = asRecord(usage.info) ?? usage;
  const nested = asRecord(info.last_token_usage);
  const target = nested ?? info;
  return EXPLICIT_TOKEN_KEYS.some((key) => typeof target[key] === "number");
}

/** Normalize the per-engine usage shapes (snake_case for claude/codex, bare
 * keys for pi/omp) into one token breakdown. Returns null when no tokens
 * were reported at all. */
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
  const reportedInput = num(u, "input_tokens") || num(u, "input") || num(u, "inputTokens");
  const output = num(u, "output_tokens") || num(u, "output") || num(u, "outputTokens");
  // Codex names its cache fields differently (cached_input_tokens /
  // cache_write_input_tokens): without them a codex report's cache hits land
  // in the ledger as zero.
  const cacheRead =
    num(u, "cache_read_input_tokens") ||
    num(u, "cache_read_tokens") ||
    num(u, "cacheRead") ||
    num(u, "cached_input_tokens") ||
    num(u, "cacheReadTokens");
  const cacheWrite =
    num(u, "cache_creation_input_tokens") ||
    num(u, "cacheWrite") ||
    num(u, "cache_write_input_tokens") ||
    num(u, "cacheWriteTokens");
  // Fold codex's cache counters out of its input so the four parts never
  // overlap. Adding them on top inflated every total by the whole cache
  // volume (a cache-heavy codex turn counted ~3x its real prompt).
  const input = cacheInsideInput(u)
    ? Math.max(0, reportedInput - cacheRead - cacheWrite)
    : reportedInput;
  const total =
    num(u, "total_tokens") || num(u, "totalTokens") || input + output + cacheRead + cacheWrite;
  if (!total) return null;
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

/** Keep a previously reported context window when a later snapshot omits it. */
export function mergeUsage(next: unknown, prev: unknown): unknown {
  if (!next) return prev ?? null;
  const nextObj = asRecord(next);
  const prevObj = asRecord(prev);
  if (!nextObj || !prevObj) return next;
  const nextWindow = reportedContextWindow(nextObj);
  if (nextWindow) {
    // A window-only report (no token counters — e.g. a handshake frame that
    // announces only the model's context window) refines the denominator, not
    // the numerator: fold it into prev instead of dropping prev's tokens.
    // An explicit zero-token reset (`used: 0` -> `{ input_tokens: 0, ... }`)
    // DOES carry token counters and must replace the old occupancy with 0%.
    if (!parseUsage(nextObj) && !hasExplicitTokenCounters(nextObj) && parseUsage(prevObj)) {
      return { ...prevObj, model_context_window: nextWindow };
    }
    return next;
  }
  const window = reportedContextWindow(prevObj);
  if (!window) return next;
  return { ...nextObj, model_context_window: window };
}
