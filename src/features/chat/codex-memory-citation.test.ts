import { describe, expect, it } from "vitest";
import citationSource from "./codex-memory-citation.ts?raw";
import streamSource from "./store/stream.ts?raw";
import type { Message } from "@/lib/ipc";
import { displayMessageText, memoryCitationOf } from "./codex-memory-citation";

const citation = [
  "<oai-mem-citation>",
  "<citation_entries>",
  "MEMORY.md:302-302|note=[installer binary verification]",
  "rollout_summaries/example.md:4-5|note=[prior result]",
  "</citation_entries>",
  "<rollout_ids>",
  "4fea259a-1b05-4aea-9f78-bbf659fa6e9e",
  "</rollout_ids>",
  "</oai-mem-citation>",
].join("\n");

function message(text: string, role = "assistant", live = false): Message {
  return { seq: 1, role, text, ts: null, live };
}

const legacyEntry = "MEMORY.md:2-4|note=[source]";
const legacyThreadId = "4fea259a-1b05-4aea-9f78-bbf659fa6e9e";

describe.each([
  { format: "entries and thread_ids", entries: [legacyEntry], idTag: "thread_ids" },
  { format: "entries only", entries: [legacyEntry], idTag: null },
  { format: "rollout_ids only", entries: [], idTag: "rollout_ids" },
  { format: "thread_ids only", entries: [], idTag: "thread_ids" },
])("Codex citation with $format", ({ entries, idTag }) => {
  const footer = [
    "<oai-mem-citation>",
    ...(entries.length ? ["<citation_entries>", ...entries, "</citation_entries>"] : []),
    ...(idTag ? [`<${idTag}>`, legacyThreadId, `</${idTag}>`] : []),
    "</oai-mem-citation>",
  ].join("\n");
  const answer = "答复中有 **格式** 🐎\r\n\r\n";

  it("shows the source and keeps the answer intact for copying", () => {
    const original = message(answer + footer);
    expect(memoryCitationOf(original, "codex")).toEqual({ entries, rolloutIds: idTag ? [legacyThreadId] : [] });
    expect(displayMessageText(original, "codex")).toBe(answer);
    expect(original.text).toBe(answer + footer);
  });

  it("suppresses the footer across every streaming split", () => {
    for (let end = 1; end <= footer.length; end++) {
      const live = message(answer + footer.slice(0, end), "assistant", true);
      expect(displayMessageText(live, "codex", true), `prefix length ${end}`).toBe(answer);
      expect(memoryCitationOf(live, "codex", true)).toBeUndefined();
    }
  });

  it("preserves a code example and an unfinished footer in a settled message", () => {
    for (const literal of [`~~~xml\n${footer}\n~~~`, footer.slice(0, -1)]) {
      const original = message(answer + literal);
      expect(memoryCitationOf(original, "codex")).toBeUndefined();
      expect(displayMessageText(original, "codex")).toBe(answer + literal);
    }
  });
});

describe("Codex memory citation display", () => {
  it("uses syntax and array methods available in older WebKit", () => {
    expect(citationSource).not.toMatch(/\(\?<[=!]/);
    expect(streamSource).not.toMatch(/\.findLastIndex\s*\(/);
  });

  it("keeps both sources but excludes consecutive footers from copied text", () => {
    const answer = "已完成。\n\n";
    const second = "<oai-mem-citation><citation_entries>" + legacyEntry + "</citation_entries></oai-mem-citation>";
    const row = message(answer + citation + "\n\n" + second);
    expect(displayMessageText(row, "codex")).toBe(answer);
    expect(memoryCitationOf(row, "codex")?.entries).toEqual([
      "MEMORY.md:302-302|note=[installer binary verification]",
      "rollout_summaries/example.md:4-5|note=[prior result]",
      legacyEntry,
    ]);
  });

  it("recognizes an entries-only source with spaces in its line range", () => {
    const row = message("答复\n<oai-mem-citation><citation_entries>MEMORY.md:2 - 4|note=[来源]</citation_entries></oai-mem-citation>");
    expect(displayMessageText(row, "codex")).toBe("答复\n");
    expect(memoryCitationOf(row, "codex")?.entries).toHaveLength(1);
  });

  it("preserves a long malformed source without a range separator", () => {
    const row = message("答复\n<oai-mem-citation><citation_entries>" + "a".repeat(16_384) + "</citation_entries></oai-mem-citation>");
    expect(displayMessageText(row, "codex")).toBe(row.text);
    expect(memoryCitationOf(row, "codex")).toBeUndefined();
  });

  it("removes only a complete terminal citation and preserves the answer exactly", () => {
    const answer = "完成 **修改** 🐎\n\n- `路径` 已检查\n\n";
    const original = message(answer + citation + "\n");

    expect(displayMessageText(original, "codex")).toBe(answer);
    expect(original.text).toBe(answer + citation + "\n");
  });

  it("hides a standalone citation without creating visible text", () => {
    expect(displayMessageText(message(citation), "codex")).toBe("");
  });

  it("supports CRLF and an empty rollout list in a complete footer", () => {
    const answer = "中文答复\r\n\r\n";
    const footer = [
      "<oai-mem-citation>",
      "<citation_entries>",
      "MEMORY.md:1-1|note=[context]",
      "</citation_entries>",
      "<rollout_ids>",
      "</rollout_ids>",
      "</oai-mem-citation>",
    ].join("\r\n");

    expect(displayMessageText(message(answer + footer), "codex")).toBe(answer);
  });

  it("suppresses every prefix of a citation while one assistant item streams", () => {
    const answer = "检查完成 ✅\n\n";
    for (let length = 1; length <= citation.length; length++) {
      const current = message(answer + citation.slice(0, length), "assistant", true);
      expect(displayMessageText(current, "codex", true), `prefix length ${length}`).toBe(answer);
    }
  });

  it("reveals a possible opening prefix when it becomes ordinary text", () => {
    const answer = "这是正文\n\n";
    const ordinaryTag = answer + "<other>visible</other>";
    const ordinaryText = answer + "<oai-mem-citation> is a literal tag";

    expect(displayMessageText(message(ordinaryTag, "assistant", true), "codex", true)).toBe(ordinaryTag);
    expect(displayMessageText(message(ordinaryText, "assistant", true), "codex", true)).toBe(ordinaryText);
  });

  it.each([
    "<oai-mem-citation>",
    "<oai-mem-citation>\n<citation_entries>\nMEMORY.md:1-1|note=[unfinished]",
    "<oai-mem-citation>\n<citation_entries>x</citation_entries>\n</oai-mem-citation>",
    "<oai-mem-citation>\n<citation_entries>x</citation_entries>\n<rollout_ids>x</rollout_ids>",
  ])("keeps an incomplete or malformed block after streaming stops: %s", (footer) => {
    const raw = `保留这段内容\n\n${footer}`;
    expect(displayMessageText(message(raw), "codex", false)).toBe(raw);
  });

  it("does not hide an incomplete historical message while another turn streams", () => {
    const raw = "历史内容\n\n<oai-mem-citation>\n<citation_entries>unfinished";
    expect(displayMessageText(message(raw), "codex", true)).toBe(raw);
  });

  it("keeps a complete block followed by more answer text", () => {
    const raw = `说明\n\n${citation}\n\n后续正文`;
    expect(displayMessageText(message(raw), "codex")).toBe(raw);
  });

  it("keeps a literal block embedded inline in an explanation", () => {
    const raw = `这里是一个示例： ${citation}`;
    expect(displayMessageText(message(raw), "codex")).toBe(raw);
  });

  it.each([
    `\`\`\`xml\n${citation}\n\`\`\``,
    `\`\`\`xml\n${citation}`,
    `~~~xml\n${citation}\n~~~`,
    `~~~xml\n${citation}`,
    citation.split("\n").map((line) => `    ${line}`).join("\n"),
    citation.split("\n").map((line) => `> ${line}`).join("\n"),
    `\`${citation.replaceAll("\n", " ")}\``,
  ])("preserves Markdown examples containing citation tags", (example) => {
    const raw = `这是引用格式示例：\n\n${example}`;
    expect(displayMessageText(message(raw), "codex")).toBe(raw);
  });

  it("keeps a code example before a genuine terminal footer", () => {
    const answer = `示例：\n\n\`\`\`xml\n${citation}\n\`\`\`\n\n`;
    expect(displayMessageText(message(answer + citation), "codex")).toBe(answer);
  });

  it.each([
    ["user", "codex"],
    ["tool", "codex"],
    ["thinking", "codex"],
    ["assistant", "claude"],
    ["assistant", "omp"],
  ])("preserves %s messages from %s", (role, engine) => {
    const raw = `正文\n\n${citation}`;
    expect(displayMessageText(message(raw, role), engine)).toBe(raw);
  });
});

describe("Codex memory citation metadata", () => {
  it("separates multiple entries and IDs in a compact footer", () => {
    const raw = "答复\n\n<oai-mem-citation> <citation_entries> MEMORY.md:1-2|note=[first source] rollout_summaries/example.md:3-4|note=[second source] </citation_entries> <rollout_ids> 4fea259a-1b05-4aea-9f78-bbf659fa6e9e 01a20b67-f1d9-73e1-9635-a2edbaba0eb5 </rollout_ids> </oai-mem-citation>";
    expect(memoryCitationOf(message(raw), "codex")).toEqual({
      entries: ["MEMORY.md:1-2|note=[first source]", "rollout_summaries/example.md:3-4|note=[second source]"],
      rolloutIds: ["4fea259a-1b05-4aea-9f78-bbf659fa6e9e", "01a20b67-f1d9-73e1-9635-a2edbaba0eb5"],
    });
  });

  it("parses multiple sources and rollout IDs without modifying the message", () => {
    const sourceEntries = [
      "MEMORY.md:302-302|note=[installer binary verification]",
      "rollout_summaries/example.md:4-5|note=[prior result]",
    ];
    const rolloutIds = [
      "4fea259a-1b05-4aea-9f78-bbf659fa6e9e",
      "01a20b67-f1d9-73e1-9635-a2edbaba0eb5",
    ];
    const footer = [
      "<oai-mem-citation>",
      "<citation_entries>",
      ...sourceEntries,
      "</citation_entries>",
      "<rollout_ids>",
      ...rolloutIds,
      "</rollout_ids>",
      "</oai-mem-citation>",
    ].join("\n");
    const raw = `已完成。\n\n${footer}\n`;
    const original = message(raw);

    expect(memoryCitationOf(original, "codex")).toEqual({ entries: sourceEntries, rolloutIds });
    expect(original.text).toBe(raw);
    expect(displayMessageText(original, "codex")).toBe("已完成。\n\n");
  });

  it("parses complete blocks with empty source and rollout lists", () => {
    const raw = [
      "<oai-mem-citation>",
      "<citation_entries>",
      "",
      "</citation_entries>",
      "<rollout_ids>",
      "",
      "</rollout_ids>",
      "</oai-mem-citation>",
    ].join("\r\n");
    const original = message(raw);

    expect(memoryCitationOf(original, "codex")).toEqual({ entries: [], rolloutIds: [] });
    expect(original.text).toBe(raw);
  });

  it.each([
    "<oai-mem-citation>",
    "<oai-mem-citation>\n<citation_entries>\nMEMORY.md:1-1|note=[unfinished]",
    "<oai-mem-citation>\n<citation_entries>x</citation_entries>\n</oai-mem-citation>",
    "<oai-mem-citation>\n<rollout_ids>x</rollout_ids>\n<citation_entries>x</citation_entries>\n</oai-mem-citation>",
    `${citation}\n后续正文`,
  ])("does not expose a citation for partial or invalid blocks", (footer) => {
    const raw = `内容\n\n${footer}`;
    const original = message(raw);

    expect(memoryCitationOf(original, "codex")).toBeUndefined();
    expect(original.text).toBe(raw);
  });

  it.each([
    `\`\`\`xml\n${citation}\n\`\`\``,
    `\`\`\`xml\n${citation}`,
    `~~~xml\n${citation}\n~~~`,
    citation.split("\n").map((line) => `    ${line}`).join("\n"),
    citation.split("\n").map((line) => `> ${line}`).join("\n"),
    `\`${citation.replaceAll("\n", " ")}\``,
  ])("does not interpret Markdown examples as citation metadata", (example) => {
    const raw = `引用格式示例：\n\n${example}`;
    const original = message(raw);

    expect(memoryCitationOf(original, "codex")).toBeUndefined();
    expect(original.text).toBe(raw);
  });

  it.each([
    ["user", "codex"],
    ["tool", "codex"],
    ["thinking", "codex"],
    ["assistant", "claude"],
    ["assistant", "omp"],
  ])("does not parse %s messages from %s", (role, engine) => {
    const raw = `正文\n\n${citation}`;
    const original = message(raw, role);

    expect(memoryCitationOf(original, engine)).toBeUndefined();
    expect(original.text).toBe(raw);
  });

  it("waits until the live turn settles before exposing a complete citation", () => {
    const raw = `完成\n\n${citation}`;
    const streaming = message(raw, "assistant", true);
    const settled = message(raw);

    expect(memoryCitationOf(streaming, "codex", true)).toBeUndefined();
    expect(memoryCitationOf(settled, "codex", false)).toEqual({
      entries: [
        "MEMORY.md:302-302|note=[installer binary verification]",
        "rollout_summaries/example.md:4-5|note=[prior result]",
      ],
      rolloutIds: ["4fea259a-1b05-4aea-9f78-bbf659fa6e9e"],
    });
    expect(streaming.text).toBe(raw);
    expect(settled.text).toBe(raw);
  });

  it("exposes a settled historical citation while a later turn is streaming", () => {
    const historical = message(`先前答复\n\n${citation}`);
    expect(memoryCitationOf(historical, "codex", true)).toMatchObject({
      entries: [
        "MEMORY.md:302-302|note=[installer binary verification]",
        "rollout_summaries/example.md:4-5|note=[prior result]",
      ],
      rolloutIds: ["4fea259a-1b05-4aea-9f78-bbf659fa6e9e"],
    });
  });
});
