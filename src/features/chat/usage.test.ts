import { describe, expect, it } from "vitest";
import { mergeUsage, occupancyUsageOf, parseUsage, reportedContextWindow } from "./usage";
import { usageBreakdown } from "./components/usage-breakdown";

describe("parseUsage", () => {
  it("recognizes 1M metadata before tokens arrive and rejects invalid capacities", () => {
    expect(reportedContextWindow({ contextWindow: "1M" })).toBe(1_000_000);
    for (const value of [0, -1, Infinity, "-1M", "unknown"]) {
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
});

describe("mergeUsage", () => {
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

describe("usageBreakdown", () => {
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

  it("keeps ring and breakdown aligned for agy stream-json cache_read_tokens vs exclusive cache engines", () => {
    // Official Google Antigravity stream-json example: input (10418) + output (589) = total (11007),
    // so cache_read_tokens (8113) is included inside input_tokens and must not be double-counted.
    const agyStream = {
      input_tokens: 10_418,
      output_tokens: 589,
      cache_read_tokens: 8_113,
      total_tokens: 11_007,
    };
    const parsed = parseUsage(agyStream);
    expect(parsed).toMatchObject({
      input: 2_305,
      output: 589,
      cacheRead: 8_113,
      cacheWrite: 0,
      total: 11_007,
    });
    const breakdown = usageBreakdown(agyStream, 200_000);
    expect(breakdown?.pct).toBe(6);
    const segmentSum = breakdown?.parts.reduce((sum, p) => sum + p.tokens, 0);
    expect(segmentSum).toBe(11_007);
    expect(Math.round((segmentSum! / 200_000) * 100)).toBe(6);

    // Exclusive-cache engines (e.g. Claude `cache_read_input_tokens`) keep input untouched.
    const claudeExclusive = {
      input_tokens: 2_305,
      output_tokens: 589,
      cache_read_input_tokens: 8_113,
    };
    const claudeParsed = parseUsage(claudeExclusive);
    expect(claudeParsed).toMatchObject({
      input: 2_305,
      output: 589,
      cacheRead: 8_113,
      total: 11_007,
    });

    const acpFinal = {
      inputTokens: 40000,
      outputTokens: 500,
      cacheRead: 1000,
      totalTokens: 41500,
      model_context_window: 1_048_576,
      context_usage: {
        input_tokens: 18370,
        total_tokens: 18370,
        model_context_window: 1_048_576,
      },
    };
    const occ = occupancyUsageOf(acpFinal);
    expect(reportedContextWindow(occ)).toBe(1_048_576);
    expect(usageBreakdown(occ, 1_048_576)).toEqual({
      pct: 2,
      parts: [{ kind: "input", tokens: 18370 }],
    });
  });

  it("distinguishes window-only metadata from an explicit used=0 reset in mergeUsage", () => {
    const prev = { input_tokens: 44_000, total_tokens: 44_000, model_context_window: 200_000 };
    // Window-only report refines denominator while keeping existing 44,000 occupancy.
    const refined = mergeUsage({ model_context_window: 1_048_576 }, prev);
    expect(refined).toMatchObject({
      input_tokens: 44_000,
      total_tokens: 44_000,
      model_context_window: 1_048_576,
    });

    // Explicit zero-token report resets occupancy from 22% down to 0%.
    const reset = mergeUsage(
      { input_tokens: 0, total_tokens: 0, model_context_window: 1_048_576 },
      prev,
    );
    expect(reset).toEqual({
      input_tokens: 0,
      total_tokens: 0,
      model_context_window: 1_048_576,
    });
    expect(usageBreakdown(reset, 1_048_576)).toEqual({
      pct: 0,
      parts: [{ kind: "total", tokens: 0 }],
    });
  });

  /** 验证零用量但带真实窗口的 usage_update 返回 0% */
  it("reports 0% for a zero-token usage_update with a real window", () => {
    const usage = { input_tokens: 0, total_tokens: 0, model_context_window: 1_048_576 };
    expect(reportedContextWindow(usage)).toBe(1_048_576);
    expect(usageBreakdown(usage, 1_048_576)).toEqual({
      pct: 0,
      parts: [{ kind: "total", tokens: 0 }],
    });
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
});
