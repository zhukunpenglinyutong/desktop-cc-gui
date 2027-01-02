import { WS, resetStore, engineDeps } from "../chat-store-test-fixture";
import { beforeEach, expect, it, vi } from "vitest";
import { ipc, type SessionPage } from "@/lib/ipc";
import { displayMessageText, memoryCitationOf } from "../codex-memory-citation";
import { COMPACT_SUMMARY_ROLE } from "../internal-rows";
import { useChatStore } from "../store";
import { handleEngineEvents } from "./engine-events";

const memoryCitation = {
  entries: [{ path: "MEMORY.md", lineStart: 2, lineEnd: 4, note: "来源" }],
  threadIds: [],
};
const entry = "MEMORY.md:2-4|note=[来源]";
const footer = "<oai-mem-citation><citation_entries>" + entry + "</citation_entries></oai-mem-citation>";
const get = useChatStore.getState;

beforeEach(resetStore);

it.each([
  { role: null, withFooter: true },
  { role: "context_summary", withFooter: false },
  { role: COMPACT_SUMMARY_ROLE, withFooter: true },
  { role: "user", withFooter: true },
])("matches a live citation against a late first page with role=$role and footer=$withFooter", async ({ role, withFooter }) => {
  const sessionId = "history-" + role;
  const event = { engine: "codex", sessionId, runId: "run-" + sessionId };
  const page = Promise.withResolvers<SessionPage>();
  vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
  const loading = get().selectSession("codex", sessionId, WS);
  handleEngineEvents([
    { ...event, seq: 1, kind: "delta", assistantItemId: "answer", data: "已完成" },
    { ...event, seq: 2, kind: "assistant_phase", data: { itemId: "answer", phase: "final_answer", memoryCitation } },
  ], engineDeps());
  const saved = [
    { seq: 1, role: "user", text: "检查", ts: null },
    { seq: 2, role: "assistant", text: withFooter ? "已完成\n\n" + footer : "已完成", ts: null },
    ...(role ? [{ seq: 3, role, text: role === "user" ? "再检查一次" : "摘要", ts: null }] : []),
  ];
  page.resolve({ messages: saved, nextBefore: null, subagentHistory: [] });
  await loading;
  handleEngineEvents([{ ...event, seq: 3, kind: "done", data: { usage: null } }], engineDeps());
  const rows = get().bySession["codex/" + sessionId].messages;
  const expected = saved.map(row => row.role);
  if (role === "user") expected.push("assistant");
  expect(rows.map(row => row.role)).toEqual(expected);
  for (const answer of rows.filter(row => row.role === "assistant")) {
    expect(displayMessageText(answer, "codex").trimEnd()).toBe("已完成");
    expect(memoryCitationOf(answer, "codex")?.entries).toEqual([entry]);
  }
});

it("preserves item identities and source ownership for events preceding the send acknowledgement", async () => {
  const tab = { engine: "codex", sessionId: "early-citation", workspacePath: WS };
  const event = { ...tab, runId: "legacy-codex-run" };
  const key = "codex/" + tab.sessionId;
  useChatStore.setState({ active: tab, openTabs: [tab], activeEngine: tab.engine });
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async () => {
    handleEngineEvents([
      { ...event, seq: 1, kind: "delta", data: "步骤", assistantItemId: "step", assistantPhase: "commentary" },
      { ...event, seq: 2, kind: "delta", data: "结论", assistantItemId: "answer", assistantPhase: "final_answer" },
      { ...event, seq: 3, kind: "assistant_phase", data: { itemId: "answer", memoryCitation } },
      { ...event, seq: 4, kind: "done", data: { usage: null } },
    ], engineDeps());
    return { runId: event.runId, sessionId: event.sessionId };
  });
  await get().send("检查", []);
  const rows = get().bySession[key].messages;
  expect(rows).toMatchObject([
    { role: "user", text: "检查" },
    { role: "assistant", text: "步骤", assistantPhase: "commentary", assistantItemKey: JSON.stringify([event.runId, "step"]) },
    { role: "assistant", text: "结论", assistantPhase: "final_answer", assistantItemKey: JSON.stringify([event.runId, "answer"]), memoryCitation },
  ]);
  expect(rows[1].memoryCitation).toBeUndefined();
});
