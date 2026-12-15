import { describe, expect, it } from "vitest";
import { normalizeEngineEvent } from "./normalized-runtime-events";
import { deriveEditedFiles } from "./components/agent-task-steps";
import { createEditLineStatsBuilder } from "./components/edit-line-stats";
import { appendToolMessages, EMPTY_SESSION, type BySessionSlice, type ToolMessageInput } from "./store/stream";

function replay(batches: ToolMessageInput[][]) {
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
        turnId: "t", workspaceId: "w", workspacePath: "/work", occurredAt: "2026-12-15T10:00:00Z",
      });
      for (const event of Array.isArray(events) ? events : [events]) {
        if (event?.kind === "file-changed") files.push({ path: event.path, preview: event.preview });
      }
    }
  }
  const messages = state.bySession.k.messages;
  return { files, messages, paths: deriveEditedFiles(messages), stats: createEditLineStatsBuilder()(messages) };
}

const start = (id: string, path: string): ToolMessageInput =>
  ({ text: "edit", toolCallId: id, path, args: { path, old_string: "old", new_string: "new" } });
const finish = (id: string, result: unknown): ToolMessageInput =>
  ({ text: "edit", toolCallId: id, patch: true, result });

describe("settled edits across the timeline, edited-file counts and plugin events", () => {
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
