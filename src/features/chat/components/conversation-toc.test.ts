import { describe, expect, it } from "vitest";
import { buildBotBlock } from "./agent-block";
import { conversationTurnSummary } from "./conversation-toc";

describe("conversationTurnSummary", () => {
  it("strips known leading context, the query envelope and the appended bot block", () => {
    const text = [
      "# AGENTS.md instructions for /work/ccgui",
      "",
      "<INSTRUCTIONS>Private instructions</INSTRUCTIONS>",
      "<environment_context><cwd>/work/ccgui</cwd></environment_context>",
      "<skill>Tool instructions</skill>",
      "<image_files>private-image.png</image_files>",
      "<user_query>  看看这个 🙂\r\n\t继续  检查 </user_query>",
    ].join("\n") + buildBotBlock({ name: "Build bot", body: "Internal persona", botId: "builder" });
    expect(conversationTurnSummary(text)).toBe("看看这个 🙂 继续 检查");
  });

  it("removes runtime reminders and host prompt tails", () => {
    const text = "<system-reminder>Hidden</system-reminder>Question?\r\n\r\n[CCGUI internal request-tail]\r\nMore hidden instructions";
    expect(conversationTurnSummary(text)).toBe("Question?");
  });

  it("keeps tag references and Markdown the user typed in the body", () => {
    expect(conversationTurnSummary("Check `<user_query>` and <skill>this text</skill>\nplease"))
      .toBe("Check `<user_query>` and <skill>this text</skill> please");
  });

  it("returns an empty preview for attachment-only and bot-only prompts", () => {
    expect(conversationTurnSummary(" \r\n\t")).toBe("");
    expect(conversationTurnSummary(buildBotBlock({ name: "Bot", body: "Private instructions" }).trimStart())).toBe("");
  });
});
