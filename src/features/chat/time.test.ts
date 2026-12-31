import * as fc from "fast-check";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { calendarTime, nextTimeChange, relativeTime } from "./time";

const now = new Date(2026, 11, 27, 16, 57, 39).getTime();

beforeEach(() => {
  vi.useFakeTimers({ now });
});

afterEach(() => {
  vi.useRealTimers();
});

it("shows the recorded local time after a clock rollback, or the date across midnight", () => {
  const later = new Date(2026, 11, 27, 22, 15, 1);
  const tomorrow = new Date(2026, 11, 28, 0, 5);
  expect(relativeTime(later.getTime())).toBe("22:15");
  expect(relativeTime(tomorrow.getTime())).toBe(tomorrow.toLocaleDateString());
  expect(relativeTime(now - 8 * 3_600_000)).toBe("8小时");
});

it("reserves 刚刚 for the first elapsed minute", () => {
  expect(relativeTime(now + 1)).toBe("16:57");
  fc.assert(fc.property(
    fc.oneof(
      fc.integer({ min: -86_400_000, max: 86_400_000 }),
      fc.integer({ min: -1, max: 60_000 }),
      fc.constantFrom(-1, 0, 59_999, 60_000),
    ),
    (age) => (relativeTime(now - age) === "刚刚") === (age >= 0 && age < 60_000),
  ));
});

it("changes a creation date only at the start and end of its local day", () => {
  const created = new Date(2027, 0, 9, 8, 5).getTime();
  const start = new Date(2027, 0, 9).getTime();
  const end = new Date(2027, 0, 10).getTime();
  expect(calendarTime(null)).toBe("");
  expect(calendarTime(created)).toBe("01/09");
  expect(nextTimeChange(created, now, "calendar")).toBe(start);
  vi.setSystemTime(start);
  expect(calendarTime(created)).toBe("08:05");
  expect(nextTimeChange(created, start, "calendar")).toBe(end);
  vi.setSystemTime(end);
  expect(calendarTime(created)).toBe("01/09");
  expect(nextTimeChange(created, end, "calendar")).toBe(Infinity);
});

it("schedules the next actual label change until the 30-day cutoff", () => {
  const day = 86_400_000;
  fc.assert(fc.property(
    fc.oneof(
      fc.integer({ min: 0, max: 30 * day - 1 }),
      fc.constantFrom(0, 59_999, 60_000, 3_599_999, day - 1, 30 * day - 1),
    ),
    (age) => {
      const ms = now - age;
      const next = nextTimeChange(ms, now);
      vi.setSystemTime(now);
      const before = relativeTime(ms);
      vi.setSystemTime(next - 1);
      expect(relativeTime(ms)).toBe(before);
      vi.setSystemTime(next);
      expect(relativeTime(ms)).not.toBe(before);
    },
  ));
  expect(nextTimeChange(now - 30 * day, now)).toBe(Infinity);
});

it("keeps static labels, missing timestamps and older dates intact", () => {
  expect(relativeTime("1h")).toBe("1h");
  expect(relativeTime(null)).toBe("");
  expect(relativeTime(0)).toBe("");
  expect(relativeTime(NaN)).toBe("");
  expect(relativeTime(Infinity)).toBe("");
  expect(relativeTime(now - 60_000)).toBe("1分钟");
  expect(relativeTime(now - 86_400_000)).toBe("1天");
  const old = now - 30 * 86_400_000;
  expect(relativeTime(old)).toBe(new Date(old).toLocaleDateString());
});
