import { renderToStaticMarkup } from "react-dom/server";
import * as fc from "fast-check";
import { describe, expect, it, vi } from "vitest";
import type { Message } from "@/lib/ipc";
import { previewEditLines } from "./edit-line-stats";
import { RunStatusDiff } from "./RunStatusDiff";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));

function edit(fields: Partial<Message>): Message {
  return { seq: 1, role: "tool", text: "edit", path: "src/a.ts", ts: null, ...fields };
}

function preview(messages: Message[], file = "src/a.ts", workspacePath = "/work") {
  const root = document.createElement("div");
  root.innerHTML = renderToStaticMarkup(
    <RunStatusDiff messages={messages} file={file} workspacePath={workspacePath} />,
  );
  return root;
}

describe("RunStatusDiff", () => {
  it("previews the latest confirmed edit, excluding failed and pending retries", () => {
    const body = preview([
      edit({ args: { content: "earlier" }, result: "ok" }),
      edit({ path: "/work/src/a.ts", args: { old_string: "before", new_string: "中文🙂" }, result: "ok" }),
      edit({ args: { content: "rejected" }, result: { isError: true } }),
      edit({ args: { content: "pending" } }),
    ]);
    expect([...body.querySelectorAll("code")].map(el => el.textContent)).toEqual(["before", "中文🙂"]);
    expect(body.textContent).toContain("chat.runDiffLatest");
  });

  it("uses only the selected file's confirmed portion of a partial batch", () => {
    const messages = [edit({
      args: { patch: "+request" },
      result: { isError: true, details: { rejected: "partial", diff: "+aggregate", perFileResults: [
        { path: "s:/work/src/a.ts", diff: "@@ -4 +8 @@\n-old\n+<script>code</script>" },
        { path: "src/b.ts", diff: "+sibling" },
        { path: "src/c.ts", isError: true, diff: "+bad" },
      ] } },
    })];
    const body = preview(messages, "src/a.ts", "S:\\work");
    expect([...body.querySelectorAll("code")].map(el => el.textContent)).toEqual([
      "@@ -4 +8 @@", "old", "<script>code</script>",
    ]);
    expect(body.querySelector("script")).toBeNull();
    expect(preview(messages, "src/c.ts", "S:\\work").textContent).toBe("chat.runDiffUnavailable");
  });

  it("does not present unconfirmed arguments or stale content for a path-only receipt", () => {
    const request = edit({ args: { content: "request" } });
    expect(preview([request]).textContent).toBe("chat.runDiffUnavailable");
    expect(preview([{ ...request, result: null }]).textContent).toBe("chat.runDiffUnavailable");
    expect(preview([{ ...request, result: "ok" }, edit({ result: "ok" })]).textContent).toBe("chat.runDiffUnavailable");
  });

  it.each([
    "*** Begin Patch\n*** Update File: src/a.ts\n+one\n*** Update File: src/b.ts\n+two\n*** End Patch",
    "[src/a.ts#AA01]\n+one\n[src/b.ts#BB01]\n+two",
    "diff --git a/src/a.ts b/src/a.ts\n+one\ndiff --git a/src/b.ts b/src/b.ts\n+two",
    "--- a/src/a.ts\r\n+++ b/src/a.ts\r\n+one\r\n--- a/src/b.ts\r\n+++ b/src/b.ts\r\n+two",
  ])("does not expose a combined patch under one file", patch => {
    const request = edit({ text: "apply_patch", args: { patch }, result: { status: "completed" } });
    expect(preview([request]).textContent).toBe("chat.runDiffUnavailable");
    expect(preview([edit({ result: { details: { diff: patch } } })]).textContent).toBe("chat.runDiffUnavailable");
  });

  it("shows actual changes even when snapshots have thousands of unchanged lines", () => {
    const context = "same\n".repeat(10_000);
    const body = preview([edit({ result: { details: { perFileResults: [{
      path: "src/a.ts", oldText: context + "old\n" + context, newText: context + "new\n" + context,
    }] } } })]);
    expect([...body.querySelectorAll("code")].map(el => el.textContent)).toEqual([
      "same", "same", "same", "old", "new", "same", "same", "same",
    ]);
    expect(body.textContent).toContain("10001");
  });

  it("keeps snapshot context in order and preserves line numbers across preview limits", () => {
    const shared = fc.array(fc.constantFrom("", "line", "中文🙂", "  ", "e\u0301"), { maxLength: 16 });
    fc.assert(fc.property(shared, shared, fc.nat(6), fc.nat(12), (before, after, context, limit) => {
      const edit = {
        oldString: [...before, "old", ...after].join("\n"),
        newString: [...before, "new", "extra", ...after].join("\n"),
      };
      const full = previewEditLines(edit, Infinity);
      const window = full.lines.slice(Math.max(0, before.length - context), before.length + 3 + context);
      expect(previewEditLines(edit, limit, context)).toEqual({
        lines: window.slice(0, limit), total: window.length, addCount: 2, delCount: 1,
      });
    }), { seed: 194, numRuns: 200 });
  });

  it("bounds both row count and text volume, keeping UTF-16 pairs intact", () => {
    for (const content of ["line\n".repeat(10_000), "a" + "🙂".repeat(200_000)]) {
      const body = preview([edit({ args: { content }, result: "ok" })]);
      expect(body.textContent).toContain("git.diffTooLarge");
      expect(body.querySelectorAll("code").length).toBeLessThanOrEqual(100);
      const text = [...body.querySelectorAll("code")].map(el => el.textContent).join("");
      expect(text.length).toBeLessThanOrEqual(32_000);
      expect(text.isWellFormed()).toBe(true);
    }
  });
});
