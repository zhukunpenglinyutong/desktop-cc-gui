import * as fc from "fast-check";
import { describe, expect, it, vi } from "vitest";
import type { Message } from "@/lib/ipc";
import {
  countEditLines,
  createEditLineStatsBuilder,
  parseEditArgs,
  parseFileEditArgs,
  previewEditLines,
  type DiffLine,
  type EditArgs,
} from "./edit-line-stats";

function editRow(seq: number, path: string, args: unknown, text = "edit · Applying"): Message {
  return { seq, role: "tool", text, ts: null, path, args } as Message;
}

describe("countEditLines", () => {
  it("counts +/- rows of a unified patch", () => {
    const stat = countEditLines({
      file_path: "src/a.ts",
      patch: "@@ -1,4 +1,5 @@\n ctx\n-gone\n-also gone\n+fresh\n+more\n+tail\n ctx2",
    });
    expect(stat).toEqual({ additions: 3, deletions: 2 });
  });

  it("excludes paired file headers from counts and preserves them in bounded previews", () => {
    const patch = "--- a/foo\n+++ b/foo\n@@ -1 +1 @@\n-old\n+new";
    expect(countEditLines({ patch })).toEqual({ additions: 1, deletions: 1 });
    const rows: DiffLine[] = [
      { type: "header", text: "--- a/foo" },
      { type: "header", text: "+++ b/foo" },
      { type: "header", text: "@@ -1 +1 @@" },
      { type: "del", text: "old", oldLineNo: 1 },
      { type: "add", text: "new", newLineNo: 1 },
    ];
    for (const limit of [0, 1, 2, 3, Infinity]) checkWindow({ patch }, rows, limit);
  });

  it("counts header-like lines inside a hunk and detects the next file only after it ends", () => {
    const patch = [
      "--- a/foo", "+++ b/foo", "@@ -7,3 +9,3 @@", " before", "--- removed", "+++ added", " after",
      "@@ -20 +30 @@", "--- more", "+++ changes",
    ].join("\r\n");
    expect(parseFileEditArgs({ patch }, "/work", "foo")?.patch).toBe(patch);
    expect(countEditLines({ patch })).toEqual({ additions: 2, deletions: 2 });
    expect(previewEditLines({ patch }, Infinity).lines.slice(4, 6)).toEqual([
      { type: "del", text: "-- removed\r", oldLineNo: 8 },
      { type: "add", text: "++ added\r", newLineNo: 10 },
    ]);
    const combined = patch + "\n--- a/bar\n+++ b/bar\n@@ -0,0 +1 @@\n+other";
    expect(parseFileEditArgs({ patch: combined }, "/work", "foo")).toBeNull();
    expect(countEditLines({ patch: combined })).toEqual({ additions: 3, deletions: 2 });
  });

  it("counts the changed span of an old/new string pair, ignoring common context", () => {
    const stat = countEditLines({
      old_string: "keep\nold one\nold two\ntail",
      new_string: "keep\nnew one\ntail",
    });
    expect(stat).toEqual({ additions: 1, deletions: 2 });
  });

  it("counts a whole-file content write as pure additions", () => {
    expect(countEditLines({ path: "src/new.ts", content: "a\nb\nc" })).toEqual({
      additions: 3,
      deletions: 0,
    });
  });

  it("prefers the patch over the string pair, matching the diff viewer", () => {
    const stat = countEditLines({
      patch: "@@ -1 +1 @@\n-x\n+y",
      old_string: "1\n2\n3\n4\n5",
      new_string: "",
    });
    expect(stat).toEqual({ additions: 1, deletions: 1 });
  });

  it("returns null when the args carry no edit payload", () => {
    expect(countEditLines({ file_path: "src/a.ts", offset: 10 })).toBeNull();
    expect(countEditLines(undefined)).toBeNull();
    expect(countEditLines("edit src/a.ts")).toBeNull();
  });
});

describe("createEditLineStatsBuilder", () => {
  it("reuses unchanged tool statistics and aggregate identity during streaming", () => {
    const build = createEditLineStatsBuilder();
    const readContent = vi.fn(() => "a\nb");
    const tool = editRow(1, "src/a.ts", { get content() { return readContent(); } });
    const first = build([tool]);
    const reads = readContent.mock.calls.length;
    expect(reads).toBeGreaterThan(0);
    expect(build([tool, { seq: 2, role: "assistant", text: "growing" } as Message])).toBe(first);
    expect(readContent).toHaveBeenCalledTimes(reads);
    expect(build([tool, editRow(3, "src/a.ts", { content: "c" })]).get("src/a.ts"))
      .toEqual({ additions: 3, deletions: 0 });
    expect(readContent).toHaveBeenCalledTimes(reads);
    expect(first.get("src/a.ts")).toEqual({ additions: 2, deletions: 0 });
  });

  it("invalidates replaced messages, prepended history and removed tools without sharing sessions", () => {
    const build = createEditLineStatsBuilder();
    const tool = editRow(1, "a.ts", { content: "a" });
    const first = build([tool]);
    expect(build([{ ...tool, args: { content: "a\nb" } }]).get("a.ts")?.additions).toBe(2);
    expect(build([editRow(0, "b.ts", { content: "old" }), tool]).size).toBe(2);
    expect(build([]).size).toBe(0);
    expect(createEditLineStatsBuilder()([editRow(1, "a.ts", { content: "other\nsession" })])
      .get("a.ts")?.additions).toBe(2);
    expect(first.get("a.ts")?.additions).toBe(1);
  });
  it("counts gitignored paths git status never reports", () => {
    const stats = createEditLineStatsBuilder()([
      editRow(1, ".omp/docs/x.md", { old_string: "one\ntwo", new_string: "uno" }),
    ]);
    expect(stats.get(".omp/docs/x.md")).toEqual({ additions: 1, deletions: 2 });
  });

  it("accumulates repeated edits of one path instead of the last winning", () => {
    const stats = createEditLineStatsBuilder()([
      editRow(1, "src/a.ts", { content: "a\nb" }),
      editRow(2, "src/a.ts", { old_string: "x\ny\nz", new_string: "" }),
      editRow(3, "src/a.ts", { patch: "@@ -1 +1,2 @@\n+p\n+q" }),
    ]);
    expect(stats.get("src/a.ts")).toEqual({ additions: 4, deletions: 3 });
  });

  it("ignores non-file targets carrying a URI scheme", () => {
    const stats = createEditLineStatsBuilder()([
      editRow(1, "xd://ast_edit", { content: "a\nb\nc" }),
      editRow(2, "src/a.ts", { content: "a" }),
    ]);
    expect([...stats.keys()]).toEqual(["src/a.ts"]);
  });

  it("skips rows that are not edit-class tools", () => {
    const stats = createEditLineStatsBuilder()([
      editRow(1, "src/a.ts", { content: "a\nb" }, "read · Reading the file"),
      { seq: 2, role: "assistant", text: "write", ts: null } as Message,
    ]);
    expect(stats.size).toBe(0);
  });
});

// Independent split-based references for valid edit arguments. The viewer
// must return the same prefix and numbering, including trailing empty rows.
function referenceDiff(oldString?: string, newString?: string): DiffLine[] {
  const a = oldString ? oldString.split("\n") : [];
  const b = newString ? newString.split("\n") : [];
  let start = 0, endA = a.length, endB = b.length;
  while (start < endA && start < endB && a[start] === b[start]) start++;
  while (endA > start && endB > start && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  return [
    ...a.slice(0, start).map((text, i): DiffLine => ({ type: "ctx", text, oldLineNo: i + 1, newLineNo: i + 1 })),
    ...a.slice(start, endA).map((text, i): DiffLine => ({ type: "del", text, oldLineNo: start + i + 1 })),
    ...b.slice(start, endB).map((text, i): DiffLine => ({ type: "add", text, newLineNo: start + i + 1 })),
    ...a.slice(endA).map((text, i): DiffLine => ({ type: "ctx", text, oldLineNo: endA + i + 1, newLineNo: endB + i + 1 })),
  ];
}

function referencePatch(patch: string): DiffLine[] {
  let old = 1, next = 1;
  return patch.split("\n").map((raw): DiffLine => {
    if (raw.startsWith("@@")) {
      const match = raw.match(/@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
      if (match) [old, next] = [Number(match[1]), Number(match[2])];
      return { type: "header", text: raw };
    }
    if (raw[0] === "-") return { type: "del", text: raw.slice(1), oldLineNo: old++ };
    if (raw[0] === "+") return { type: "add", text: raw.slice(1), newLineNo: next++ };
    return { type: "ctx", text: raw.replace(/^ /, ""), oldLineNo: old++, newLineNo: next++ };
  });
}

function checkWindow(edit: EditArgs, full: DiffLine[], limit: number) {
  expect(previewEditLines(edit, limit)).toEqual({
    lines: full.slice(0, limit),
    total: full.length,
    addCount: full.filter(row => row.type === "add").length,
    delCount: full.filter(row => row.type === "del").length,
  });
}

describe("large edit payloads", () => {
  it("keeps the shared leading empty line when a prefix is inserted or removed", () => {
    for (const [oldString, newString] of [["\n", "x\n\n"], ["\nx", "🙂\n\nx"], ["🙂\n\nx", "\nx"]]) {
      const full = referenceDiff(oldString, newString);
      expect(previewEditLines({ oldString, newString }, Infinity).lines).toEqual(full);
      expect(countEditLines({ oldString, newString })).toEqual({
        additions: oldString.startsWith("\n") ? 1 : 0,
        deletions: oldString.startsWith("\n") ? 0 : 1,
      });
    }
  });

  it("agrees with the full parser for generated edits and windows", () => {
    const line = fc.constantFrom("", "a", "b", "中文🙂", " \t", "line\r", "e\u0301");
    const text = fc.array(line, { maxLength: 10 }).map(lines => lines.join("\n"));
    fc.assert(fc.property(text, text, fc.nat(14), (oldString, newString, limit) => {
      if (!oldString && !newString) return;
      const full = referenceDiff(oldString, newString);
      checkWindow({ oldString, newString }, full, limit);
      checkWindow({ oldString, newString }, full, Infinity);
    }), { seed: 904, numRuns: 500 });
  });

  it("keeps suffix order without quadratic array prepends", () => {
    const suffix = Array.from({ length: 2000 }, (_, index) => `line ${index}`).join("\n");
    const prepend = vi.spyOn(Array.prototype, "unshift");
    let lines: DiffLine[];
    let prepends: number;
    try {
      lines = previewEditLines({ oldString: `old\n${suffix}`, newString: `new\n${suffix}` }, Infinity).lines;
      prepends = prepend.mock.calls.length;
    } finally {
      prepend.mockRestore();
    }
    expect(prepends).toBe(0);
    expect(lines!.slice(0, 3)).toEqual([
      { type: "del", text: "old", oldLineNo: 1 },
      { type: "add", text: "new", newLineNo: 1 },
      { type: "ctx", text: "line 0", oldLineNo: 2, newLineNo: 2 },
    ]);
    expect(lines!.at(-1)).toEqual({ type: "ctx", text: "line 1999", oldLineNo: 2001, newLineNo: 2001 });
  });

  it("matches counts and windows for empty, Unicode, prefix and suffix cases", () => {
    const inputs = [undefined, "", "中文🙂", "a\n", "a\nb", "x\na\nb", "a\nb\nx", "\n", "a\n\n"];
    for (const oldString of inputs) {
      for (const newString of inputs) {
        const args = { old_string: oldString, new_string: newString };
        if (!oldString && !newString) {
          expect(parseEditArgs(args)).toBeNull();
          expect(countEditLines(args)).toBeNull();
          continue;
        }
        const full = referenceDiff(oldString, newString);
        expect(countEditLines(args)).toEqual({
          additions: full.filter(line => line.type === "add").length,
          deletions: full.filter(line => line.type === "del").length,
        });
        for (const limit of [0, 1, 2, 400, Infinity]) checkWindow(parseEditArgs(args)!, full, limit);
      }
    }
  });

  it("preserves write precedence, empty content and trailing newlines", () => {
    for (const content of ["", "\n", "中文🙂\r\n\n"]) {
      const edit = { content, oldString: "before", newString: "after" };
      const full = content.split("\n").map((text, i): DiffLine => ({ type: "add", text, newLineNo: i + 1 }));
      for (const limit of [0, 1, Infinity]) checkWindow(edit, full, limit);
      expect(countEditLines(edit)).toEqual({ additions: full.length, deletions: 0 });
    }
    expect(parseEditArgs({ content: "" })).toBeNull();
  });

  it("never materializes a whole-file write", () => {
    const content = Array.from({ length: 20_000 }, (_, index) => `line ${index}`).join("\n");
    const preview = previewEditLines({ content }, 400);
    expect(preview.lines).toHaveLength(400);
    expect(preview.lines.at(-1)).toEqual({ type: "add", text: "line 399", newLineNo: 400 });
    expect(preview).toMatchObject({ total: 20_000, addCount: 20_000, delCount: 0 });
    expect(countEditLines({ path: "src/big.ts", content })).toEqual({
      additions: 20_000,
      deletions: 0,
    });
  });

  it("bounds a unified patch and keeps its hunk numbering", () => {
    const patch = [
      "@@ -1,2 +1,2 @@",
      " ctx",
      "-old",
      "+new",
      ...Array.from({ length: 500 }, (_, index) => `+added ${index}`),
    ].join("\n");
    const full = referencePatch(patch);
    for (const limit of [0, 3, 400, Infinity]) checkWindow({ patch, content: "ignored" }, full, limit);
  });

  it("reads later hunk offsets, empty lines and literal carriage returns", () => {
    const patch = "@@ -4,2 +7,2 @@\n 中文\r\n-old\n+🙂\n@@ -3 +8 @@ tail\n-\n+\n@@ unknown\n";
    const full = [
      { type: "header", text: "@@ -4,2 +7,2 @@" },
      { type: "ctx", text: "中文\r", oldLineNo: 4, newLineNo: 7 },
      { type: "del", text: "old", oldLineNo: 5 },
      { type: "add", text: "🙂", newLineNo: 8 },
      { type: "header", text: "@@ -3 +8 @@ tail" },
      { type: "del", text: "", oldLineNo: 3 },
      { type: "add", text: "", newLineNo: 8 },
      { type: "header", text: "@@ unknown" },
      { type: "ctx", text: "", oldLineNo: 4, newLineNo: 9 },
    ];
    for (const limit of [0, 3, 6, Infinity]) {
      expect(previewEditLines({ patch }, limit)).toEqual({
        lines: full.slice(0, limit), total: full.length, addCount: 2, delCount: 2,
      });
    }
  });

  it("does not number the missing-newline marker as a source line", () => {
    const patch = "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file";
    expect(previewEditLines({ patch }, Infinity)).toEqual({
      lines: [
        { type: "header", text: "@@ -1,2 +1,2 @@" },
        { type: "ctx", text: "a", oldLineNo: 1, newLineNo: 1 },
        { type: "del", text: "b", oldLineNo: 2 },
        { type: "ctx", text: "\\ No newline at end of file" },
        { type: "add", text: "c", newLineNo: 2 },
        { type: "ctx", text: "\\ No newline at end of file" },
      ],
      total: 6,
      addCount: 1,
      delCount: 1,
    });
  });

  it("matches split-based parsing of generated patch rows", () => {
    const line = fc.constantFrom("", "  a", "-a", "+", "+中文🙂", "\t", "@@ broken", "@@ -40,3 +10,3 @@");
    fc.assert(fc.property(fc.array(line, { maxLength: 24 }), (input) => {
      const patch = input.join("\n");
      if (!patch) return;
      const full = referencePatch(patch);
      checkWindow({ patch }, full, 3);
      checkWindow({ patch }, full, Infinity);
    }), { seed: 902, numRuns: 300 });
  });
});
