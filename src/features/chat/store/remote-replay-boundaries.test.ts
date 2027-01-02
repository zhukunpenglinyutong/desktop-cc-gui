import { engineDeps, resetStore, WS } from "../chat-store-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc, type Message, type SessionPage } from "@/lib/ipc";
import { sessionKey, useChatStore } from "../store";
import { handleEngineEvents, type ChatEngineEvent } from "./engine-events";
import { optimisticMeta, upsertSessionMetaInto } from "./engine-session";
import { drainPending, runRouting } from "./stream";

const { getState: get, setState: set } = useChatStore;
const epoch = Date.UTC(2026, 11, 29, 12);
const done = { usage: null };
const read = vi.mocked(ipc.loadSessionPage);
const deps = {
  ...engineDeps(),
  upsertSessionMeta: (meta: ReturnType<typeof optimisticMeta>) => upsertSessionMetaInto(set, meta),
};

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(epoch);
  vi.clearAllMocks();
  resetStore();
  read.mockReset().mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });
  set({ sessions: [], hiddenRemoteSessions: [] });
});

afterEach(() => {
  for (const key of Object.keys(get().bySession)) drainPending(key);
  vi.clearAllTimers();
  vi.useRealTimers();
  resetStore();
});

function emit(...events: ChatEngineEvent[]) {
  handleEngineEvents(events, deps);
}

function saved(seq: number, role: string, text: string, offset = seq): Message {
  return { seq, role, text, ts: new Date(epoch + offset).toISOString() };
}

function conversation(sessionId: string, engine = "codex") {
  const tab = { engine, sessionId, workspacePath: WS };
  const key = sessionKey(engine, sessionId, WS);
  const meta = optimisticMeta(engine, sessionId, WS, "Existing");
  set({ sessions: [meta] });
  const state = () => get().bySession[key];
  const rows = () => state().messages;
  const open = async (messages: Message[], nextBefore: number | null = null) => {
    read.mockResolvedValueOnce({ messages, nextBefore, subagentHistory: [] });
    await get().selectSession(engine, sessionId, WS);
    expect(state().historyLoaded).toBe(true);
    expect(state().nextBefore).toBe(nextBefore);
  };
  function run(suffix: string, workspacePath = WS) {
    const runId = sessionId + "-run-" + suffix;
    const remoteRequestId = sessionId + "-request-" + suffix;
    return (seq: number, kind: ChatEngineEvent["kind"], data: unknown, text?: string, offset = 0): ChatEngineEvent => ({
      ...tab, workspacePath, runId, remoteRequestId, seq, kind, data,
      ...(text !== undefined && { remotePrompt: { text, ts: epoch + offset, images: [] } }),
    });
  }
  function settled() {
    expect(state().streaming).toBe(false);
    expect(get().streamingByKey[key]).toBeFalsy();
    expect(runRouting.size).toBe(0);
    expect(rows().every((row, i, all) => !row.live && (!i || row.seq > all[i - 1].seq))).toBe(true);
  }
  return { key, meta, state, rows, open, run, settled };
}

it.each(["before", "during", "after"] as const)(
  "keeps the partial reply intact when replay catches up %s the older page arrives", async timing => {
    const chat = conversation("paged-replay-" + timing);
    const turn = chat.run("files");
    const calls = Array.from({ length: 99 }, (_, n) => ({
      role: "tool", text: "Read", path: n + ".txt", toolCallId: "read-" + n,
    }));
    emit(
      turn(1, "launch", {}, "Inspect"),
      ...calls.map((call, i) => turn(i + 2, "message", call)),
      turn(101, "delta", "结果"),
    );
    await chat.open([
      ...calls.map((call, i) => ({ ...saved(i + 2, "tool", "Read"), ...call })),
      saved(101, "assistant", "结果已确认"),
    ], 2);
    expect(chat.rows()).toHaveLength(100);
    expect(chat.rows().at(-1)?.text).toBe("结果已确认");
    const middle = turn(102, "delta", "已");
    const end = turn(103, "delta", "确认");
    if (timing === "before") emit(middle, end);
    const page = Promise.withResolvers<SessionPage>();
    read.mockReturnValueOnce(page.promise);
    const loading = get().loadEarlier(chat.key);
    expect(read).toHaveBeenLastCalledWith("codex", chat.meta.sessionId, 100, 2);
    if (timing === "during") emit(middle);
    page.resolve({ messages: [saved(1, "user", "Inspect")], nextBefore: null, subagentHistory: [] });
    await loading;
    expect(chat.state().nextBefore).toBeNull();
    if (timing === "after") emit(middle);
    if (timing !== "before") emit(end);
    emit(turn(104, "delta", "。"), turn(105, "done", done));
    expect(chat.rows().filter(row => row.role === "user").map(row => row.text)).toEqual(["Inspect"]);
    expect(chat.rows().filter(row => row.role === "tool").map(row => row.toolCallId))
      .toEqual(calls.map(row => row.toolCallId));
    expect(chat.rows().filter(row => row.role === "assistant").map(row => row.text)).toEqual(["结果已确认。"]);
    chat.settled();
  },
);

it.each(["none", "middle", "all", "before final echo"] as const)(
  "keeps three failed identical prompts separate from the successful retry (saved failures: %s)", async mode => {
    const chat = conversation("repeated-" + mode, "claude");
    const requests: string[] = [];
    const history: Message[] = [];
    for (let i = 0; i < 3; i++) {
      const attempt = chat.run("failed-" + i);
      const launch = attempt(1, "launch", {}, "继续", i * 300);
      requests.push(launch.remoteRequestId!);
      emit(launch, attempt(2, "error", "exit 7"));
      if (mode === "all" || (mode === "middle" && i === 1)) {
        history.push(saved(history.length + 1, "user", "继续", i * 300 + 10));
      }
    }
    const retry = chat.run("success");
    const accepted = retry(1, "launch", {}, "继续", 900);
    history.push(saved(history.length + 1, "user", "继续", 910));
    history.push(saved(history.length + 1, "assistant", "完成", 960));
    if (mode === "before final echo") await chat.open(history);
    emit(accepted, retry(2, "delta", "完成"), retry(3, "done", done));
    if (mode !== "before final echo") await chat.open(history);
    expect(chat.rows().map(row => [row.role, row.text, row.remoteRequestId, !!row.remoteFailed])).toEqual([
      ...requests.map(id => ["user", "继续", id, true]),
      ["user", "继续", accepted.remoteRequestId, false],
      ["assistant", "完成", undefined, false],
    ]);
    chat.settled();
  },
);

it.each(["earlier", "later"] as const)(
  "keeps each model and its requested and served values on the correct saved reply when the %s turn settles first",
  async first => {
    const chat = conversation("model-history-" + first);
    const a = chat.run("a");
    const b = chat.run("b");
    const requestedA = { model: "model-a", effort: "high" };
    const requestedB = { model: "model-b", effort: "medium" };
    const servedA = { model: "deployment-a", effort: "high" };
    const servedB = { model: "deployment-b", effort: "medium" };
    const startA = a(1, "launch", { ...requestedA, reportsServed: true }, "First");
    const startB = b(1, "launch", { ...requestedB, reportsServed: true }, "Second", 50);
    emit(startA, a(2, "delta", "A"), startB, b(2, "delta", "B"));
    await chat.open([
      saved(1, "user", "First", 1), saved(2, "assistant", "A1", 150),
      saved(3, "user", "Second", 55), saved(4, "assistant", "B2", 170),
    ]);
    emit(a(3, "served", servedA), b(3, "served", servedB), b(4, "delta", "2"), a(4, "delta", "1"));
    const finishA = a(5, "done", done);
    const finishB = b(5, "done", done);
    emit(first === "earlier" ? finishA : finishB);
    expect(chat.state().streaming).toBe(true);
    emit(first === "earlier" ? finishB : finishA);
    expect(chat.rows()).toMatchObject([
      { role: "user", remoteRequestId: startA.remoteRequestId },
      { role: "assistant", text: "A1", ...requestedA, responseCheck: { requested: requestedA, served: servedA } },
      { role: "user", remoteRequestId: startB.remoteRequestId },
      { role: "assistant", text: "B2", ...requestedB, responseCheck: { requested: requestedB, served: servedB } },
    ]);
    chat.settled();
  },
);

it("keeps an overlapping remote workspace out of the open local transcript with the same native id", async () => {
  const chat = conversation("same-native-id");
  const other = { ...chat.meta, workspacePath: "/tmp/remote", remote: true, remotePath: "/srv/thread.jsonl" };
  set({ sessions: [chat.meta, other] });
  await chat.open([saved(1, "user", "Old question", -5000), saved(2, "assistant", "Old answer", -4000)]);
  expect(chat.state().historySource?.workspacePath).toBe(WS);
  const local = chat.run("local");
  const remote = chat.run("remote", other.workspacePath);
  emit(local(1, "launch", { model: "local-model" }, "Local"), local(2, "delta", "Local "));
  emit(remote(1, "launch", { model: "remote-model" }, "Remote"), remote(2, "delta", "Remote output"));
  expect.soft(chat.rows().some(row => row.text.includes("Remote"))).toBe(false);
  emit(remote(3, "done", done));
  expect(chat.state().streaming).toBe(true);
  emit(local(3, "delta", "output"), local(4, "done", done));
  expect(chat.state().historySource?.workspacePath).toBe(WS);
  expect(chat.rows().map(row => row.text)).toEqual(["Old question", "Old answer", "Local", "Local output"]);
  expect(chat.rows().at(-1)?.model).toBe("local-model");
  chat.settled();
});

it("protects a restored local tab before its first history read has bound a source", async () => {
  const chat = conversation("restored-before-read");
  const tab = { engine: chat.meta.engine, sessionId: chat.meta.sessionId, workspacePath: WS };
  const other = { ...chat.meta, workspacePath: "/tmp/other", remote: true, remotePath: "/srv/other.jsonl" };
  set({ active: tab, activeEngine: tab.engine, openTabs: [tab], sessions: [chat.meta, other] });
  expect(chat.state()?.historySource).toBeUndefined();
  const remote = chat.run("other", other.workspacePath);
  emit(remote(1, "launch", {}, "Other question"), remote(2, "delta", "Other answer"));
  expect.soft(chat.state()?.messages ?? []).toEqual([]);
  expect.soft(get().streamingByKey[chat.key]).toBeFalsy();
  emit(remote(3, "done", done));
  await chat.open([saved(1, "user", "Local question"), saved(2, "assistant", "Local answer")]);
  expect(chat.state().historySource?.workspacePath).toBe(WS);
  expect(chat.rows().map(row => row.text)).toEqual(["Local question", "Local answer"]);
  chat.settled();
});

it.each(["same", "other"] as const)(
  "routes a pathless shutdown warning after the %s workspace has finished", async origin => {
    const chat = conversation("shutdown-" + origin);
    await chat.open([saved(1, "user", "Existing"), saved(2, "assistant", "History")]);
    const run = chat.run("command", origin === "same" ? WS : "/tmp/unlisted");
    const launch = run(1, "launch", {}, "Run");
    emit(launch, run(2, "delta", "Output"), run(3, "done", done));
    // Rust releases the remote input at done. Exit diagnostics retain the run and native session IDs.
    emit({
      engine: launch.engine, sessionId: launch.sessionId, runId: launch.runId,
      seq: 4, kind: "warn", data: "engine stderr: cleanup failed",
    });
    expect(chat.rows().map(row => row.text)).toEqual(origin === "same"
      ? ["Existing", "History", "Run", "Output"] : ["Existing", "History"]);
    if (origin === "same") expect(chat.state().error).toContain("cleanup failed");
    else expect.soft(chat.state().error).toBeNull();
    chat.settled();
  },
);

it("keeps both live answers in order when the older page restores the first prompt mid-replay", async () => {
  const chat = conversation("overlapping-older-page");
  const a = chat.run("first");
  const b = chat.run("second");
  const calls = Array.from({ length: 97 }, (_, i) => ({
    role: "tool", text: "Read", toolCallId: "read-" + i, path: i + ".txt",
  }));
  emit(
    a(1, "launch", {}, "First"),
    ...calls.map((call, i) => a(i + 2, "message", call)),
    a(99, "delta", "Al"),
    b(1, "launch", {}, "Second", 125), b(2, "delta", "Br"),
  );
  await chat.open([
    ...calls.map((call, i) => ({ ...saved(i + 2, "tool", "Read"), ...call })),
    saved(99, "assistant", "Alpha", 120),
    saved(100, "user", "Second", 130), saved(101, "assistant", "Bravo", 140),
  ], 2);
  expect(chat.rows()).toHaveLength(100);
  const older = Promise.withResolvers<SessionPage>();
  read.mockReturnValueOnce(older.promise);
  const loading = get().loadEarlier(chat.key);
  expect(read).toHaveBeenLastCalledWith("codex", chat.meta.sessionId, 100, 2);
  emit(b(3, "delta", "av"));
  older.resolve({ messages: [saved(1, "user", "First")], nextBefore: null, subagentHistory: [] });
  await loading;
  expect(chat.state().nextBefore).toBeNull();
  emit(a(100, "delta", "pha"), b(4, "delta", "o"), a(101, "delta", "!"), a(102, "done", done));
  expect(chat.state().streaming).toBe(true);
  emit(b(5, "delta", "?"), b(6, "done", done));
  expect(chat.rows().filter(row => row.role === "tool").map(row => row.toolCallId))
    .toEqual(calls.map(call => call.toolCallId));
  expect(chat.rows().filter(row => row.role !== "tool").map(row => [row.role, row.text])).toEqual([
    ["user", "First"], ["assistant", "Alpha!"], ["user", "Second"], ["assistant", "Bravo?"],
  ]);
  chat.settled();
});

it.each(["streamed", "saved only"] as const)(
  "keeps a failed retry's partial answer once when it was %s and no further retry was sent", async delivery => {
    const chat = conversation("failed-with-output-" + delivery, "claude");
    const first = chat.run("failed");
    const retry = chat.run("failed-again");
    const initial = first(1, "launch", {}, "继续");
    const repeated = retry(1, "launch", {}, "继续", 500);
    emit(initial, { ...first(2, "error", "exit 7"), ts: epoch + 100 });
    emit(repeated);
    if (delivery === "streamed") emit({ ...retry(2, "delta", "已读取"), ts: epoch + 550 });
    emit({ ...retry(3, "error", "stream interrupted"), ts: epoch + 650 });
    await chat.open([saved(1, "user", "继续", 510), saved(2, "assistant", "已读取部分", 570)]);
    expect(chat.rows()).toMatchObject([
      { role: "user", text: "继续", remoteRequestId: initial.remoteRequestId, remoteFailed: true },
      { role: "user", text: "继续", remoteRequestId: repeated.remoteRequestId, remoteFailed: true },
      { role: "assistant", text: "已读取部分" },
    ]);
    chat.settled();
  },
);

async function openOtherWorkspace(meta: ReturnType<typeof optimisticMeta>, sessionId: string, keepOriginal: boolean) {
  const other = { ...meta, sessionId, workspacePath: "/tmp/other", remote: true, remotePath: "/srv/thread.jsonl" };
  set({ sessions: keepOriginal ? [meta, other] : [other] });
  vi.mocked(ipc.loadRemoteSessionPage).mockResolvedValueOnce({
    messages: [saved(1, "user", "Other question"), saved(2, "assistant", "Other answer")],
    nextBefore: null, subagentHistory: [],
  });
  await get().selectSession(other.engine, sessionId, other.workspacePath);
  const key = sessionKey(other.engine, sessionId, other.workspacePath);
  const state = () => get().bySession[key];
  expect(get().active).toMatchObject({ sessionId, workspacePath: other.workspacePath });
  expect(state().historySource?.workspacePath).toBe(other.workspacePath);
  expect(state().messages.map(row => row.text)).toEqual(["Other question", "Other answer"]);
  return { key, state };
}

it.each([
  ["warn", true], ["warn", false], ["error", false],
] as const)("ignores a late %s after switching to another source with the same id (previous source listed: %s)",
  async (kind, listed) => {
    const chat = conversation("switch-after-done-" + kind + "-" + listed);
    await chat.open([]);
    const run = chat.run("old");
    const start = run(1, "launch", {}, "Old question");
    emit(start, run(2, "delta", "Old answer"), run(3, "done", done));
    expect(chat.rows().map(row => row.text)).toEqual(["Old question", "Old answer"]);
    chat.settled();
    get().closeTab(chat.meta.engine, chat.meta.sessionId, WS);
    await openOtherWorkspace(chat.meta, chat.meta.sessionId, listed);
    emit({
      runId: start.runId, engine: start.engine, sessionId: start.sessionId,
      seq: 4, kind, data: "engine stderr: old process failed",
    });
    expect(chat.rows().map(row => row.text)).toEqual(["Other question", "Other answer"]);
    expect.soft(chat.state().error).toBeNull();
    chat.settled();
  },
);

it.each(["done", "error"] as const)(
  "releases the provisional run on %s when the corrected id is already open in another workspace", async terminal => {
    const chat = conversation("provisional-" + terminal);
    await chat.open([saved(1, "user", "Previous"), saved(2, "assistant", "History")]);
    const corrected = "confirmed-" + terminal;
    const other = await openOtherWorkspace(chat.meta, corrected, true);
    const run = chat.run("provisional");
    const start = run(1, "launch", {}, "Inspect");
    emit(start, run(2, "delta", "Partial"));
    expect(runRouting.get(start.runId)).toBe(chat.key);
    expect(get().streamingByKey[chat.key]).toBe(true);
    // The reader updates the native id but retains the submitting workspace.
    emit(
      { ...run(3, "session", corrected), sessionId: corrected },
      { ...run(4, "delta", " reply"), sessionId: corrected },
      { ...run(5, terminal, terminal === "done" ? done : "exit 7"), sessionId: corrected },
    );
    expect(other.state().messages.map(row => row.text)).toEqual(["Other question", "Other answer"]);
    expect(other.state().error).toBeNull();
    expect(other.state().streaming).toBe(false);
    expect(get().streamingByKey[other.key]).toBeFalsy();
    expect(chat.rows().map(row => row.text)).toEqual(["Previous", "History", "Inspect", "Partial reply"]);
    expect.soft(runRouting.has(start.runId)).toBe(false);
    expect.soft(get().streamingByKey[chat.key]).toBeFalsy();
    chat.settled();
  },
);

it("preserves a replay through a tools-only page and a second load that restores its prompt", async () => {
  const chat = conversation("two-older-pages");
  const a = chat.run("scan");
  const b = chat.run("sibling");
  const tools = Array.from({ length: 199 }, (_, i) => ({
    role: "tool", text: "Read", toolCallId: "call-" + i, path: i + ".txt",
  }));
  const history = tools.map((tool, i) => ({ ...saved(i + 2, "tool", "Read"), ...tool }));
  emit(a(1, "launch", {}, "Scan"), ...tools.map((tool, i) => a(i + 2, "message", tool)), a(201, "delta", "Pr"));
  await chat.open([...history.slice(100), saved(201, "assistant", "Progress")], 102);
  expect(chat.rows()).toHaveLength(100);
  read.mockResolvedValueOnce({ messages: history.slice(0, 100), nextBefore: 2, subagentHistory: [] });
  await get().loadEarlier(chat.key);
  expect(read).toHaveBeenLastCalledWith("codex", chat.meta.sessionId, 100, 102);
  expect(chat.state().nextBefore).toBe(2);
  expect(chat.rows()).toHaveLength(200);
  emit(b(1, "launch", {}, "Next", 250), b(2, "delta", "Ready"), a(202, "delta", "ogr"));
  read.mockResolvedValueOnce({ messages: [saved(1, "user", "Scan")], nextBefore: null, subagentHistory: [] });
  await get().loadEarlier(chat.key);
  expect(read).toHaveBeenLastCalledWith("codex", chat.meta.sessionId, 100, 2);
  expect(chat.state().nextBefore).toBeNull();
  emit(a(203, "delta", "ess"), a(204, "delta", "!"), a(205, "done", done));
  expect(chat.state().streaming).toBe(true);
  emit(b(3, "done", done));
  expect(chat.rows().filter(row => row.role === "tool").map(row => row.toolCallId))
    .toEqual(tools.map(tool => tool.toolCallId));
  expect(chat.rows().filter(row => row.role !== "tool").map(row => [row.role, row.text])).toEqual([
    ["user", "Scan"], ["assistant", "Progress!"], ["user", "Next"], ["assistant", "Ready"],
  ]);
  chat.settled();
});

it.each(["only retry", "no exit time", "both", "failed partial"] as const)(
  "keeps a preloaded retry transcript on the successful submission (saved: %s)", async mode => {
    const chat = conversation("preload-" + mode, "claude");
    const first = chat.run("failed");
    const retry = chat.run("saved-retry");
    const initial = first(1, "launch", {}, "继续");
    const next = retry(1, "launch", {}, "继续", 500);
    await chat.open([
      ...(mode === "only retry" || mode === "no exit time" ? [] : [saved(1, "user", "继续", 15)]),
      ...(mode === "failed partial" ? [saved(2, "assistant", "中断前", 60)] : []),
      saved(3, "user", "继续", 510), saved(4, "assistant", "完成", 600),
    ]);
    const failed = first(2, "error", "exit 7");
    emit(initial, mode === "no exit time" ? failed : { ...failed, ts: epoch + 100 });
    emit(next, retry(2, "delta", "完成"), retry(3, "done", done));
    expect(chat.rows().map(row => [row.text, row.remoteRequestId, !!row.remoteFailed])).toEqual([
      ["继续", initial.remoteRequestId, true],
      ...(mode === "failed partial" ? [["中断前", undefined, false]] : []),
      ["继续", next.remoteRequestId, false], ["完成", undefined, false],
    ]);
    chat.settled();
  },
);

it("separates adjacent items when one native paragraph contains both of them", async () => {
  const chat = conversation("joined-items");
  const run = chat.run("remote");
  await chat.open([
    saved(1, "user", "检查"), saved(2, "assistant", "检查中，完成"),
    saved(3, "user", "后来"), saved(4, "assistant", "无关", 500),
  ]);
  const launch = run(1, "launch", {}, "检查");
  const source = (line: number) => ({
    entries: [{ path: "notes.md", lineStart: line, lineEnd: line, note: "来源" }], threadIds: [],
  });
  emit(
    launch,
    { ...run(2, "message", { role: "assistant", text: "检查中，", memoryCitation: source(1) }),
      assistantItemId: "status", assistantPhase: "commentary" },
    { ...run(3, "message", { role: "assistant", text: "完成", memoryCitation: source(2) }),
      assistantItemId: "answer", assistantPhase: "final_answer" },
    run(4, "done", done),
  );
  expect(chat.rows().map(row => [row.seq, row.text])).toEqual([
    [1, "检查"], [2, "检查中，"], [3, "完成"], [4, "后来"], [5, "无关"],
  ]);
  expect(chat.rows()[1]).toMatchObject({
    assistantItemKey: JSON.stringify([launch.runId, "status"]), assistantPhase: "commentary", memoryCitation: source(1),
  });
  expect(chat.rows()[2]).toMatchObject({
    assistantItemKey: JSON.stringify([launch.runId, "answer"]), assistantPhase: "final_answer", memoryCitation: source(2),
  });
  chat.settled();
});

it.each(["history", "live"].flatMap(order => [true, false].map(savedSource => ({ order, savedSource }))))(
  "preserves the source on its own side of a live thought ($order first, native source: $savedSource)",
  async ({ order, savedSource }) => {
    const chat = conversation("split-source-" + order + savedSource);
    const run = chat.run("remote");
    const source = { entries: [{ path: "notes.md", lineStart: 5, lineEnd: 6, note: "说明" }], threadIds: [] };
    const history = [saved(1, "user", "检查"), {
      ...saved(2, "assistant", "检查中，完成"), ...(savedSource && { memoryCitation: source }),
    }];
    if (order === "history") await chat.open(history);
    const launch = run(1, "launch", {}, "检查");
    emit(
      launch,
      { ...run(2, "message", {
        role: "assistant", text: "检查中，", ...(!savedSource && { memoryCitation: source }),
      }), assistantItemId: "status", assistantPhase: "commentary" },
      run(3, "thinking", "继续检查"),
      { ...run(4, "message", { role: "assistant", text: "完成" }), assistantItemId: "answer" },
      run(5, "done", done),
    );
    if (order === "live") await chat.open(history);
    expect(chat.rows().map(row => [row.seq, row.text])).toEqual([
      [1, "检查"], [2, "检查中，"], [3, "继续检查"], [4, "完成"],
    ]);
    expect(chat.rows().filter(row => row.role === "assistant").map(row => [
      row.assistantItemKey, row.assistantPhase, row.memoryCitation,
    ])).toEqual([
      [JSON.stringify([launch.runId, "status"]), "commentary", savedSource ? undefined : source],
      [JSON.stringify([launch.runId, "answer"]), undefined, savedSource ? source : undefined],
    ]);
    chat.settled();
  },
);
