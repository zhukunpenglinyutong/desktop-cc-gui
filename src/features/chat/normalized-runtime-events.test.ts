import { describe, expect, it } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import { normalizeEngineEvent } from "./normalized-runtime-events";

const context = {
  turnId: "run-7",
  workspaceId: "workspace-1",
  workspacePath: "S:/work/project",
  occurredAt: "2026-09-12T08:30:00.000Z",
};

function event(kind: EngineEventPayload["kind"], data: unknown): EngineEventPayload {
  return {
    runId: "run-7",
    sessionId: "session-3",
    engine: "claude",
    seq: 12,
    kind,
    data,
  };
}

it("publishes just the start and exit for a Codex command with streamed output", () => {
  const command = "rg broken src";
  const tool = { role: "tool", text: "shell", toolCallId: "codex-command-2" };
  const payloads = [
    { ...tool, args: { command } },
    { ...tool, patch: true, partialResult: true, result: { aggregatedOutput: "error\n", status: "running" } },
    { ...tool, patch: true, result: { aggregatedOutput: "error\n", status: "failed", exitCode: 2 } },
  ];
  const events = payloads.map((data, index) => normalizeEngineEvent({
    ...event("message", data), engine: "codex", seq: index + 1,
  }, {
    ...context, occurredAt: new Date(Date.parse(context.occurredAt) + index * 1000).toISOString(),
  }));
  expect(events[0]).toMatchObject({ kind: "command-started", command, startedAt: context.occurredAt });
  expect(events[1]).toBeNull();
  expect(events[2]).toMatchObject({ kind: "command-finished", command, exitCode: 2, startedAt: context.occurredAt });
});

describe("normalizeEngineEvent permission projection", () => {
  it("reports structured permission requests without exposing the user-facing message", () => {
    const normalized = normalizeEngineEvent(
      event("permission_denied", {
        tool: "Read",
        path: "C:/outside/model.json",
        message: "private approval instructions",
      }),
      context,
    );
    expect(normalized).toMatchObject({
      kind: "permission-requested",
      turnId: "run-7",
      tool: "Read",
      path: "C:/outside/model.json",
    });
    expect(normalized).not.toHaveProperty("message");
  });

  it("leaves missing, blank and non-string permission fields unknown rather than parsing prose", () => {
    for (const data of [
      { message: "Read needs approval for C:/secret.txt" },
      { tool: "  ", path: "", message: "Read C:/secret.txt" },
      { tool: 42, path: { path: "C:/secret.txt" } },
    ]) {
      expect(normalizeEngineEvent(event("permission_denied", data), context)).toEqual({
        eventId: "run-7:12",
        runId: "run-7",
        turnId: "run-7",
        engine: "claude",
        sessionId: "session-3",
        workspaceId: "workspace-1",
        workspacePath: "S:/work/project",
        occurredAt: context.occurredAt,
        kind: "permission-requested",
        tool: null,
        path: null,
      });
    }
  });

  it("does not publish a permission fact from a payload that is not an object", () => {
    for (const data of [null, undefined, "Read C:/secret.txt", 42, true, []]) {
      expect(normalizeEngineEvent(event("permission_denied", data), context)).toBeNull();
    }
  });
});

describe("normalizeEngineEvent file-change preview", () => {
  function toolMessage(data: Record<string, unknown>) {
    return event("message", { role: "tool", ...data });
  }

  function settleEdit(input: string, result: Record<string, unknown>, split: boolean) {
    const tool = { text: "edit", toolCallId: "edit-projection" };
    const args = { input };
    if (split) {
      const call = { ...toolMessage({ ...tool, args }), seq: 11 };
      expect(normalizeEngineEvent(call, context)).toBeNull();
    }
    const settled = normalizeEngineEvent(
      toolMessage({ ...tool, ...(split ? {} : { args }), result }),
      context,
    );
    // Success and failure must both consume the pending edit.
    const late = { ...toolMessage({ ...tool, result: {} }), seq: 13 };
    expect(normalizeEngineEvent(late, context)).toMatchObject({ kind: "tool-finished" });
    return Array.isArray(settled) ? settled : [settled];
  }

  // 218b91777 / 6adb8aa67: a result can echo one path from a multi-target patch.
  it.each([
    { other: "b.ts", paths: ["a.ts", "b.ts"] },
    { other: "proc://123/stdin", paths: ["a.ts"] },
  ])("keeps a.ts isolated from $other across split and inline results", ({ other, paths }) => {
    const input = `[a.ts#1234]\n+one\n[${other}#5678]\n+two`;
    const first = "S:/work/project/a.ts";
    const echoes = [{}, { path: first }, { path: other }, { resolvedPath: first, diff: "+one\n+two" }];
    for (const details of echoes) {
      for (const split of [false, true]) {
        const events = settleEdit(input, { details }, split);
        expect(events).toMatchObject(
          paths.map((path, index) => ({
            kind: "file-changed",
            eventId: paths.length > 1 ? `run-7:12:file:${index}` : "run-7:12",
            path,
          })),
        );
        for (const item of events) expect(item).not.toHaveProperty("preview");
      }
    }
  });

  it.each(["./a.ts", "alias.ts", "src\\a.ts"])("uses one resolved target for inline and split writes to %s", (path) => {
    const tool = { text: "write", toolCallId: "write-alias" };
    const args = { path, content: "one" };
    const result = { details: { resolvedPath: "S:/work/project/a.ts" } };
    const inline = normalizeEngineEvent(toolMessage({ ...tool, args, result }), context);
    expect(normalizeEngineEvent(toolMessage({ ...tool, args }), context)).toBeNull();
    const split = normalizeEngineEvent(toolMessage({ ...tool, result }), context);
    expect(inline).toEqual(split);
    expect(split).toMatchObject({
      kind: "file-changed",
      path: "a.ts",
      preview: "+one",
    });
  });

  it("deduplicates relative aliases when a multi-target result echoes an absolute path", () => {
    for (const [alias, path] of [
      ["./a.ts", "a.ts"], [".\\a.ts", "a.ts"], ['"./a.ts"', "a.ts"], ["'a.ts'", "a.ts"],
      ["src\\a.ts", "src/a.ts"], [".\\src\\a.ts", "src/a.ts"],
    ]) {
      const result = { details: { path: `S:/work/project/${path}` } };
      const input = `[${alias}#1234]\n+one\n[b.ts#5678]\n+two`;
      const inline = settleEdit(input, result, false);
      const split = settleEdit(input, result, true);
      expect(inline).toEqual(split);
      expect(split).toMatchObject([
        { kind: "file-changed", path },
        { kind: "file-changed", path: "b.ts" },
      ]);
      for (const item of split) expect(item).not.toHaveProperty("preview");
    }
  });

  it("attaches a reported diff to the same Windows path across separator styles", () => {
    const details = {
      perFileResults: [{ path: "src\\a.ts" }, { path: "S:/work/project/src/a.ts", diff: "+one" }],
    };
    expect(settleEdit("[src/a.ts#1234]\n+one", { details }, true)).toMatchObject([
      { kind: "file-changed", path: "src/a.ts", preview: "+one" },
    ]);
  });

  it("publishes only successful per-file facts regardless of error flag spelling", () => {
    const outcomes = [
      { ok: true, flags: {} },
      { ok: false, flags: { isError: true } },
      { ok: false, flags: { is_error: true } },
    ];
    const input = "[a.ts#1234]\n+one\n[b.ts#5678]\n+two";
    for (const batch of outcomes) {
      for (const a of outcomes) {
        for (const b of outcomes) {
          const perFileResults = [
            { path: "a.ts", diff: "+one", ...a.flags },
            { resolvedPath: "S:/work/project/b.ts", ...b.flags },
            { path: "agent://worker", diff: "+private" },
          ];
          const result = { ...batch.flags, details: { perFileResults, diff: "+merged" } };
          const expected = [];
          if (batch.ok && a.ok) expected.push({ kind: "file-changed", path: "a.ts", preview: "+one" });
          if (batch.ok && b.ok) expected.push({ kind: "file-changed", path: "b.ts" });
          if (!expected.length) expected.push({ kind: "tool-finished" });
          for (const split of [false, true]) {
            const events = settleEdit(input, result, split);
            expect(events).toMatchObject(expected);
            for (const [index, item] of expected.entries()) {
              if (!("preview" in item)) expect(events[index]).not.toHaveProperty("preview");
            }
          }
        }
      }
    }
  });

  it("attaches a display preview from same-message write args", () => {
    const normalized = normalizeEngineEvent(
      toolMessage({
        text: "Write · create notes",
        args: { file_path: "S:/work/project/notes.md", content: "one\ntwo" },
        result: { ok: true },
        toolCallId: "call-write",
      }),
      context,
    );
    expect(normalized).toMatchObject({
      kind: "file-changed",
      path: "notes.md",
      preview: "+one\n+two",
    });
  });

  it("correlates a split call row with its result by toolCallId", () => {
    expect(
      normalizeEngineEvent(
        toolMessage({
          text: "Edit · change greeting",
          args: { file_path: "S:/work/project/a.ts", old_string: "one", new_string: "two" },
          toolCallId: "call-edit",
        }),
        context,
      ),
    ).toBeNull();

    const settled = normalizeEngineEvent(
      toolMessage({
        text: "Edit · change greeting",
        result: { details: { path: "S:/work/project/a.ts" } },
        toolCallId: "call-edit",
      }),
      context,
    );
    expect(settled).toMatchObject({
      kind: "file-changed",
      path: "a.ts",
      preview: "-one\n+two",
    });
  });

  it("omits the preview when only a result path is available", () => {
    const normalized = normalizeEngineEvent(
      toolMessage({
        text: "Edit · change greeting",
        result: { details: { path: "S:/work/project/a.ts" } },
        toolCallId: "call-without-args",
      }),
      context,
    );
    expect(normalized).toMatchObject({ kind: "file-changed", path: "a.ts" });
    expect(normalized).not.toHaveProperty("preview");
  });

  it("caps large previews instead of copying a whole file into the event", () => {
    const content = "x".repeat(9_000);
    const normalized = normalizeEngineEvent(
      toolMessage({
        text: "Write · huge file",
        args: { file_path: "S:/work/project/huge.txt", content },
        result: {},
        toolCallId: "call-huge",
      }),
      context,
    );
    const preview = (normalized as { preview?: string } | null)?.preview;
    expect(typeof preview).toBe("string");
    expect(preview).toContain("预览已截断");
    expect(preview!.length).toBeLessThan(8_300);
  });

  it("reads OMP hashline paths and previews from the input patch", () => {
    const normalized = normalizeEngineEvent(
      toolMessage({
        text: "edit",
        args: {
          input:
            "[privateDoc/jar/eam-custom-biz/restart.sh#4055]\nPUT 37.=45:\n+# Stop the old process\n+nsystemctl stop x",
        },
        result: {},
        toolCallId: "call-hashline",
      }),
      context,
    );
    expect(normalized).toMatchObject({
      kind: "file-changed",
      path: "privateDoc/jar/eam-custom-biz/restart.sh",
    });
    expect((normalized as { preview?: string }).preview).toContain("PUT 37.=45:");
  });

  it("falls back to the call row's input paths when the result carries none", () => {
    expect(
      normalizeEngineEvent(
        toolMessage({
          text: "edit",
          args: { input: "[src/a.ts#1A2B]\nPUT 1.=1:\n+x" },
          toolCallId: "call-hashline-split",
        }),
        context,
      ),
    ).toBeNull();
    const settled = normalizeEngineEvent(
      toolMessage({ text: "edit", result: {}, toolCallId: "call-hashline-split" }),
      context,
    );
    expect(settled).toMatchObject({ kind: "file-changed", path: "src/a.ts" });
  });

  it("returns one file-changed event per hashline section without leaking merged preview", () => {
    const normalized = normalizeEngineEvent(
      toolMessage({
        text: "edit",
        args: {
          input:
            "[src/a.ts#1A2B]\nPUT 1.=1:\n+x\n[src/b.ts#3C4D]\nPUT 2.=2:\n+y",
        },
        result: {},
        toolCallId: "call-hashline-multi",
      }),
      context,
    );
    expect(Array.isArray(normalized)).toBe(true);
    const events = normalized as Array<{ eventId: string; path?: string; preview?: string }>;
    expect(events.map((item) => item.path)).toEqual(["src/a.ts", "src/b.ts"]);
    expect(new Set(events.map((item) => item.eventId)).size).toBe(2);
    for (const item of events) {
      expect(item).not.toHaveProperty("preview");
    }
  });

  it("recognizes apply_patch file headers inside input", () => {
    const normalized = normalizeEngineEvent(
      toolMessage({
        text: "apply_patch",
        args: {
          input: "*** Begin Patch\n*** Update File: src/x.ts\n@@\n-a\n+b\n*** End Patch",
        },
        result: {},
        toolCallId: "call-apply",
      }),
      context,
    );
    expect(normalized).toMatchObject({ kind: "file-changed", path: "src/x.ts" });
    expect((normalized as { preview?: string }).preview).toContain("*** Update File: src/x.ts");
  });

  it("recognizes OMP write results that only report details.resolvedPath", () => {
    expect(
      normalizeEngineEvent(
        toolMessage({
          text: "write",
          args: {
            path: "privateDoc/jar/start-all-apps.sh",
            content: "#!/bin/bash\necho ok",
          },
          toolCallId: "call-write-omp",
        }),
        context,
      ),
    ).toBeNull();

    const settled = normalizeEngineEvent(
      toolMessage({
        text: "write",
        result: {
          details: { resolvedPath: "S:/work/project/privateDoc/jar/start-all-apps.sh" },
        },
        toolCallId: "call-write-omp",
      }),
      context,
    );
    expect(settled).toMatchObject({
      kind: "file-changed",
      path: "privateDoc/jar/start-all-apps.sh",
      preview: "+#!/bin/bash\n+echo ok",
    });
  });

  it("prefers the engine post-edit diff and dedupes relative/absolute paths", () => {
    const normalized = normalizeEngineEvent(
      toolMessage({
        text: "edit",
        args: { input: "[src/a.ts#1A2B]\nPUT 1.=1:\n+x" },
        result: {
          details: {
            path: "S:/work/project/src/a.ts",
            diff: " 1| keep\n-2| old\n+2| new",
          },
        },
        toolCallId: "call-edit-diff",
      }),
      context,
    );
    expect(Array.isArray(normalized)).toBe(false);
    expect(normalized).toMatchObject({ kind: "file-changed", path: "src/a.ts" });
    expect((normalized as { preview?: string }).preview).toContain("-2| old\n+2| new");
  });

  it("does not emit file-changed when a split edit call settles with isError", () => {
    expect(
      normalizeEngineEvent(
        toolMessage({
          text: "edit",
          args: { file_path: "S:/work/project/a.txt", old_string: "NOT-THERE", new_string: "x" },
          toolCallId: "call-failed-edit",
        }),
        context,
      ),
    ).toBeNull();

    const settled = normalizeEngineEvent(
      toolMessage({
        text: "edit",
        result: { content: "old_string not found", details: {}, isError: true },
        toolCallId: "call-failed-edit",
      }),
      context,
    );
    expect(settled).toMatchObject({ kind: "tool-finished", toolName: "edit" });
    expect(settled).not.toHaveProperty("preview");
  });

  it("does not emit file-changed when a multi-file hashline call fails", () => {
    expect(
      normalizeEngineEvent(
        toolMessage({
          text: "edit",
          args: { input: "[src/a.ts#1A2B]\nPUT 1.=1:\n+x\n[src/b.ts#3C4D]\nPUT 2.=2:\n+y" },
          toolCallId: "call-failed-multi",
        }),
        context,
      ),
    ).toBeNull();

    const settled = normalizeEngineEvent(
      toolMessage({
        text: "edit",
        result: { details: {}, is_error: true },
        toolCallId: "call-failed-multi",
      }),
      context,
    );
    expect(settled).toMatchObject({ kind: "tool-finished", toolName: "edit" });
  });

  it("does not emit file-changed when an OMP ACP result marks failure only in details", () => {
    expect(
      normalizeEngineEvent(
        toolMessage({
          text: "edit",
          args: {
            input:
              '[manifest.json#17E3]\nPUT 4:\n+  "version": "0.3.0",\n[src/00-utils.js#E154]\nPUT 8:\n+const PLUGIN_VERSION = "0.3.0";\n',
          },
          toolCallId: "call-acp-failed",
        }),
        context,
      ),
    ).toBeNull();

    const settled = normalizeEngineEvent(
      toolMessage({
        text: "edit",
        result: {
          content: [{ type: "text", text: 'Validation failed for tool "edit"' }],
          details: { isError: true, error: 'Validation failed for tool "edit"' },
        },
        toolCallId: "call-acp-failed",
      }),
      context,
    );
    expect(settled).toMatchObject({ kind: "tool-finished", toolName: "edit" });
  });

  it("does not emit file-changed for ACP bare-failed or wrapped non-object results, while normal edits still emit", () => {
    for (const [id, result] of [
      ["call-acp-bare-fail", { isError: true }],
      ["call-acp-str-fail", { isError: true, output: "disk full" }],
      [
        "call-acp-arr-fail",
        {
          isError: true,
          text: "boom",
          output: [{ type: "content", content: { type: "text", text: "boom" } }],
        },
      ],
    ] as const) {
      expect(
        normalizeEngineEvent(
          toolMessage({
            text: "edit",
            args: { path: "a.md" },
            toolCallId: id,
          }),
          context,
        ),
      ).toBeNull();
      const settled = normalizeEngineEvent(
        toolMessage({ text: "edit", result, toolCallId: id }),
        context,
      );
      expect(settled).toMatchObject({ kind: "tool-finished", toolName: "edit" });
    }

    // 成功对照：正常编辑（对象 / 字符串 / null / isError: false）仍正确发出 file-changed。
    for (const [id, result, expectedPreview] of [
      ["call-acp-ok-obj", { isError: false, details: { path: "a.md", diff: "-old\n+new" } }, "-old\n+new"],
      ["call-acp-ok-str", "ok", undefined],
      ["call-acp-ok-null", null, undefined],
    ] as const) {
      expect(
        normalizeEngineEvent(
          toolMessage({
            text: "edit",
            args: { path: "a.md" },
            toolCallId: id,
          }),
          context,
        ),
      ).toBeNull();
      const settled = normalizeEngineEvent(
        toolMessage({ text: "edit", result, toolCallId: id }),
        context,
      );
      expect(settled).toMatchObject({
        kind: "file-changed",
        path: "a.md",
        ...(expectedPreview ? { preview: expectedPreview } : {}),
      });
    }
  });

  it("ignores non-file URI targets like proc://, xd://, agent:// without leaking content", () => {
    for (const target of ["proc://999/stdin", "xd://tool/run", "agent://worker-1"]) {
      const id = `call-uri-${target}`;
      expect(
        normalizeEngineEvent(
          toolMessage({
            text: "write",
            args: { path: target, content: "my-secret-password" },
            toolCallId: id,
          }),
          context,
        ),
      ).toBeNull();

      const settled = normalizeEngineEvent(
        toolMessage({
          text: "write",
          result: { content: "ok", details: {} },
          toolCallId: id,
        }),
        context,
      );
      expect(settled).toMatchObject({ kind: "tool-finished", toolName: "write" });
      expect(settled).not.toHaveProperty("preview");
    }
  });

  it("uses details.perFileResults[] for multi-file edits including bracketed paths and isolates previews", () => {
    expect(
      normalizeEngineEvent(
        toolMessage({
          text: "edit",
          args: {
            input:
              "[app/[id]/page.tsx#34A5]\nPUT 1.=1:\n+page\n[a.txt#1A2B]\nPUT 1.=1:\n+a\n[c.txt#5E6F]\nPUT 1.=1:\n+c",
          },
          toolCallId: "call-per-file",
        }),
        context,
      ),
    ).toBeNull();

    const settled = normalizeEngineEvent(
      toolMessage({
        text: "edit",
        result: {
          details: {
            diff: "-merged-a\n+merged-a\n-merged-page\n+merged-page",
            perFileResults: [
              {
                path: "S:/work/project/app/[id]/page.tsx",
                diff: "-old-page\n+new-page",
              },
              {
                path: "S:/work/project/a.txt",
                diff: "-old-a\n+new-a",
              },
              {
                path: "S:/work/project/c.txt",
                diff: "",
              },
              {
                path: "S:/work/project/failed.txt",
                diff: "-bad\n+bad",
                isError: true,
              },
            ],
          },
        },
        toolCallId: "call-per-file",
      }),
      context,
    );

    expect(Array.isArray(settled)).toBe(true);
    const events = settled as Array<{ eventId: string; path: string; preview?: string }>;
    expect(events.map((item) => item.path)).toEqual([
      "app/[id]/page.tsx",
      "a.txt",
      "c.txt",
    ]);
    expect(events[0].preview).toBe("-old-page\n+new-page");
    expect(events[1].preview).toBe("-old-a\n+new-a");
    // 某项 diff 为空时不回退到合并 input，避免混入其他文件改动。
    expect(events[2]).not.toHaveProperty("preview");
  });

  it("parses bracketed and hash-containing hashline paths without matching apply_patch context lines", () => {
    const hashline = normalizeEngineEvent(
      toolMessage({
        text: "edit",
        args: {
          input: "[app/[id]/page.tsx#34A5]\nPUT 1.=1:\n+a\n[src/C#/Program.cs#9F0A]\nPUT 1.=1:\n+b",
        },
        result: {},
        toolCallId: "call-edge-paths",
      }),
      context,
    );
    expect(Array.isArray(hashline)).toBe(true);
    expect((hashline as Array<{ path: string }>).map((item) => item.path)).toEqual([
      "app/[id]/page.tsx",
      "src/C#/Program.cs",
    ]);

    const applyPatch = normalizeEngineEvent(
      toolMessage({
        text: "apply_patch",
        args: {
          input:
            "*** Begin Patch\n*** Update File: docs/notes.md\n@@\n [PR#1234]: context line\n-old\n+new\n*** End Patch",
        },
        result: {},
        toolCallId: "call-apply-context",
      }),
      context,
    );
    expect(Array.isArray(applyPatch)).toBe(false);
    expect(applyPatch).toMatchObject({ kind: "file-changed", path: "docs/notes.md" });
  });

  it("does not add trailing empty lines for trailing newlines or pure deletions in previews", () => {
    const written = normalizeEngineEvent(
      toolMessage({
        text: "Write",
        args: { file_path: "S:/work/project/trailing.txt", content: "one\ntwo\n" },
        result: {},
        toolCallId: "call-trailing",
      }),
      context,
    );
    expect(written).toMatchObject({
      kind: "file-changed",
      path: "trailing.txt",
      preview: "+one\n+two",
    });

    const deleted = normalizeEngineEvent(
      toolMessage({
        text: "Edit",
        args: { file_path: "S:/work/project/del.txt", old_string: "gone\n", new_string: "" },
        result: {},
        toolCallId: "call-pure-delete",
      }),
      context,
    );
    expect(deleted).toMatchObject({
      kind: "file-changed",
      path: "del.txt",
      preview: "-gone",
    });
  });

  it("does not attach previews to non-mutating tools", () => {
    const normalized = normalizeEngineEvent(
      toolMessage({
        text: "Read · open file",
        args: { file_path: "S:/work/project/a.ts" },
        result: { content: "private" },
        toolCallId: "call-read",
      }),
      context,
    );
    expect(normalized).toMatchObject({ kind: "tool-finished" });
    expect(normalized).not.toHaveProperty("preview");
  });
});
