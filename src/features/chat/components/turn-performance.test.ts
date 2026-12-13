import { describe, expect, it } from "vitest";
import { turnPerformance } from "./turn-performance";

describe("turnPerformance", () => {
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

  it("uses only output tokens paired with the measured generation spans", () => {
    expect(turnPerformance({ output_tokens: 300 }, 500, false, 100)).toEqual({
      tokensPerSecond: 200,
      cacheHitPercent: null,
      cacheReadTokens: null,
    });
  });

  it("rejects invalid generation windows and empty prompt denominators", () => {
    expect(turnPerformance({ output_tokens: 50, cacheRead: 0 }, -10)).toEqual({
      tokensPerSecond: null,
      cacheHitPercent: null,
      cacheReadTokens: 0,
    });
  });
});
