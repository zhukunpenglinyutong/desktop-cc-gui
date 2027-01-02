import projectionCases from "../../../src-tauri/tests/fixtures/codex-citations.json";
import { expect, it } from "vitest";
import type { Message } from "@/lib/ipc";
import { displayMessageText, memoryCitationOf } from "./codex-memory-citation";
import { buildRows } from "./components/timeline-rows";
import { findTimelineMatches } from "./components/timeline-search";
import { COMPACT_SUMMARY_ROLE } from "./internal-rows";
import { turnReplyText } from "./store/turn-notice";

const assistant = (text: string): Message => ({ seq: 1, role: "assistant", text, ts: null, assistantPhase: "final_answer" });
const citation = (entry: string) => "<oai-mem-citation><citation_entries>" + entry + "</citation_entries></oai-mem-citation>";
const source = "MEMORY.md:2-4|note=[来源]";
const footer = citation(source);
const example = "- ~~~xml\n  " + footer;

function assertBody(row: Message, expected: string) {
  const rows = buildRows([row], { engine: "codex", streaming: false });
  expect(displayMessageText(row, "codex")).toBe(expected);
  expect(turnReplyText([row], 0, "codex")).toBe(expected);
  expect(findTimelineMatches(rows, "oai-mem-citation")).toHaveLength(expected.split("oai-mem-citation").length - 1);
}

it("retains the XML example in an unfinished fenced list item on stop", () => {
  const row = assistant(example);
  assertBody(row, example);
  expect(memoryCitationOf(row, "codex")).toBeUndefined();
});

it("keeps the closed list example while excluding a real trailing source from copy and notifications", () => {
  const body = example + "\n  ~~~\n\n检查结束。\n\n";
  const row = assistant(body + citation("MEMORY.md:9-11|note=[真实来源]"));
  assertBody(row, body);
  expect(memoryCitationOf(row, "codex")?.entries).toEqual(["MEMORY.md:9-11|note=[真实来源]"]);
});

it("accepts whitespace around both line numbers in an entries-only citation", () => {
  const row = assistant("已完成\n\n" + citation("MEMORY.md: 2 - 4 |note=[来源]"));
  assertBody(row, "已完成\n\n");
  expect(memoryCitationOf(row, "codex")?.entries).toHaveLength(1);
});

it("keeps an entries-only citation with extra text after the note", () => {
  const raw = "示例\n\n" + citation(source + "原样保留");
  const row = assistant(raw);
  assertBody(row, raw);
  expect(memoryCitationOf(row, "codex")).toBeUndefined();
});

it("does not reveal an earlier citation as the next citation streams in", () => {
  const body = "答复已完成\n\n";
  const second = citation("HISTORY.md:11-15|note=[第二处]");
  for (let i = 1; i <= second.length; i++) {
    const row = { ...assistant(body + footer + "\n\n" + second.slice(0, i)), live: true };
    expect(displayMessageText(row, "codex", true), "prefix length " + i).toBe(body);
  }
});

it.each(["assistant", "context_summary", COMPACT_SUMMARY_ROLE])(
  "projects consecutive sources on a %s without exposing either block in search",
  role => {
    const body = "检查完成\n\n";
    const second = "HISTORY.md:7-11|note=[另一处]";
    const row = { ...assistant(body + footer + "\n\n" + citation(second)), role };
    expect(displayMessageText(row, "codex")).toBe(body);
    expect(memoryCitationOf(row, "codex")?.entries).toEqual([source, second]);
    const rows = buildRows([row], { engine: "codex", streaming: false });
    expect(findTimelineMatches(rows, "检查完成")).toHaveLength(1);
    expect(findTimelineMatches(rows, "MEMORY.md")).toEqual([]);
    expect(findTimelineMatches(rows, "HISTORY.md")).toEqual([]);
  },
);

it("keeps the original order of a long sequence of independent source blocks", () => {
  const entries = Array.from({ length: 256 }, (_, i) => "MEMORY.md:" + (i + 1) + "-" + (i + 2) + "|note=[来源]");
  const body = "正文 ✅\n\n";
  const row = assistant(body + entries.map(citation).join("\n\n"));
  expect(displayMessageText(row, "codex")).toBe(body);
  expect(memoryCitationOf(row, "codex")?.entries).toEqual(entries);
});

it.each(projectionCases)("projects the shared Markdown case $name", ({ raw, visible }) => {
  expect(displayMessageText(assistant(raw), "codex")).toBe(visible);
});
