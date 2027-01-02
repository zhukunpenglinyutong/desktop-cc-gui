import { describe, expect, it } from "vitest";
import { formatDuration } from "./format-duration";

describe("formatDuration minute boundary", () => {
  it("carries to minutes instead of rounding up to 60.0s", () => {
    expect(formatDuration(59949)).toBe("59.9s");
    expect(formatDuration(59950)).toBe("1m");
    expect(formatDuration(59999)).toBe("1m");
    expect(formatDuration(60999)).toBe("1m");
    expect(formatDuration(61000)).toBe("1m1s");
    expect(formatDuration(119999)).toBe("1m59s");
    expect(formatDuration(120000)).toBe("2m");
  });
});
