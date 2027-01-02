import { engineDeps, resetStore, WS } from "../chat-store-test-fixture";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type Message, type SessionPage } from "@/lib/ipc";
import { displayMessageText, memoryCitationOf } from "../codex-memory-citation";
import { COMPACT_SUMMARY_ROLE } from "../internal-rows";
import { useChatStore } from "../store";
import { handleEngineEvents, type ChatEngineEvent } from "./engine-events";

const source = (start: number) => ({
  entries: [{ path: "MEMORY.md", lineStart: start, lineEnd: start + 2, note: "来源" }],
  threadIds: [],
});
const entry = "MEMORY.md:2-4|note=[来源]";
const footer = "<oai-mem-citation><citation_entries>" + entry + "</citation_entries></oai-mem-citation>";
const get = useChatStore.getState;
const row = (role: string, text: string, fields: Partial<Message> = {}): Message =>
  ({ role, text, seq: 0, ts: null, ...fields });

type Event = Pick<ChatEngineEvent, "kind" | "data" | "assistantItemId" | "assistantPhase">;
function observe() {
  const sessionId = "late-history";
  const runId = "observed-run";
  let seq = 0;
  const page = Promise.withResolvers<SessionPage>();
  vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
  const loading = get().selectSession("codex", sessionId, WS);
  const push = (...events: Event[]) => handleEngineEvents(events.map(event => ({
    ...event, engine: "codex", sessionId, runId, seq: ++seq,
  })), engineDeps());
  return {
    push,
    async load(...messages: Message[]) {
      page.resolve({
        messages: [row("user", "检查"), ...messages].map((message, i) => ({ ...message, seq: i + 1 })),
        nextBefore: null, subagentHistory: [],
      });
      await loading;
    },
    finish() {
      push({ kind: "done", data: { usage: null } });
      return get().bySession["codex/" + sessionId].messages;
    },
  };
}

beforeEach(resetStore);

describe.each(["context_summary", COMPACT_SUMMARY_ROLE])("late Codex history ending in %s", role => {
  it("keeps the old source and restores the live prefix when the same item continues", async () => {
    const turn = observe();
    turn.push({ kind: "delta", assistantItemId: "a", data: "已完成" });
    await turn.load(row("assistant", "已完成\n\n" + footer), row(role, "摘要"));
    turn.push({ kind: "delta", assistantItemId: "a", data: "第二次检查" });
    const messages = turn.finish();

    expect(messages.map(m => [m.role, displayMessageText(m, "codex").trimEnd()])).toEqual([
      ["user", "检查"], ["assistant", "已完成"], [role, "摘要"], ["assistant", "已完成第二次检查"],
    ]);
    expect(memoryCitationOf(messages[1], "codex")?.entries).toEqual([entry]);
    expect(memoryCitationOf(messages[3], "codex")).toBeUndefined();
  });

  it("retains one matching commentary and its source when a new item starts", async () => {
    const turn = observe();
    turn.push(
      { kind: "delta", assistantItemId: "a", data: "过程说明" },
      { kind: "assistant_phase", data: { itemId: "a", phase: "commentary" } },
    );
    await turn.load(row("assistant", "过程说明\n\n" + footer, { assistantPhase: "commentary" }), row(role, "摘要"));
    turn.push({ kind: "delta", assistantItemId: "b", assistantPhase: "final_answer", data: "最终答复" });
    const messages = turn.finish();

    expect(messages.map(m => [m.role, displayMessageText(m, "codex").trimEnd()])).toEqual([
      ["user", "检查"], ["assistant", "过程说明"], [role, "摘要"], ["assistant", "最终答复"],
    ]);
    expect(memoryCitationOf(messages[1], "codex")?.entries).toEqual([entry]);
    expect(messages[3].assistantPhase).toBe("final_answer");
    expect(memoryCitationOf(messages[3], "codex")).toBeUndefined();
  });

  it("keeps late phase and citation on the live answer when a continuation restores its prefix", async () => {
    const turn = observe();
    turn.push({ kind: "delta", assistantItemId: "a", data: "已完成" });
    await turn.load(row("assistant", "已完成"), row(role, "摘要"));
    turn.push(
      { kind: "assistant_phase", data: { itemId: "a", phase: "final_answer", memoryCitation: source(8) } },
      { kind: "delta", assistantItemId: "a", data: "第二次检查" },
    );
    const messages = turn.finish();

    expect(messages).toMatchObject([
      { role: "user", text: "检查" },
      { role: "assistant", text: "已完成" },
      { role, text: "摘要" },
      {
        role: "assistant", text: "已完成第二次检查", assistantItemKey: JSON.stringify(["observed-run", "a"]),
        assistantPhase: "final_answer", memoryCitation: source(8),
      },
    ]);
    expect(messages[1].assistantPhase).toBeUndefined();
    expect(memoryCitationOf(messages[1], "codex")).toBeUndefined();
  });
});

describe.each([undefined, "context_summary", COMPACT_SUMMARY_ROLE])("metadata after history (summary: %s)", role => {
  it.each([
    { difference: "phase", phase: "commentary", start: 8 },
    { difference: "citation", phase: "final_answer", start: 2 },
  ])("separates matching text after a late $difference identifies a different answer", async ({ phase, start }) => {
    const turn = observe();
    turn.push({ kind: "delta", assistantItemId: "answer", data: "OK" });
    await turn.load(
      row("assistant", "OK", { assistantPhase: phase, memoryCitation: source(start) }),
      ...(role ? [row(role, "摘要")] : []),
    );
    turn.push({ kind: "assistant_phase", data: { itemId: "answer", phase: "final_answer", memoryCitation: source(8) } });
    const messages = turn.finish();

    expect(messages).toMatchObject([
      { role: "user", text: "检查" },
      { role: "assistant", text: "OK", assistantPhase: phase, memoryCitation: source(start) },
      ...(role ? [{ role, text: "摘要" }] : []),
      {
        role: "assistant", text: "OK", assistantItemKey: JSON.stringify(["observed-run", "answer"]),
        assistantPhase: "final_answer", memoryCitation: source(8),
      },
    ]);
    expect(messages[1].assistantItemKey).toBeUndefined();
  });

  it("leaves one copy when the late citation agrees with the saved footer", async () => {
    const turn = observe();
    turn.push({ kind: "delta", assistantItemId: "a", data: "OK" });
    await turn.load(row("assistant", "OK\n\n" + footer), ...(role ? [row(role, "摘要")] : []));
    turn.push({ kind: "assistant_phase", data: { itemId: "a", phase: "final_answer", memoryCitation: source(2) } });
    const answers = turn.finish().filter(m => m.role === "assistant");
    expect(answers).toHaveLength(1);
    expect(answers[0]).toMatchObject({ assistantPhase: "final_answer", assistantItemKey: JSON.stringify(["observed-run", "a"]) });
    expect(memoryCitationOf(answers[0], "codex")?.entries).toEqual([entry]);
  });
});

it.each([
  { reason: "phase", saved: { assistantPhase: "commentary" } },
  { reason: "different item in this request", saved: { assistantItemKey: JSON.stringify(["observed-run", "old"]) } },
  { reason: "same item id in a previous request", saved: { assistantItemKey: JSON.stringify(["older-run", "answer"]) } },
  { reason: "citation line numbers", saved: { memoryCitation: source(2) } },
])("keeps identical text when the $reason differs", async ({ saved }) => {
  const turn = observe();
  turn.push(
    { kind: "delta", assistantItemId: "answer", data: "OK" },
    { kind: "assistant_phase", data: { itemId: "answer", phase: "final_answer", memoryCitation: source(8) } },
  );
  await turn.load(row("assistant", "OK", saved));
  const answers = turn.finish().filter(m => m.role === "assistant");
  expect(answers).toHaveLength(2);
  expect(answers[0]).toMatchObject({ text: "OK", ...saved });
  expect(answers[1]).toMatchObject({
    text: "OK", assistantItemKey: JSON.stringify(["observed-run", "answer"]),
    assistantPhase: "final_answer", memoryCitation: source(8),
  });
});

it.each([2, 8])("compares a saved text footer to live metadata starting at line %i", async start => {
  const turn = observe();
  turn.push(
    { kind: "delta", assistantItemId: "a", data: "OK" },
    { kind: "assistant_phase", data: { itemId: "a", phase: "final_answer", memoryCitation: source(start) } },
  );
  await turn.load(row("assistant", "OK\n\n" + footer));
  const answers = turn.finish().filter(m => m.role === "assistant");
  const entries = answers.map(m => memoryCitationOf(m, "codex")?.entries);
  expect(entries).toEqual(start === 2 ? [[entry]] : [[entry], ["MEMORY.md:8-10|note=[来源]"]]);
});
