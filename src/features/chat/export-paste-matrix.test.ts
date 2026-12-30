import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import { describe, expect, it } from "vitest";
import { createPastedText, pastedTextMention } from "@/components/application/ai-chat/pasted-text-mention";
import type { EngineInfo, Message } from "@/lib/ipc";
import { buildExportFilename, formatSessionMarkdown, MAX_TOOL_PAYLOAD_CHARS, type ExportMarkdownLabels } from "./export-markdown";
import { formatConversationMarkdown, markdownTurn } from "./export-quick-markdown";
import { getPromptHistory, getPromptPasteRecovery, recordPrompt } from "./prompt-history";
import { canAttachPastedText } from "./store/permissions";

const labels: ExportMarkdownLabels = {
  untitledSession: "Chat", metaEngine: "Engine", metaWorkspace: "Workspace",
  metaSessionId: "Session", metaExportedAt: "Date", roleUser: "User", roleAssistant: "Assistant",
  thinkingSummary: "Thinking", toolSummary: (name, path) => name + " " + path,
  toolArgsLabel: "Input", toolResultLabel: "Output", toolOutputTruncated: n => "omitted " + n,
  attachedImages: n => n + " images", compactedMarker: "Compact",
};
const quickLabels = {
  untitled: "Chat", engine: "Engine", workspace: "Workspace", timestamp: "Date",
  user: "User", assistant: "Assistant", images: labels.attachedImages,
};
const session = {
  workspacePath: "/work/proj", sessionId: "one", engine: "claude", title: "Chat", customTitle: null,
};
const row = (role: string, text: string, extra: Partial<Message> = {}): Message =>
  ({ role, text, seq: 1, ts: null, ...extra });

function render(source: string) {
  return renderToStaticMarkup(createElement(Markdown, {
    children: source, remarkPlugins: [remarkGfm, remarkMath],
  }));
}

// These are the native adapters' declared file modes. Other engines still
// export the text rows that result from ordinary (inline) pastes.
const engines = [
  ["claude", "bypass"], ["codex", "bypass"], ["opencode", null],
  ["pi", "auto"], ["omp", "auto"], ["kimi", null], ["minimax", null],
  ["qoder", null], ["grok", null], ["codebuddy", null], ["dsh", null], ["agy", null],
] as const;

describe.each(engines)("%s long paste and Markdown", (engine, mode) => {
  it("gates file references by local availability and effective permissions", () => {
    const info: EngineInfo = {
      id: engine, enabled: true, available: true, supportsImages: true,
      permissions: engine === "pi" ? ["auto"] : ["auto", "bypass"],
      pastedTextFilePermissions: mode ? [mode] : [],
    };
    const tab = { ...session, engine };
    const path = tab.workspacePath;
    for (const selected of ["auto", "bypass"] as const) {
      expect(canAttachPastedText([info], tab, selected, [{ path }]))
        .toBe(engine === "pi" || mode === selected);
      expect(canAttachPastedText([info], tab, selected, [{ path, remote: true }])).toBe(false);
      expect(canAttachPastedText([{ ...info, available: false }], tab, selected, [{ path }])).toBe(false);
    }
  });

  it("preserves the visible turn and limits optional tool output by Unicode scalar", () => {
    const path = pastedTextMention(String.raw`\\?\C:\My @Data\pasted-texts\paste-one.txt`)!;
    expect(path).toBe('@"C:/My @Data/pasted-texts/paste-one.txt"');
    const text = mode ? path : "内容😀".repeat(1400);
    const result = "a".repeat(MAX_TOOL_PAYLOAD_CHARS - 1) + "😀尾😀";
    const messages = [
      row("user", text, { imageCount: 2, images: ["private-image"] }),
      row("thinking", "thought </details>\n\n<details open>"),
      row("tool", "inspect", { args: { example: "````" }, path: "<path>", result }),
      row("assistant", "~~~js\ncode"), row("user", "After"),
    ];
    const target = { ...session, engine };
    const quick = formatConversationMarkdown(target, messages.flatMap(m => markdownTurn(m) ?? []), quickLabels);
    const plain = formatSessionMarkdown(target, messages, { includeThinking: false, includeTools: false }, labels);
    for (const body of [quick, plain.markdown]) {
      expect(body).toContain(text);
      expect(body).toContain("2 images");
      expect(body).not.toMatch(/private-image|thought|inspect|omitted/);
      expect(render(body)).toMatch(/<h2>User<\/h2>\s*<p>After<\/p>/);
    }
    // Exercise the shared renderer for normalized live rows even on engines
    // whose on-disk format omits some of these optional blocks.
    const { markdown } = formatSessionMarkdown(target, messages, { includeThinking: true, includeTools: true }, labels);
    expect(markdown).toContain("thought &lt;/details&gt;");
    expect(markdown).not.toContain("<details open>");
    expect(markdown).toContain("inspect &lt;path&gt;");
    expect(markdown).toContain("`````json");
    expect(markdown).toContain("😀\n\n... (omitted 2)");
    expect(markdown).not.toMatch(/�|尾|private-image/);
  });
});

it("keeps a repeated chip intact when the second occurrence crosses the history limit", () => {
  const mention = "@/tmp/pasted-texts/paste-matrix.txt";
  const input = mention + " " + "x".repeat(250) + " " + mention;
  recordPrompt(input + " trailing", {
    [mention]: createPastedText(mention, "body", { left: false, right: false }),
  });
  expect(getPromptHistory().at(-1)).toBe(input);
  expect(getPromptPasteRecovery(input)?.[mention].original).toBe("body");
});

it("contains metadata, including backticks, HTML and line breaks, within the intended fields", () => {
  const target = { ...session, customTitle: "Name\n## Oops <pre>", workspacePath: "/work/a`b", sessionId: "`id`" };
  const { markdown } = formatSessionMarkdown(target, [
    row("user", "Question", { agentBadge: { name: "bot*\n## Oops" } }),
    row("assistant", "Answer", { model: "<pre>\n## Oops" }),
  ], { includeThinking: false, includeTools: false }, labels);
  const html = render(markdown);
  expect(html.match(/<h2>/g)).toHaveLength(2);
  expect(html).toContain("<code>a`b</code>");
  expect(html).toContain("<code>`id`</code>");
  expect(html).toContain("<p>Answer</p>");
});

it("quick export scopes repeated definitions and closes unfinished math before the next heading", () => {
  const turns = [
    row("user", "[a][ref]\n\n[ref]: /one\n\n$$\nx"),
    row("assistant", "[b][ref]\n\n[ref]: /two"),
  ].map(m => markdownTurn(m)!);
  const html = render(formatConversationMarkdown(session, turns, quickLabels));
  expect(html).toContain('href="/one"');
  expect(html).toContain("<h2>Assistant</h2>");
  expect(html).toContain('href="/two"');
});

it("uses native millisecond timestamps for quick sessions lacking a creation date", () => {
  const turn = markdownTurn(row("user", "Hello", { ts: "1700000000000" }))!;
  expect(formatConversationMarkdown(session, [turn], quickLabels)).toContain("2023-11-14T22:13:20.000Z");
});

it("keeps a whole Unicode character at the fallback session filename boundary", () => {
  const name = buildExportFilename({ ...session, title: "", sessionId: "1234567😀trailing" });
  expect(name).toMatch(/^session-1234567😀-/);
});
