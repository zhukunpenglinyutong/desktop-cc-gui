import { describe, expect, it } from "vitest";
import type { AiChatRepo, AiChatThread } from "./sidebar-types";
import {
  engineSessionCounts,
  groupThreadsByEngine,
  parseSessionEngineFilter,
  threadMatchesEngines,
  toggleFilterEngine,
} from "./session-engine-filter";

const thread = (id: string, engine?: string): AiChatThread => ({ id, label: id, engine, time: "" });

describe("toggleFilterEngine", () => {
  const all = ["claude", "codex", "kimi"];

  it("first uncheck from 'all' keeps every other engine", () => {
    expect(toggleFilterEngine([], "codex", all)).toEqual(["claude", "kimi"]);
  });

  it("re-checking the last missing engine returns to 'all' (empty)", () => {
    expect(toggleFilterEngine(["claude", "kimi"], "codex", all)).toEqual([]);
  });

  it("the last checked engine cannot be unchecked", () => {
    const selected = ["claude"];
    expect(toggleFilterEngine(selected, "claude", all)).toBe(selected);
  });

  it("checks an extra engine without returning to 'all'", () => {
    expect(toggleFilterEngine(["claude"], "kimi", all)).toEqual(["claude", "kimi"]);
  });
});

describe("engineSessionCounts", () => {
  it("counts worktree threads, sorts by count and keeps session-less selected engines", () => {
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
});

describe("threadMatchesEngines", () => {
  it("matches everything when no engine is selected", () => {
    expect(threadMatchesEngines(thread("1"), [])).toBe(true);
  });

  it("drops engine-less threads once a filter is active", () => {
    expect(threadMatchesEngines(thread("1"), ["claude"])).toBe(false);
    expect(threadMatchesEngines(thread("2", "claude"), ["claude"])).toBe(true);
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
      parseSessionEngineFilter({ engines: ["claude", 3, "", "claude"], grouped: "yes" }),
    ).toEqual({ engines: ["claude"], grouped: false });
  });
});
