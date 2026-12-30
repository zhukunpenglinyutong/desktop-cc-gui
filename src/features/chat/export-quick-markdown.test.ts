import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import { buildBotBlock } from "./components/agent-block";
import { formatConversationMarkdown, markdownFilename, markdownTurn, type MarkdownLabels } from "./export-quick-markdown";
import ReactMarkdown from "react-markdown";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { en } from "@/i18n/en";

const labels: MarkdownLabels = {
  untitled: "Conversation",
  engine: "Engine",
  workspace: "Workspace",
  timestamp: "Session time",
  user: "User",
  assistant: "Assistant",
  images: (count) => count + " image attachments",
};

const session = {
  title: "Old",
  customTitle: "数据 #1",
  engine: "claude",
  sessionId: "one",
  workspacePath: "C:/My Work/프로젝트",
  createdAt: Date.UTC(2026, 0, 2, 3, 4, 5),
};

function row(role: string, text: string, extra?: Partial<Message>): Message {
  return { role, text, seq: 1, ts: null, ...extra };
}

describe("Markdown conversation", () => {
  it.each(["\u2028", "\u2029"])("exports text containing Unicode line separator %s without throwing", (separator) => {
    const text = "hello" + separator + "world";
    const output = formatConversationMarkdown(session, [markdownTurn(row("user", text))!], labels);
    expect(output).toContain(text);
  });

  it.each(["\u2028", "\u2029"])("does not treat Unicode line separator %s as closing a fence", (separator) => {
    const snippet = "~~~js\nx" + separator + "~~~";
    const turns = [row("user", snippet), row("assistant", "Next reply")].map((message) => markdownTurn(message)!);
    const markdown = formatConversationMarkdown(session, turns, labels);
    const html = renderToStaticMarkup(createElement(ReactMarkdown, null, markdown));
    expect(markdown).toContain(snippet);
    expect(html).toContain('class="language-js"');
    expect(html).toMatch(/<h2>Assistant<\/h2>\s*<p>Next reply<\/p>/);
  });

  it.each(["\u2028", "\u2029"])("closes ordinary, list, quote and continuation fences containing %s before the next speaker", (separator) => {
    const snippets = [
      ["ordinary", `~~~js${separator}const ordinary = 1`],
      ["list", `- ~~~js${separator}const list = 1`],
      ["quote", `> ~~~js${separator}const quote = 1`],
      ["continuation", `- item\n  ~~~js${separator}const continuation = 1`],
    ] as const;

    for (const [kind, snippet] of snippets) {
      const turns = [row("user", snippet), row("assistant", "Next reply")].map((message) => markdownTurn(message)!);
      const markdown = formatConversationMarkdown(session, turns, labels);
      const html = renderToStaticMarkup(createElement(ReactMarkdown, null, markdown));
      expect(html, kind).toContain('class="language-js"');
      expect(html, kind).toMatch(/<h2>Assistant<\/h2>\s*<p>Next reply<\/p>/);
    }
  });

  it.each([
    "- ~~~js\n  const x=1;\n  ~~~",
    "- ~~~js\n  > literal\n  ~~~",
    "1. ~~~js\n   const x=1;\n   ~~~",
    "- item\n  ~~~js\n  const x = 1",
    "> ~~~js\n> const x=1;\n> ~~~",
    "- ~~~js\n  const x=1;",
  ])("parses the following Assistant reply outside a container fence: %s", (snippet) => {
    const turns = [row("user", snippet), row("assistant", "Next reply")].map((message) => markdownTurn(message)!);
    const markdown = formatConversationMarkdown(session, turns, labels);
    const html = renderToStaticMarkup(createElement(ReactMarkdown, null, markdown));
    expect(markdown).toContain(snippet);
    // Exercise the CommonMark parser, not a substring check on Markdown.
    expect(html).toContain("<h2>Assistant</h2>");
    expect(html).toContain("<p>Next reply</p>");
    expect(html).toMatch(/<h2>Assistant<\/h2>\s*<p>Next reply<\/p>/);
    expect(html).toContain('class="language-js"');
    if (snippet.includes("> literal")) expect(html).toContain("&gt; literal");
  });

  it("exports the persisted AGY user row with leading spaces and image count, without its private frame", () => {
    const turn = markdownTurn(row("user", "  请看截图", { images: ["ccgui-image:/tmp/a.png"] }))!;
    const output = formatConversationMarkdown(session, [turn], labels);
    expect(output).toContain("  请看截图");
    expect(output).toContain("_1 image attachments_");
    expect(output).not.toContain("private instructions");
  });

  it("preserves large interior blank runs while trimming only outer blank lines", () => {
    const body = "  aaa  " + "\n".repeat(20_000) + "bbb  ";
    expect(markdownTurn(row("assistant", "\t\n" + body + "\n    \n"))?.text).toBe(body);
  });

  it("keeps user and assistant content in order and preserves Markdown code", () => {
    const code = ["\`\`\`\`md", "\`\`\`ts", "  const word = '한글 😀';", "\`\`\`", "\`\`\`\`"].join("\n");
    const rows = [
      row("user", "Inspect this.  \nSecond line.\n\n" + code),
      row("assistant", "I checked the function."),
      row("tool", "Bash", { args: { secret: "DO NOT EXPORT" }, result: "not displayed" }),
      row("assistant", "| foo | bar |\n| --- | --- |\n| a | b |"),
      row("user", "Thanks"),
    ].flatMap((message) => markdownTurn(message) ?? []);
    const output = formatConversationMarkdown(session, rows, labels);
    expect(output).toBe([
      "# 数据 \\#1",
      "- **Engine** claude\n- **Workspace** C:/My Work/프로젝트\n- **Session time** 2026-01-02T03:04:05.000Z",
      "## User", "Inspect this.  \nSecond line.\n\n" + code,
      "## Assistant", "I checked the function.",
      "| foo | bar |\n| --- | --- |\n| a | b |",
      "## User", "Thanks",
    ].join("\n\n") + "\n");
  });

  it("strips leading host envelopes, agent blocks and bookkeeping rows", () => {
    const wrapped = "<recommended_plugins>hidden</recommended_plugins>\n" +
      "# AGENTS.md instructions for /work\n\n<INSTRUCTIONS>hidden</INSTRUCTIONS>\n" +
      "<environment_context>hidden</environment_context>\n<image_files>hidden</image_files>\n" +
      "<user_query>Show me the result.</user_query>";
    expect(markdownTurn(row("user", wrapped))?.text).toBe("Show me the result.");
    const agent = buildBotBlock({ name: "agent", body: "hidden" });
    expect(markdownTurn(row("user", "Save this." + agent))?.text).toBe("Save this." + agent);
    expect(markdownTurn(row("user", "Photos\n\n<!-- ccgui:kimi-image-attachments -->\nprivate paths"))?.text).toBe("Photos");
    expect(markdownTurn(row("user", "Question\n\n[CCGUI internal request-tail]\nprivate instructions"))?.text).toBe("Question");
    for (const role of ["__agent_status__", "revert_notice", "thinking", "system", "tool", "grant"]) {
      expect(markdownTurn(row(role, "hidden"))).toBeNull();
    }
    expect(markdownTurn(row("user", "/compact"))).toBeNull();
    expect(markdownTurn(row("user", en.chat.autoCompactResume))).toBeNull();
    expect(markdownTurn(row("user", "<system-reminder>hidden</system-reminder>"))).toBeNull();
  });

  it("keeps literal protocol examples inside fenced code and ordinary prose", () => {
    const example = [
      "~~~xml", "<environment_context>example</environment_context>", "",
      "[CCGUI internal request-tail]", "", "## Agent Role and Instructions",
      "", "Agent Name: Example", "~~~", "Mention <user_query> in the middle.",
    ].join("\r\n");
    expect(markdownTurn(row("user", example))?.text).toBe(example.replace(/\r\n/g, "\n"));
    expect(markdownTurn(row("user", "<environment_context>incomplete example"))?.text)
      .toBe("<environment_context>incomplete example");
  });

  it.each(["<!-- unfinished", "<pre>unfinished", "<script>unfinished", "<?unfinished", "<![CDATA[unfinished",
    "- > ~~~js\n  > body\n  > ~~~\n\n~~~js\nbody",
    "-  ~~~js\n\ttext\n   ~~~"])("contains CommonMark blocks without consuming the next turn: %s", (text) => {
    const turns = [row("user", text), row("assistant", "Visible")].map(message => markdownTurn(message)!);
    const markdown = formatConversationMarkdown(session, turns, labels);
    const html = renderToStaticMarkup(createElement(ReactMarkdown, null, markdown));
    expect(markdown).toContain(text);
    expect(html).toMatch(/<h2>Assistant<\/h2>\s*<p>Visible<\/p>/);
  });

  it.each(["\u2028", "\u2029"])("preserves literal internal tail examples inside Unicode fences (%s)", separator => {
    const text = "~~~js" + separator + "info\n\n[CCGUI internal request-tail]\nexample\n~~~\nAfter";
    expect(markdownTurn(row("user", text))?.text).toBe(text);
  });

  it("preserves unregistered bot-shaped text without guessing its origin", () => {
    const text = "Can you finish this?\n\n```ts\nconst label = '示例 😀';  ";
    const agent = buildBotBlock({ name: "Reviewer", botId: "bot-1", body: "private instructions\n```\nprivate tail" });
    expect(markdownTurn(row("user", text + agent))?.text).toBe(text + agent);
  });

  it("preserves a quoted complete bot template and the real question after it", () => {
    const template = buildBotBlock({ name: "Example", body: "example instructions" });
    const text = "Here is a template:\n```md" + template + "\n```\n\nCan you explain this?";
    expect(markdownTurn(row("user", text))?.text).toBe(text);
    const legacy = "```md\n\n## Agent Role and Instructions\n\nAgent Name: Example\n\nAgent Icon: x\n\nexample\n```\n\nReal question";
    expect(markdownTurn(row("user", legacy))?.text).toBe(legacy);
  });

  it.each(["```ts", "~~~~js", "    indented code\n\n```python", "> ```ts", "- ```ts", "1. ~~~~js"])("contains an unfinished fence %s before the next speaker", (opening) => {
    const snippet = opening + "\nconst text = '你好';";
    const turns = [row("user", snippet), row("assistant", "Visible answer")].map((message) => markdownTurn(message)!);
    const markdown = formatConversationMarkdown(session, turns, labels);
    const html = renderToStaticMarkup(createElement(ReactMarkdown, null, markdown));
    expect(markdown).toContain(snippet);
    expect(html).toContain("<h2>Assistant</h2>");
    expect(html).toContain("<p>Visible answer</p>");
    expect(html).not.toContain("hidden");
  });

  it.each(["\uFEFFintro\r\n\r\n~~~js", "\uFEFF~~~js"])("handles a BOM inside a turn without shifting fence offsets (%s)", opening => {
    const snippet = opening + "\r\nconst x = 1;";
    const turns = [row("user", snippet), row("assistant", "Visible")].map(message => markdownTurn(message)!);
    const markdown = formatConversationMarkdown(session, turns, labels);
    expect(markdown).toContain(snippet.replace(/\r\n/g, "\n"));
    const html = renderToStaticMarkup(createElement(ReactMarkdown, null, markdown));
    expect(html).toMatch(/<h2>Assistant<\/h2>\s*<p>Visible<\/p>/);
    expect(html.includes("<pre>")).toBe(opening.includes("intro"));
  });

  it("shows image counts without serializing images and uses a history timestamp when needed", () => {
    const turn = markdownTurn(row("user", "", {
      images: ["data:image/png;base64,aSecretPayload", "ccgui-image:aFileRef.png"],
      ts: "2026-01-03T00:00:00+08:00",
    }));
    const output = formatConversationMarkdown({ ...session, createdAt: null }, [turn!], labels);
    expect(output).toContain("_2 image attachments_");
    expect(output).toContain("2026-01-02T16:00:00.000Z");
    expect(output).not.toMatch(/base64|SecretPayload|aFileRef/);
  });

  it("honors an explicit zero image count over a legacy image array", () => {
    const turn = markdownTurn(row("user", "Question", {
      imageCount: 0,
      images: ["data:image/png;base64,test-placeholder"],
    }))!;
    expect(turn.imageCount).toBe(0);
    expect(formatConversationMarkdown(session, [turn], labels)).not.toContain("image attachments");
  });

  it("exports count-only rows and a verified badge without private instructions", () => {
    const block = buildBotBlock({ name: "Reviewer", botId: "bot-placeholder", body: "private instructions" });
    const turn = markdownTurn(row("user", "Question" + block, {
      agentBadge: { name: "Reviewer", icon: "🧪", botId: "bot-placeholder" },
      imageCount: 2,
    }))!;
    const output = formatConversationMarkdown(session, [turn], labels);
    expect(turn).toMatchObject({ agentName: "Reviewer", imageCount: 2, text: "Question" });
    expect(output).toContain("## User · *@Reviewer*");
    expect(output).toContain("_2 image attachments_");
    expect(output).not.toContain("private instructions");
    expect(output).not.toContain("bot-placeholder");
  });

  it("keeps assistant count-only turns visible", () => {
    const turn = markdownTurn(row("assistant", "", { imageCount: 1 }))!;
    expect(formatConversationMarkdown(session, [turn], labels)).toContain("_1 image attachments_");
  });

  it("removes a live host frame and automatic title without touching a quoted template", () => {
    const example = "~~~md" + buildBotBlock({ name: "Sample", body: "example" }) + "\n~~~\n\nAfter";
    const frame = buildBotBlock({ name: "Reviewer", body: "private instructions" });
    const turn = markdownTurn(row("user", example + frame, { hostAppendedBot: true }))!;
    const output = formatConversationMarkdown({
      ...session, customTitle: null, title: ("Question" + frame).replace(/\s+/g, " "),
    }, [turn], labels);
    expect(output).toContain("# Question\n");
    expect(output).toContain(example);
    expect(output).not.toContain("private instructions");
  });

  it("preserves literal JSON and indentation without including local attachment paths", () => {
    const text = '    {"type":"user","text":"[CCGUI internal system-tail]"}';
    const turn = markdownTurn(row("user", text, { images: ["C:/private/pic.png"] }))!;
    const output = formatConversationMarkdown(session, [turn], labels);
    expect(output).toContain(text);
    expect(output).toContain("_1 image attachments_");
    expect(output).not.toContain("C:/private");
  });
});

describe("Markdown filename", () => {
  it("removes Windows-invalid characters and trailing spaces and dots", () => {
    expect(markdownFilename("会议 <Part 1>:a/b\\c|*?\". ", "Conversation")).toBe("会议 Part 1 a b c.md");
    expect(markdownFilename("Notes.MD", "Conversation")).toBe("Notes.md");
    expect(markdownFilename(" ..<> ", "Conversation")).toBe("Conversation.md");
  });

  it.each(["CON", "con.in", "CoM1.txt", "LPT²", "AUX", "CONOUT$"])(
    "protects the reserved Windows name %s",
    (name) => expect(markdownFilename(name, "Conversation")).toBe("_" + name + ".md"),
  );

  it("keeps long Unicode names within a filesystem component and preserves characters", () => {
    const filename = markdownFilename("😀".repeat(80), "Conversation");
    expect(filename).toBe("😀".repeat(50) + ".md");
    expect(new TextEncoder().encode(filename).length).toBe(203);
  });
});
