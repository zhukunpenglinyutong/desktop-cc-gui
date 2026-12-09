import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import { buildBotBlock } from "./components/agent-block";
import { formatConversationMarkdown, markdownFilename, markdownTurn, type MarkdownLabels } from "./export-markdown";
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
    expect(markdownTurn(row("user", "Save this." + agent))?.text).toBe("Save this.");
    expect(markdownTurn(row("user", "Photos\n\n<!-- ccgui:kimi-image-attachments -->\nprivate paths"))?.text).toBe("Photos");
    expect(markdownTurn(row("user", "Question\n\n[CCGUI internal request-tail]\nprivate instructions"))?.text).toBe("Question");
    for (const role of ["__agent_status__", "revert_notice", "thinking", "system", "tool", "grant"]) {
      expect(markdownTurn(row(role, "hidden"))).toBeNull();
    }
    expect(markdownTurn(row("user", "/compact"))).toBeNull();
    expect(markdownTurn(row("user", en.chat.autoCompactResume + agent))).toBeNull();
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

  it("keeps a user's unfinished code fence while removing the appended bot instructions", () => {
    const text = "Can you finish this?\n\n```ts\nconst label = '示例 😀';  ";
    const agent = buildBotBlock({ name: "Reviewer", botId: "bot-1", body: "private instructions\n```\nprivate tail" });
    expect(markdownTurn(row("user", text + agent))?.text).toBe(text);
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
