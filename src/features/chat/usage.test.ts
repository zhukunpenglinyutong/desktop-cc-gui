import { describe, expect, it } from "vitest";
import {
  hasConsistentCacheRead,
  hasReportedCacheRead,
  hasReportedInput,
  hasReportedOutput,
  historyOccupancy,
  mergeUsage,
  parseUsage,
  reportedContextWindow,
} from "./usage";
import { usageBreakdown } from "./components/usage-breakdown";

describe("parseUsage", () => {
  it("validates raw inclusive cache evidence before splitting input into buckets", () => {
    const counters = { input_tokens: 0, cached_input_tokens: 40, output_tokens: 20, total_tokens: 20 };
    for (const usage of [counters, { info: { last_token_usage: counters } }]) {
      expect(hasReportedCacheRead(usage)).toBe(false);
      expect(hasConsistentCacheRead(usage)).toBe(false);
      expect(parseUsage(usage)).toMatchObject({ input: 0, cacheRead: 0, output: 20, total: 20 });
    }
    expect(hasConsistentCacheRead({ ...counters, input_tokens: 40, cache_write_input_tokens: 1 })).toBe(false);
    expect(hasConsistentCacheRead({ input_tokens: 0, cache_read_input_tokens: 40 })).toBe(true);
    expect(hasConsistentCacheRead({ input_tokens: 100, cached_input_tokens: 0 })).toBe(true);
    expect(hasConsistentCacheRead({ input_tokens: 100 })).toBe(false);
    expect(hasConsistentCacheRead({ cached_input_tokens: 0 })).toBe(false);
  });
  it.each([
    { input_tokens: 0, output_tokens: 0 },
    { input: 0, output: 0 },
    { inputTokens: 0, outputTokens: 0 },
    { info: { last_token_usage: { input_tokens: 0, output_tokens: 0 } } },
  ])("recognizes reported zero counters without confusing absence with zero: %j", (usage) => {
    expect(hasReportedInput(usage)).toBe(true);
    expect(hasReportedOutput(usage)).toBe(true);
  });

  it.each([undefined, null, -1, NaN, Infinity, 0.5, Number.MAX_SAFE_INTEGER + 1])("rejects absent or invalid metric counters: %s", (count) => {
    expect(hasReportedInput({ input_tokens: count })).toBe(false);
    expect(hasReportedOutput({ output_tokens: count })).toBe(false);
    expect(hasReportedCacheRead({ cache_read: count })).toBe(false);
  });
  it("recognizes 1M metadata before tokens arrive and rejects invalid capacities", () => {
    expect(reportedContextWindow({ contextWindow: "1M" })).toBe(1_000_000);
    for (const value of [0, -1, Infinity, 0.5, Number.MAX_SAFE_INTEGER + 1, "-1M", "unknown"]) {
      expect(reportedContextWindow({ model_context_window: value })).toBeUndefined();
    }
  });
  it.each([1_000_000, "1M", "1000000"])("recognizes a %s context window from token_count info", (window) => {
    const parsed = parseUsage({ info: { model_context_window: window,
      last_token_usage: { input_tokens: 89000, output_tokens: 1000 },
      total_token_usage: { input_tokens: 2000000, output_tokens: 50000 } } });
    expect(parsed?.contextWindow).toBe(1_000_000);
    expect(parsed?.total).toBe(90000);
    expect(usageBreakdown({ input_tokens: 90000 }, parsed!.contextWindow!)?.pct).toBe(9);
  });

  it("folds a codex record's cache counters out of its input", () => {
    // The session-log tail emits token_usage_record payloads: a flat usage
    // with codex's own cache field names and the stamped context window.
    // Codex bills `input_tokens` as the whole prompt and reports
    // `total_tokens` = input + output, so the cache counters are already
    // inside input and must not be added again.
    const parsed = parseUsage({
      input_tokens: 8000,
      cached_input_tokens: 6000,
      cache_write_input_tokens: 1500,
      output_tokens: 300,
      total_tokens: 8300,
      model_context_window: 258_400,
    });
    expect(parsed).toMatchObject({
      input: 500,
      output: 300,
      cacheRead: 6000,
      cacheWrite: 1500,
      total: 8300,
      contextWindow: 258_400,
    });
    expect(
      parsed!.input + parsed!.output + parsed!.cacheRead + parsed!.cacheWrite,
    ).toBe(parsed!.total);
  });

  it("keeps claude's cache tokens outside its input", () => {
    // Claude reports fresh input separately from the cache it read and wrote,
    // so there the cache volume is missing input rather than a subset of it.
    const parsed = parseUsage({
      input_tokens: 400,
      cache_read_input_tokens: 6000,
      cache_creation_input_tokens: 1500,
      output_tokens: 300,
    });
    expect(parsed).toMatchObject({
      input: 400,
      output: 300,
      cacheRead: 6000,
      cacheWrite: 1500,
      total: 8200,
    });
  });

  it("recognizes MiniMax historical cache_read while preserving absent versus zero", () => {
    expect(parseUsage({ input_tokens: 100, output_tokens: 20, cache_read: 60 })?.cacheRead).toBe(60);
    expect(parseUsage({ input_tokens: 100, output_tokens: 20, cache_read: 0 })?.cacheRead).toBe(0);
    expect(hasReportedCacheRead({ input_tokens: 100, cache_read: 0 })).toBe(true);
    expect(hasReportedCacheRead({ input_tokens: 100 })).toBe(false);
  });

  it("reads DSH's camelCase counters as disjoint buckets", () => {
    // DSH reports TokenUsage in camelCase, and its counts are disjoint:
    // inputTokens is uncached input only, cache read/write are separate (billed
    // input = the three summed). Without these aliases all four buckets read 0
    // — only totalTokens survived — so the breakdown collapsed to a single
    // total row, per-message readouts vanished, and the ledger dropped the row
    // outright (usage_record skips a report whose four buckets sum to zero).
    const parsed = parseUsage({
      inputTokens: 1000,
      outputTokens: 50,
      cacheReadTokens: 200,
      cacheWriteTokens: 10,
      totalTokens: 1260,
    });
    expect(parsed).toMatchObject({
      input: 1000,
      output: 50,
      cacheRead: 200,
      cacheWrite: 10,
      total: 1260,
    });
    // Disjoint like claude: the cache volume must stay outside input (the
    // codex-only `cached_input_tokens` heuristic must not fire here).
    expect(
      parsed!.input + parsed!.output + parsed!.cacheRead + parsed!.cacheWrite,
    ).toBe(parsed!.total);
    // Every bucket survives the breakdown, so the stacked bar keeps its four
    // segments instead of falling back to the single total row.
    expect(
      usageBreakdown(
        { inputTokens: 1000, outputTokens: 50, cacheReadTokens: 200, cacheWriteTokens: 10, totalTokens: 1260 },
        100_000,
      )?.parts.map((p) => p.kind),
    ).toEqual(["input", "output", "cacheRead", "cacheWrite"]);
  });

  it("reads a flattened last-turn snapshot with the window copied on", () => {
    const parsed = parseUsage({
      input_tokens: 34_660,
      output_tokens: 85,
      total_tokens: 34_745,
      model_context_window: 475_000,
    });
    expect(parsed?.contextWindow).toBe(475_000);
    expect(parsed?.total).toBe(34_745);
  });

  it("keeps an explicit all-zero report distinct from window-only metadata", () => {
    const previous = {
      input_tokens: 900,
      output_tokens: 30,
      total_tokens: 930,
      model_context_window: 1_000,
    };
    const zero = {
      input_tokens: 0,
      output_tokens: 0,
      cache_read_input_tokens: 0,
      total_tokens: 0,
      model_context_window: 1_000,
    };
    expect(parseUsage(zero)).toMatchObject({ input: 0, output: 0, cacheRead: 0, total: 0 });
    expect(mergeUsage(zero, previous)).toEqual(zero);
    expect(mergeUsage({ model_context_window: 2_000 }, previous)).toEqual({
      ...previous,
      model_context_window: 2_000,
    });
  });

  it.each([
    {
      name: "OpenCode fresh plus cache",
      usage: { input_tokens: 100, output_tokens: 30, cache_read_input_tokens: 100, total_tokens: 230 },
    },
    {
      name: "Codex inclusive input",
      usage: { input_tokens: 200, output_tokens: 30, cached_input_tokens: 100, total_tokens: 230 },
    },
  ])("normalizes $name to the same disjoint billing buckets", ({ usage }) => {
    expect(parseUsage(usage)).toMatchObject({
      input: 100, output: 30, cacheRead: 100, cacheWrite: 0, total: 230,
    });
  });
});

describe("historyOccupancy", () => {
  it("selects message occupancy and preserves the newest valid window", () => {
    const billed = {
      input_tokens: 100,
      output_tokens: 30,
      cache_read_input_tokens: 100,
      total_tokens: 230,
      model_context_window: 1_000,
      context_usage: { input_tokens: 120, total_tokens: 120 },
    };
    const occupancy = historyOccupancy(
      [{ usage: billed }],
      { input_tokens: 999, total_tokens: 999 },
      { input_tokens: 10, model_context_window: 500 },
    );
    expect(occupancy).toEqual({ input_tokens: 120, total_tokens: 120, model_context_window: 1_000 });
  });

  it("retains the latest valid window across rows and handles a window-only update", () => {
    const rows = [
      { usage: { total_tokens: 110, model_context_window: 1_000 } },
      { usage: { total_tokens: 120, model_context_window: 0 } },
    ];
    expect(parseUsage(historyOccupancy(rows, null, null))).toMatchObject({ total: 120, contextWindow: 1_000 });
    const updated = historyOccupancy([...rows, { usage: { contextWindow: "2k" } }], null, null);
    expect(parseUsage(updated)).toMatchObject({ total: 120, contextWindow: 2_000 });
  });

  it("clears absent history but preserves previous counters for explicit window metadata", () => {
    const previous = { total_tokens: 110, model_context_window: 500 };
    expect(historyOccupancy([], null, previous)).toBeNull();
    expect(historyOccupancy([], { model_context_window: 1_000 }, previous)).toEqual({
      total_tokens: 110, model_context_window: 1_000,
    });
  });
});

describe("mergeUsage", () => {
  it("does not erase occupancy with an empty terminal report", () => {
    const previous = { total_tokens: 120, model_context_window: 1000 };
    expect(mergeUsage({}, previous)).toEqual(previous);
  });

  it("keeps a previously reported context window", () => {
    const merged = mergeUsage(
      { input_tokens: 10, output_tokens: 2, total_tokens: 12 },
      { input_tokens: 8, output_tokens: 1, total_tokens: 9, model_context_window: 475_000 },
    );
    expect(merged).toMatchObject({
      input_tokens: 10,
      total_tokens: 12,
      model_context_window: 475_000,
    });
  });

  it("folds a window-only report into the previous tokens instead of replacing them", () => {
    const merged = mergeUsage(
      { contextWindow: 1_000_000, model_context_window: 1_000_000 },
      { input_tokens: 900_000, output_tokens: 50, total_tokens: 900_050, model_context_window: 200_000 },
    );
    expect(merged).toMatchObject({
      input_tokens: 900_000,
      total_tokens: 900_050,
      model_context_window: 1_000_000,
    });
  });
});

describe("usageBreakdown", () => {
  it.each([0, -1, NaN, Infinity])("hides the percentage for an invalid capacity %s", capacity => {
    expect(usageBreakdown({ input_tokens: 0, output_tokens: 0 }, capacity)).toBeNull();
  });

  /** 验证空用量安全返回 null */
  it("returns null when usage cannot be parsed", () => {
    expect(usageBreakdown(null, 200000)).toBeNull();
  });

  /** 验证按调用方解析出的 maxTokens 计算百分比 */
  it("computes pct against the provided maxTokens", () => {
    const breakdown = usageBreakdown(
      { input_tokens: 10000, output_tokens: 2000, total_tokens: 12000 },
      200000,
    );
    expect(breakdown).not.toBeNull();
    // 12000 / 200000 = 6%
    expect(breakdown?.pct).toBe(6);
    // 分段相加必须等于 total (10000 + 2000 = 12000)
    const sumSegments = breakdown?.parts.reduce((sum, p) => sum + p.tokens, 0);
    expect(sumSegments).toBe(12000);
  });

  /** 验证畸形 payload 的负 token 不会得到负百分比 */
  it("clamps pct at zero for negative token counts", () => {
    const breakdown = usageBreakdown(
      { input_tokens: -5000, output_tokens: 0, total_tokens: -5000 },
      200000,
    );
    expect(breakdown?.pct).toBe(0);
  });
});
