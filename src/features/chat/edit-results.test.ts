import { describe, expect, it } from "vitest";
import { joinCodexPatches } from "./codex-patches";
import { normalizeEngineEvent } from "./normalized-runtime-events";
import { deriveEditedFiles } from "./components/agent-task-steps";
import { createEditLineStatsBuilder } from "./components/edit-line-stats";
import { appendToolMessages, EMPTY_SESSION, type BySessionSlice, type ToolMessageInput } from "./store/stream";

function replay(batches: ToolMessageInput[][], workspacePath = "/work") {
  let state: BySessionSlice = { bySession: { k: { ...EMPTY_SESSION, messages: [] } } };
  let seq = 0;
  const files: { path: string; preview?: string }[] = [];
  for (const batch of batches) {
    appendToolMessages<BySessionSlice>(fn => { state = { ...state, ...fn(state) }; }, "k", batch, null);
    for (const tool of batch) {
      const events = normalizeEngineEvent({
        runId: "run", sessionId: "s", engine: "omp", seq: ++seq,
        kind: "message", data: { role: "tool", ...tool },
      }, {
        turnId: "t", workspaceId: "w", workspacePath, occurredAt: "2026-12-15T10:00:00Z",
      });
      for (const event of Array.isArray(events) ? events : [events]) {
        if (event?.kind === "file-changed") files.push({ path: event.path, preview: event.preview });
      }
    }
  }
  const messages = state.bySession.k.messages;
  return {
    files, messages,
    paths: deriveEditedFiles(messages, workspacePath),
    stats: createEditLineStatsBuilder(workspacePath)(messages),
  };
}

const start = (id: string, path: string): ToolMessageInput =>
  ({ text: "edit", toolCallId: id, path, args: { path, old_string: "old", new_string: "new" } });
const finish = (id: string, result: unknown): ToolMessageInput =>
  ({ text: "edit", toolCallId: id, patch: true, result });

describe("settled edits across the timeline, edited-file counts and plugin events", () => {
  it.each(["S:/work/project", "s:\\work\\PROJECT\\", "//server/project"])(
    "binds one Windows receipt to one file and its own diff under %s",
    workspace => {
      const root = workspace.startsWith("//") ? "//SERVER/project" : "S:/work/project";
      const { files, messages, paths, stats } = replay([[
        start("a", "src/a.ts"),
        finish("a", { details: { perFileResults: [
          { path: "src\\a.ts" },
          { path: root + "/src/a.ts", diff: "+one" },
          { path: root + "/./src/a.ts", diff: "+duplicate" },
          { path: '".\\src\\a.ts"', diff: "+duplicate" },
        ] } }),
      ]], workspace);
      expect(files).toEqual([{ path: "src/a.ts", preview: "+one" }]);
      expect(paths).toEqual(["src/a.ts"]);
      expect([...stats]).toEqual([["src/a.ts", { additions: 1, deletions: 0 }]]);
      // Reusing a row while another workspace is selected must not leak cached projections.
      expect(deriveEditedFiles(messages, "/other")).toContain(root + "/src/a.ts");
      expect(deriveEditedFiles(messages, workspace)).toEqual(paths);
    },
  );

  it("normalizes Windows separators outside the workspace without dropping the drive", () => {
    const { paths, files } = replay([[
      start("a", "src/a.ts"),
      finish("a", { details: { perFileResults: [
        { path: "D:\\other\\file.ts" }, { path: "D:/other/file.ts", diff: "+one" },
        { path: "E:/other/file.ts", diff: "+two" },
      ] } }),
    ]], "C:/ws");
    expect(paths).toEqual(["D:/other/file.ts", "E:/other/file.ts"]);
    expect(files.map(file => file.path)).toEqual(paths);
  });

  it("counts a write and an edit of the same file once but adds both calls' line counts", () => {
    const { files, paths, stats } = replay([[
      { text: "write", toolCallId: "w", path: "a.ts", args: { path: "a.ts", content: "1\n2" } },
      { text: "write", toolCallId: "w", patch: true, result: { details: { resolvedPath: "/work/a.ts" } } },
      start("e", "a.ts"), finish("e", { details: { path: "a.ts" } }),
    ]]);
    expect(files.map(file => file.path)).toEqual(["a.ts", "a.ts"]);
    expect(paths).toEqual(["a.ts"]);
    expect([...stats]).toEqual([["a.ts", { additions: 3, deletions: 1 }]]);
  });

  it("keeps similarly named external files separate and excludes non-file URIs", () => {
    const { files, paths, stats } = replay([[
      start("a", "./a.ts"), finish("a", null),
      start("b", "/work2/a.ts"), finish("b", null),
      start("c", "/Work/a.ts"), finish("c", null),
      start("d", "./proc://hidden"), finish("d", null),
    ]]);
    expect(paths).toEqual(["a.ts", "/work2/a.ts", "/Work/a.ts"]);
    expect(files.map(file => file.path)).toEqual(paths);
    expect([...stats.keys()]).toEqual(paths);
  });

  it("keeps a confirmed before/after pair when another alias has only a path", () => {
    const { files, paths, stats } = replay([[
      start("a", "src/a.ts"),
      finish("a", { details: { perFileResults: [
        { path: "./src/a.ts" },
        { path: "/work/src/a.ts", oldText: "a", newText: "b\nc" },
      ] } }),
    ]]);
    expect(files).toEqual([{ path: "src/a.ts" }]);
    expect(paths).toEqual(["src/a.ts"]);
    expect([...stats]).toEqual([["src/a.ts", { additions: 2, deletions: 1 }]]);
  });

  it("shares hashline target identities without counting the merged diff against each file", () => {
    const { files, paths, stats } = replay([[
      { text: "edit", toolCallId: "a", args: { input: "[a.ts#1234]\n+x\n[b.ts#5678]\n+y" } },
      finish("a", { details: { path: "/work/a.ts", diff: "+x\n+y" } }),
    ]]);
    expect(files).toEqual([{ path: "a.ts" }, { path: "b.ts" }]);
    expect(paths).toEqual(["a.ts", "b.ts"]);
    expect(stats.size).toBe(0);
  });

  it("isolates receipts even when two restored tool rows share a sequence number", () => {
    const messages = ["a", "b"].map(id => ({
      text: "edit", path: id, role: "tool" as const, ts: null, seq: 3, toolCallId: id,
    }));
    let state: BySessionSlice = { bySession: { k: { ...EMPTY_SESSION, messages } } };
    appendToolMessages<BySessionSlice>(fn => { state = { ...state, ...fn(state) }; }, "k", [
      finish("a", { isError: true }), finish("b", "ok"),
    ], null);
    expect(state.bySession.k.messages.map(row => row.result)).toEqual([{ isError: true }, "ok"]);
  });

  it("keeps a success when another same-name call fails or its start was never received", () => {
    const { files, messages, paths, stats } = replay([
      [start("a", "a.md"), start("b", "b.md")],
      [finish("b", { ok: true }), finish("a", { isError: true })],
      [finish("orphan", { isError: true })],
    ]);
    expect(messages.map(row => row.result)).toEqual([{ isError: true }, { ok: true }]);
    expect(files.map(file => file.path)).toEqual(["b.md"]);
    expect(paths).toEqual(["b.md"]);
    expect([...stats.keys()]).toEqual(paths);
  });

  it("does not count a failed retry or erase earlier edits to the same path", () => {
    const { paths, stats } = replay([[
      start("a", "x"), finish("a", null),
      start("b", "x"), finish("b", { details: { is_error: true } }),
      start("c", "y"), finish("c", { is_error: true }),
    ]]);
    expect(paths).toEqual(["x"]);
    expect([...stats]).toEqual([["x", { additions: 1, deletions: 1 }]]);
  });

  it("uses the settled diff for the file and never counts an unconfirmed sibling", () => {
    const { files, paths, stats } = replay([[
      start("one", "a.md"), start("two", "b.md"),
      finish("two", { status: "completed", isError: true }),
      finish("one", { status: "completed", details: { path: "a.md", diff: "+first\n+second" } }),
    ]]);
    expect(files).toEqual([{ path: "a.md", preview: "+first\n+second" }]);
    expect(paths).toEqual(["a.md"]);
    expect([...stats]).toEqual([["a.md", { additions: 2, deletions: 0 }]]);
  });

  it("keeps only proven writes from a failed batch, without exposing the rejected preview", () => {
    const { files, paths, stats } = replay([[
      start("a", "proposed.md"),
      finish("a", { isError: true, details: { rejected: "missing anchor", perFileResults: [
        { path: "ok.md", diff: "-old\n+new" },
        { path: "ok.md", diff: "-old\n+new" },
        { path: "rejected.md", rejected: "invalid", oldText: "same", newText: "same" },
        { path: "failed.md", isError: true, diff: "+attempt" },
        { path: "unknown.md" }, { path: "noop.md", op: "noop" },
        { path: "xd://ignored", diff: "+hidden" },
      ] } }),
    ]]);
    expect(files).toEqual([{ path: "ok.md", preview: "-old\n+new" }]);
    expect(paths).toEqual(["ok.md"]);
    expect([...stats]).toEqual([["ok.md", { additions: 1, deletions: 1 }]]);
  });

  it("ignores proposed batch diffs on total failure but accepts explicit per-file success", () => {
    const { files, paths } = replay([[
      start("a", "request.md"), finish("a", { isError: true, details: { perFileResults: [
        { path: "proposed", diff: "+attempt" },
        { path: "ok", success: true, diff: "+written" },
        { path: "snapshots", oldText: "old", newText: "new" },
      ] } }),
    ]]);
    expect(files).toEqual([{ path: "ok", preview: "+written" }, { path: "snapshots" }]);
    expect(paths).toEqual(["ok", "snapshots"]);
  });

  it("allows a confirmed partial single-file write but never a mere path or proposed patch", () => {
    const { files, paths, stats } = replay([[
      start("mixed", "x"), finish("mixed", { isError: true, details: {
        path: "x", rejected: "second operation", oldText: "one", newText: "two", diff: "-one\n+two",
      } }),
      start("bad", "y"), finish("bad", { isError: true, details: { path: "y", diff: "+attempt" } }),
      start("empty", "z"), finish("empty", { isError: true, details: { perFileResults: [] } }),
    ]]);
    expect(files).toEqual([{ path: "x", preview: "-one\n+two" }]);
    expect(paths).toEqual(["x"]);
    expect([...stats.keys()]).toEqual(paths);
  });
});

describe("Codex patch history", () => {
  const patch = {
    seq: 1, ts: null, role: "tool", text: "apply_patch", toolCallId: "call_a",
    args: "*** Begin Patch\n*** Update File: a.md\n*** Add File: b.md\n*** End Patch",
  };
  const output = "Success. Updated the following files:\nM a.md\n";

  it("counts only the files named in a successful native receipt", () => {
    for (const result of [output, JSON.stringify({ output, metadata: { exit_code: 0 } })]) {
      expect(deriveEditedFiles([{ ...patch, result }], "/work")).toEqual(["a.md"]);
    }
  });

  it("does not infer changes from an unconfirmed or failed patch", () => {
    for (const result of [undefined, "declined", JSON.stringify({ output, metadata: { exit_code: 1 } })]) {
      expect(deriveEditedFiles([{ ...patch, result }], "/work")).toEqual([]);
    }
  });

  it("uses the receipt when Codex wraps the patch input in function arguments", () => {
    const wrapped = { ...patch, args: { input: patch.args } };
    expect(deriveEditedFiles([{ ...wrapped, result: output }], "/work")).toEqual(["a.md"]);
    expect(deriveEditedFiles([{ ...wrapped, result: "declined" }], "/work")).toEqual([]);
    expect(deriveEditedFiles([{ ...wrapped, result: { output, metadata: { exit_code: 1 } } }], "/work")).toEqual([]);
  });

  it("does not count a proposed Codex file while approval is pending", () => {
    const live = { ...patch, toolCallId: "codex:file:call_a:0", args: { path: "a.md" }, path: "a.md" };
    expect(deriveEditedFiles([live], "/work")).toEqual([]);
  });

  it.each(["history", "incoming"])("joins a patch receipt across a steer in %s", (source) => {
    const prompt = { role: "user", text: "edit", seq: 0, ts: null };
    const steer = { ...prompt, text: "include tests", seq: 2, steerId: "more" };
    const child = {
      ...patch, seq: 3, toolCallId: "codex:file:call_a:0",
      result: { status: "completed", details: { path: "a.md" } },
    };
    const history = source === "history" ? [prompt, patch, steer] : [prompt, patch];
    const incoming = source === "incoming" ? [steer, child] : [child];
    const joined = joinCodexPatches(history, incoming);

    expect(joined?.messages[1]).toMatchObject({
      ...patch,
      result: { details: { perFileResults: [{ toolCallId: child.toolCallId, status: "completed", path: "a.md" }] } },
    });
    expect(joined?.messages.slice(2)).toEqual(source === "history" ? [steer] : []);
    expect(joined?.remaining).toEqual(source === "incoming" ? [steer] : []);
  });

  it("does not fold an ambiguous or different turn's live edit into a history row", () => {
    const first = { role: "user", text: "first", seq: 0, ts: null };
    const next = { ...first, text: "next" };
    const child = { ...patch, toolCallId: "codex:file:call_a:0" };
    expect(joinCodexPatches([patch, patch], [child])).toBeNull();
    expect(joinCodexPatches([patch, next], [child])).toBeNull();
    const same = (a: { text: string }, b: { text: string }) => a.text === b.text;
    expect(joinCodexPatches([first, patch], [next, child], same)).toBeNull();
    expect(joinCodexPatches([first, patch], [first, child], same)?.remaining).toEqual([first]);
  });
});
