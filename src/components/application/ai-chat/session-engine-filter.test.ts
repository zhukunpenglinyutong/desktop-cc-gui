import * as fc from "fast-check";
import { describe, expect, it } from "vitest";
import type { AiChatRepo, AiChatThread } from "./sidebar-types";
import {
  engineSessionCounts,
  groupThreadsByEngine,
  parseSessionEngineFilter,
  sortSidebarThreads,
  threadMatchesEngines,
  toggleFilterEngine,
} from "./session-engine-filter";

const thread = (id: string, engine?: string): AiChatThread => ({ id, label: id, engine, time: "" });

describe("toggleFilterEngine", () => {
  const all = ["claude", "codex", "kimi"];

  it("unchecking an engine hides only that engine", () => {
    expect(toggleFilterEngine([], "codex", all)).toEqual(["codex"]);
  });

  it("re-checking the last hidden engine returns to 'all' (empty)", () => {
    expect(toggleFilterEngine(["codex"], "codex", all)).toEqual([]);
  });

  it("the last checked engine cannot be unchecked", () => {
    const hidden = ["codex", "kimi"];
    expect(toggleFilterEngine(hidden, "claude", all)).toBe(hidden);
  });

  it("hides a second engine on top of the first", () => {
    expect(toggleFilterEngine(["codex"], "kimi", all)).toEqual(["codex", "kimi"]);
  });
});

describe("engineSessionCounts", () => {
  it("counts worktree threads, sorts by count and keeps session-less hidden engines", () => {
    const repos: AiChatRepo[] = [
      {
        label: "a",
        threads: [thread("1", "codex"), thread("2", "claude"), thread("3", "codex")],
        worktrees: [{ label: "wt", threads: [thread("4", "claude"), thread("5", "claude")] }],
      },
      { label: "b", threads: [thread("6")] },
    ];
    expect(engineSessionCounts(repos, ["kimi"])).toEqual([
      { engine: "claude", count: 3 },
      { engine: "codex", count: 2 },
      { engine: "kimi", count: 0 },
    ]);
  });

  it("keeps rows in place when toggling engines with equal counts", () => {
    const repos: AiChatRepo[] = [
      { label: "a", threads: [thread("1", "gemini"), thread("2", "claude"), thread("3", "codex")] },
    ];
    const order = (hidden: string[]) => engineSessionCounts(repos, hidden).map((row) => row.engine);
    expect(order([])).toEqual(["claude", "codex", "gemini"]);
    expect(order(["gemini"])).toEqual(["claude", "codex", "gemini"]);
    expect(order(["codex", "claude"])).toEqual(["claude", "codex", "gemini"]);
  });
});

describe("threadMatchesEngines", () => {
  it("matches everything when nothing is hidden", () => {
    expect(threadMatchesEngines(thread("1"), [])).toBe(true);
  });

  it("drops only the hidden engines' threads", () => {
    expect(threadMatchesEngines(thread("1", "codex"), ["codex"])).toBe(false);
    expect(threadMatchesEngines(thread("2", "claude"), ["codex"])).toBe(true);
  });

  it("shows an engine whose first session arrives after the filter was set", () => {
    expect(threadMatchesEngines(thread("3", "gemini"), ["codex"])).toBe(true);
  });

  it("keeps engine-less threads visible", () => {
    expect(threadMatchesEngines(thread("4"), ["codex"])).toBe(true);
  });
});

describe("groupThreadsByEngine", () => {
  it("orders groups by their newest session and keeps row order inside", () => {
    const groups = groupThreadsByEngine([
      thread("1", "codex"),
      thread("2", "claude"),
      thread("3", "codex"),
    ]);
    expect(groups.map((g) => [g.engine, g.threads.map((t) => t.id)])).toEqual([
      ["codex", ["1", "3"]],
      ["claude", ["2"]],
    ]);
  });
});

describe("parseSessionEngineFilter", () => {
  it("rejects non-objects and drops malformed fields", () => {
    expect(parseSessionEngineFilter(null)).toBeNull();
    expect(parseSessionEngineFilter("x")).toBeNull();
    expect(
      parseSessionEngineFilter({ hidden: ["codex", 3, "", "codex"], grouped: "yes" }),
    ).toEqual({ hidden: ["codex"], grouped: false, sortBy: "updatedAt", direction: "desc" });
  });

  it("keeps stored filters and validates both sort choices independently", () => {
    expect(parseSessionEngineFilter({ hidden: ["pi"], grouped: true, direction: "asc" })).toEqual({
      hidden: ["pi"], grouped: true, sortBy: "updatedAt", direction: "asc",
    });
    expect(parseSessionEngineFilter({ sortBy: "createdAt", direction: "bad" })).toMatchObject({
      sortBy: "createdAt", direction: "desc",
    });
    expect(parseSessionEngineFilter({ sortBy: "oops", direction: "asc" })).toMatchObject({
      sortBy: "updatedAt", direction: "asc",
    });
  });
});

describe("sortSidebarThreads", () => {
  const rows = [
    { ...thread("draft"), isDraft: true },
    { ...thread("p"), pinned: true, time: 20, createdAt: 1 },
    { ...thread("q"), pinned: true, time: 10, createdAt: 2 },
    { ...thread("a"), time: 50, createdAt: 5 },
    { ...thread("x"), time: 40, createdAt: null },
    { ...thread("b"), time: 30, createdAt: 9 },
    { ...thread("c"), time: null, createdAt: 4 },
  ];

  it.each([
    ["updatedAt", "desc", "draft p q a x b c"],
    ["updatedAt", "asc", "draft q p b x a c"],
    ["createdAt", "desc", "draft q p b a c x"],
    ["createdAt", "asc", "draft p q c a b x"],
  ] as const)("orders by %s %s within each pin tier, missing dates last", (field, direction, expected) => {
    const original = rows.slice();
    const sorted = sortSidebarThreads(rows, field, direction);
    expect(sorted.map(row => row.id)).toEqual(expected.split(" "));
    expect(rows).toEqual(original);
    if (field === "updatedAt" && direction === "desc") expect(sorted).toBe(rows);
  });

  it("does not move equal creation dates when a reply reorders the catalog", () => {
    const a = { ...thread("a"), time: 32, createdAt: 1 };
    const b = { ...thread("b"), time: 31, createdAt: 1 };
    const order = (input: AiChatThread[]) => sortSidebarThreads(input, "createdAt", "desc").map(row => row.id);
    expect(order([a, b])).toEqual(order([{ ...b, time: 33 }, a]));
  });

  it("keeps creation order independent of the update order, including missing times and ties", () => {
    fc.assert(fc.property(
      fc.array(fc.record({
        pinned: fc.boolean(),
        createdAt: fc.option(fc.integer({ min: 1, max: 4 })),
        time: fc.integer({ min: 1, max: 20 }),
      })),
      fc.constantFrom("asc" as const, "desc" as const),
      (input, direction) => {
        const sessions = input.map((item, index) => ({ ...thread(String(index)), ...item }));
        const changed = sessions.map(item => ({ ...item, time: 21 - item.time })).reverse();
        const ids = (items: AiChatThread[]) => sortSidebarThreads(items, "createdAt", direction).map(item => item.id);
        expect(ids(changed)).toEqual(ids(sessions));
      },
    ));
  });
});
