import { describe, expect, it } from "vitest";
import { en } from "@/i18n/en";
import { ko } from "@/i18n/ko";
import { zh } from "@/i18n/zh";
import {
  COMPACT_COMMAND_TEXT,
  COMPACT_SUMMARY_ROLE,
  isCompactCommandRow,
  isCompactSummaryRow,
  isResumeNudgeRow,
} from "./internal-rows";

const SUMMARY_TEXT =
  "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.";

describe("host compaction rows", () => {
  it("recognises the compaction command, whatever the session replay spelled", () => {
    expect(isCompactCommandRow({ role: "user", text: COMPACT_COMMAND_TEXT })).toBe(true);
    expect(isCompactCommandRow({ role: "user", text: " /compact " })).toBe(true);
    expect(isCompactCommandRow({ role: "user", text: "/compact 之后再继续" })).toBe(false);
    expect(isCompactCommandRow({ role: "assistant", text: COMPACT_COMMAND_TEXT })).toBe(false);
    expect(isCompactCommandRow({ role: "tool", text: COMPACT_COMMAND_TEXT })).toBe(false);
  });

  it("recognises the resume nudge in every shipped locale", () => {
    expect(isResumeNudgeRow({ role: "user", text: zh.chat.autoCompactResume })).toBe(true);
    expect(isResumeNudgeRow({ role: "user", text: en.chat.autoCompactResume })).toBe(true);
    expect(isResumeNudgeRow({ role: "user", text: ko.chat.autoCompactResume })).toBe(true);
  });

  // The nudge goes through the ordinary send path, which appends extra text
  // (a frozen agent block) when one is selected — the row text carries it too.
  it("still recognises a nudge that carries appended text", () => {
    expect(
      isResumeNudgeRow({
        role: "user",
        text: `${zh.chat.autoCompactResume}\n\n你是评审工程师。`,
      }),
    ).toBe(true);
  });

  it("keeps ordinary user text and non-user rows", () => {
    expect(isResumeNudgeRow({ role: "user", text: "帮我压一下上下文" })).toBe(false);
    expect(isResumeNudgeRow({ role: "assistant", text: zh.chat.autoCompactResume })).toBe(false);
  });
});

describe("reloaded compaction summary rows", () => {
  // The CLI stamps the transcript line; the backend forwards that as a role.
  // Identity is the tag, never the body (issue #1603).
  it("recognises the row by the role the transcript parser tagged", () => {
    expect(isCompactSummaryRow({ role: COMPACT_SUMMARY_ROLE })).toBe(true);
  });

  it("does not sniff the summary text", () => {
    // A user message that quotes the header is still user text.
    expect(isCompactSummaryRow({ role: "user" })).toBe(false);
    // The marker is what decides, whatever the body looks like.
    expect(isCompactSummaryRow({ role: COMPACT_SUMMARY_ROLE })).toBe(true);
  });

  it("leaves the compaction command and the resume nudge to their own predicates", () => {
    expect(isCompactSummaryRow({ role: "tool" })).toBe(false);
    expect(isCompactCommandRow({ role: COMPACT_SUMMARY_ROLE, text: SUMMARY_TEXT })).toBe(false);
    expect(isResumeNudgeRow({ role: COMPACT_SUMMARY_ROLE, text: zh.chat.autoCompactResume })).toBe(false);
  });
});
