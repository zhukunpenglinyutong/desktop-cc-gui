import { describe, expect, it } from "vitest";
import { findStringMatches, findTextMatches } from "./dom-text-search";

function matched(text: string, query: string, options = {}) {
  return findStringMatches(text, query, options).map(({ start, end }) => text.slice(start, end));
}

describe("case-insensitive literal search", () => {
  it("keeps offsets on the source text after a character that grows when lower-cased", () => {
    // "İ".toLowerCase() is two code units, so offsets into the lower-cased
    // copy used to land one character early for every "İ" before a match.
    expect(matched("İstanbul office, then the office again", "office")).toEqual(["office", "office"]);
    expect(matched("İzmir İstanbul", "i̇stanbul")).toEqual(["İstanbul"]);
  });

  it("checks whole words on the source text", () => {
    expect(matched("İİ word sword", "word", { wholeWord: true })).toEqual(["word"]);
  });

  it("highlights the right range of a DOM text node", () => {
    const root = document.createElement("div");
    root.textContent = "İstanbul office";
    const [match] = findTextMatches(root, "Office");
    expect(match.node.nodeValue?.slice(match.start, match.end)).toBe("office");
  });

  it("leaves ordinary text unchanged", () => {
    expect(findStringMatches("Foo foo FOO", "foo")).toEqual([
      { start: 0, end: 3 },
      { start: 4, end: 7 },
      { start: 8, end: 11 },
    ]);
  });
});
