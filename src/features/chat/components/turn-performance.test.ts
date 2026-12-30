import { describe, expect, it } from "vitest";
import { turnPerformance } from "./turn-performance";

describe("turnPerformance", () => {
  it.each([undefined, true])("rejects contradictory and absent Codex reads even with flag %s", flag => {
    const counters = { input_tokens: 0, cached_input_tokens: 40, output_tokens: 20, total_tokens: 20 };
    expect(turnPerformance(counters, 200, flag)).toMatchObject({ tokensPerSecond: 100, cacheHitPercent: null });
    expect(turnPerformance({ input_tokens: 100 }, null, flag).cacheHitPercent).toBeNull();
    expect(turnPerformance({ input_tokens: 100, cached_input_tokens: 0 }, null, flag).cacheHitPercent).toBe(0);
  });

  it("hides cache rate when fresh input is absent instead of fabricating a denominator", () => {
    expect(turnPerformance({ output_tokens: 20, cache_read: 50 }, 200).cacheHitPercent).toBeNull();
    expect(turnPerformance({ input_tokens: 0, output_tokens: 20, cache_read: 50 }, 200).cacheHitPercent).toBe(100);
  });
  it("calculates output speed and cache hit rate from one turn's usage", () => {
    expect(turnPerformance({
      input_tokens: 400,
      output_tokens: 300,
      cache_read_input_tokens: 600,
    }, 1500)).toEqual({
      tokensPerSecond: 200,
      cacheHitPercent: 60,
      cacheReadTokens: 600,
    });
  });

  it("does not invent speed or cache metrics when the engine did not report them", () => {
    expect(turnPerformance({ input_tokens: 100, output_tokens: 50 }, null, false)).toEqual({
      tokensPerSecond: null,
      cacheHitPercent: null,
      cacheReadTokens: null,
    });
  });

  it("keeps an explicitly reported zero cache hit distinct from unsupported metrics", () => {
    expect(turnPerformance({ input_tokens: 100, output_tokens: 50, cacheRead: 0 }, 0)).toEqual({
      tokensPerSecond: null,
      cacheHitPercent: 0,
      cacheReadTokens: 0,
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
  ])("uses the shared 200-token prompt denominator for $name", ({ usage }) => {
    expect(turnPerformance(usage, 300).cacheHitPercent).toBe(50);
    expect(turnPerformance(usage, 300).cacheReadTokens).toBe(100);
  });
  it("keeps explicit zero cache reads at 0% and hides a missing read field", () => {
    expect(turnPerformance({ input_tokens: 200, output_tokens: 30, cache_read_input_tokens: 0 }, 300)).toMatchObject({
      cacheHitPercent: 0,
      cacheReadTokens: 0,
    });
    expect(turnPerformance({ input_tokens: 200, output_tokens: 30 }, 300)).toMatchObject({
      cacheHitPercent: null,
      cacheReadTokens: null,
    });
  });

  it("uses only output tokens paired with the measured generation spans", () => {
    expect(turnPerformance({ output_tokens: 300 }, 500, false, 100)).toEqual({
      tokensPerSecond: 200,
      cacheHitPercent: null,
      cacheReadTokens: null,
    });
  });

  it("never renders invalid rates or negative counters", () => {
    expect(turnPerformance({ input_tokens: 1, cacheRead: 2, cacheWrite: -2 }, 1)
      .cacheHitPercent).toBeCloseTo(200 / 3);
    expect(turnPerformance({ output_tokens: 5 }, Number.MIN_VALUE).tokensPerSecond).toBeNull();
    expect(turnPerformance({}, 10, false, Infinity).tokensPerSecond).toBeNull();
  });

  it("rejects invalid generation windows and empty prompt denominators", () => {
    expect(turnPerformance({ output_tokens: 50, cacheRead: 0 }, -10)).toEqual({
      tokensPerSecond: null,
      cacheHitPercent: null,
      cacheReadTokens: 0,
    });
  });
});
