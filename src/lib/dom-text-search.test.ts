import { describe, expect, it } from "vitest";
import { findStringMatches, findTextMatches } from "./dom-text-search";

function matched(text: string, query: string, options = {}) {
  return findStringMatches(text, query, options).map(({ start, end }) => text.slice(start, end));
}

describe("case-insensitive literal search", () => {
  it("keeps offsets on the source text after a character that grows when lower-cased", () => {
    // Using offsets from the lower-cased copy shifted each match one UTF-16
    // code unit too far to the right for every preceding "İ".
    expect(matched("İstanbul office, then the office again", "office")).toEqual(["office", "office"]);
    expect(matched("İzmir İstanbul", "i\u0307stanbul")).toEqual(["İstanbul"]);
  });

  it("never counts the same source character in two matches", () => {
    // Each hit starts on one letter's combining dot and ends on the next i.
    expect(findStringMatches("İİİ", "\u0307i")).toEqual([{ start: 0, end: 2 }]);
    expect(findStringMatches("İİİİ", "\u0307i")).toEqual([
      { start: 0, end: 2 },
      { start: 2, end: 4 },
    ]);
    expect(findStringMatches("İ İ İ", "\u0307 i", { wholeWord: true })).toEqual([
      { start: 0, end: 3 },
    ]);
  });

  it("maps either part of an expanded letter to the whole source character", () => {
    for (const query of ["i", "\u0307", "İ"]) {
      expect(findStringMatches("İ🙂İ", query)).toEqual([
        { start: 0, end: 1 },
        { start: 3, end: 4 },
      ]);
    }
  });

  it("checks whole words on the source text", () => {
    expect(matched("İİ word sword", "word", { wholeWord: true })).toEqual(["word"]);
  });

  it("highlights the right range of a DOM text node", () => {
    const root = document.createElement("div");
    root.textContent = "İstanbul office";
    const [match] = findTextMatches(root, "Office");
    expect(match.node).toBe(root.firstChild);
    expect([match.start, match.end]).toEqual([9, 15]);
    const range = document.createRange();
    range.setStart(match.node, match.start);
    range.setEnd(match.node, match.end);
    expect(range.toString()).toBe("office");
  });

  it("leaves ordinary text unchanged", () => {
    expect(findStringMatches("Foo foo FOO", "foo")).toEqual([
      { start: 0, end: 3 },
      { start: 4, end: 7 },
      { start: 8, end: 11 },
    ]);
  });
});
