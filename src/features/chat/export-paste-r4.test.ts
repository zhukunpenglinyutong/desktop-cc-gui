import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import ReactMarkdown from "react-markdown";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { formatConversationMarkdown, markdownTurn, type MarkdownLabels } from "./export-quick-markdown";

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
  engine: "claude",
  sessionId: "one",
  workspacePath: "C:/My Work/프로젝트",
  createdAt: Date.UTC(2026, 0, 2, 3, 4, 5),
};

function row(role: string, text: string): Message {
  return { role, text, seq: 1, ts: null };
}

describe("Markdown conversation Unicode line separator fences", () => {
  it.each([
    ["~~~", "\u2028"], ["~~~", "\u2029"],
    ["```", "\u2028"], ["```", "\u2029"],
  ])("keeps the next speaker outside a %s fence opened with %s", (marker, separator) => {
    const userText = marker + "js" + separator + "line\nconst a=5";
    const turns = [
      markdownTurn(row("user", userText))!,
      markdownTurn(row("assistant", "Next reply"))!,
    ];
    const markdown = formatConversationMarkdown(session, turns, labels);
    expect(markdown).toContain(userText + "\n" + marker);
    const html = renderToStaticMarkup(createElement(ReactMarkdown, null, markdown));
    expect(html).toContain('class="language-js"');
    expect(html).toContain("const a=5");
    expect(html).toContain("<h2>Assistant</h2>");
    expect(html).toContain("<p>Next reply</p>");
    expect(html).toMatch(/<\/code><\/pre>\s*<h2>Assistant<\/h2>\s*<p>Next reply<\/p>/);
  });
});
