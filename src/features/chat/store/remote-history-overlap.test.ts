import { engineDeps, resetStore, WS } from "../chat-store-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc, type Message } from "@/lib/ipc";
import { sessionKey, useChatStore } from "../store";
import { handleEngineEvents, type ChatEngineEvent } from "./engine-events";
import { optimisticMeta, upsertSessionMetaInto } from "./engine-session";
import { drainPending, runRouting } from "./stream";
import { markTranscriptRows } from "./message-order";
import { finishHistoryReplay, mergeInitialHistory } from "./remote-history";

const { getState, setState } = useChatStore;
const now = Date.UTC(2026, 11, 29, 11);
const done = { usage: null };
const deps = { ...engineDeps(), upsertSessionMeta: (meta: ReturnType<typeof optimisticMeta>) => upsertSessionMetaInto(setState, meta) };

function deliver(...events: ChatEngineEvent[]) {
  handleEngineEvents(events, deps);
}

function saved(seq: number, role: string, text: string, ms = seq): Message {
  return { seq, role, text, ts: new Date(now + ms).toISOString() };
}

function conversation(sessionId: string, engine = "codex") {
  const tab = { engine, sessionId, workspacePath: WS };
  const key = sessionKey(engine, sessionId, WS);
  setState({ sessions: [optimisticMeta(engine, sessionId, WS, "Existing")] });
  const state = () => getState().bySession[key];
  const rows = () => state().messages;
  const shown = () => rows().map(row => [row.role, row.text]);
  const open = async (messages: Message[], nextBefore: number | null = null) => {
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages, nextBefore, subagentHistory: [] });
    await getState().selectSession(engine, sessionId, WS);
    expect(state().historyLoaded).toBe(true);
  };
  const earlier = async (messages: Message[]) => {
    const cursor = state().nextBefore;
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages, nextBefore: null, subagentHistory: [] });
    await getState().loadEarlier(key);
    expect(ipc.loadSessionPage).toHaveBeenLastCalledWith(engine, sessionId, 100, cursor);
    expect(state().nextBefore).toBeNull();
  };
  const run = (id: string) => {
    const runId = sessionId + "-" + id;
    return (seq: number, kind: ChatEngineEvent["kind"], data: unknown, text?: string, time = now): ChatEngineEvent => ({
      ...tab, runId, remoteRequestId: runId, seq, kind, data,
      ...(text !== undefined && { remotePrompt: { text, ts: time } }),
    });
  };
  const settled = () => {
    expect(state().streaming).toBe(false);
    expect(getState().streamingByKey[key]).toBeFalsy();
    expect(runRouting.size).toBe(0);
    expect(rows().every((row, i, all) => !row.live && (!i || row.seq > all[i - 1].seq))).toBe(true);
  };
  return { key, state, rows, shown, open, earlier, run, settled };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(now);
  vi.clearAllMocks();
  resetStore();
  setState({ sessions: [] });
});

afterEach(() => {
  for (const id of Object.keys(getState().bySession)) drainPending(id);
  vi.clearAllTimers();
  vi.useRealTimers();
  resetStore();
});

it("extends the matching assistant row after a sibling inserts thinking before it", async () => {
  const chat = conversation("shifted-replies");
  await chat.open([
    saved(1, "user", "A"), saved(2, "assistant", "Answer A"),
    saved(3, "user", "B"), saved(4, "assistant", "Answer B"),
  ]);
  const a = chat.run("a");
  const b = chat.run("b");
  deliver(a(1, "launch", {}, "A"), b(1, "launch", {}, "B"));
  deliver(a(2, "thinking", "Plan"), a(3, "delta", "Answer A"), b(2, "delta", "Answer B continued"));
  deliver(a(4, "done", done), b(3, "done", done));
  expect(chat.shown()).toEqual([
    ["user", "A"], ["thinking", "Plan"], ["assistant", "Answer A"],
    ["user", "B"], ["assistant", "Answer B continued"],
  ]);
  chat.settled();
});

it("retains both active replay positions when the first page contains future deltas", async () => {
  const chat = conversation("parallel-prefix");
  const a = chat.run("a");
  const b = chat.run("b");
  deliver(a(1, "launch", {}, "A"), a(2, "delta", "A1"), b(1, "launch", {}, "B"), b(2, "delta", "B1"));
  await chat.open([
    saved(1, "user", "A"), saved(2, "assistant", "A1A2"),
    saved(3, "user", "B"), saved(4, "assistant", "B1B2"),
  ]);
  deliver(a(3, "delta", "A2"), b(3, "delta", "B2"), a(4, "done", done), b(4, "done", done));
  expect(chat.shown()).toEqual([
    ["user", "A"], ["assistant", "A1A2"], ["user", "B"], ["assistant", "B1B2"],
  ]);
  chat.settled();
});

it("settles two concurrent turns when the first prompt is on the previous page", async () => {
  const chat = conversation("paged-overlap");
  const a = chat.run("a");
  const b = chat.run("b");
  const tools = Array.from({ length: 100 }, (_, i) => ({
    role: "tool", text: "Read", toolCallId: "read-" + i, path: i + ".txt",
  }));
  deliver(a(1, "launch", {}, "A"), ...tools.map((call, i) => a(i + 2, "message", call)));
  await chat.open(tools.map((call, i) => ({ ...saved(i + 2, "tool", "Read"), ...call })), 2);
  expect(chat.rows()).toHaveLength(100);
  const finishA = a(103, "done", done);
  deliver(b(1, "launch", {}, "B"), a(102, "delta", "Answer A"), finishA);
  expect.soft(runRouting.has(finishA.runId)).toBe(false);
  expect.soft(getState().streamingByKey[chat.key]).toBe(true);
  deliver(b(2, "delta", "Answer B"), b(3, "done", done));
  expect.soft(chat.shown().slice(100)).toEqual([
    ["assistant", "Answer A"], ["user", "B"], ["assistant", "Answer B"],
  ]);
  chat.settled();
  await chat.earlier([saved(1, "user", "A")]);
  expect(chat.rows()).toHaveLength(104);
  expect(chat.rows()[0]).toMatchObject({ role: "user", text: "A" });
  expect(chat.rows().filter(row => row.role === "tool").map(row => row.toolCallId))
    .toEqual(tools.map(call => call.toolCallId));
});

it.each(["unassigned", "preassigned"])(
  "keeps an OpenCode rejection out of another client's active session (%s)",
  async mode => {
    const chat = conversation("busy-" + mode, "opencode");
    await chat.open([]);
    const owner = chat.run("owner");
    const rejected = chat.run("rejected");
    const started = owner(1, "launch", {}, "Accepted");
    deliver(started, owner(2, "delta", "Working"));
    const busy = rejected(1, "error", "CCGUI_OPENCODE_SESSION_BUSY", "Rejected");
    if (mode === "unassigned") {
      busy.sessionId = null;
      delete busy.remotePrompt;
    }
    deliver(busy);
    expect.soft(runRouting.get(started.runId)).toBe(chat.key);
    expect.soft(getState().streamingByKey[chat.key]).toBe(true);
    expect.soft(chat.state().error).toBeNull();
    deliver(owner(3, "delta", " now"), owner(4, "done", done));
    expect(chat.shown()).toEqual([["user", "Accepted"], ["assistant", "Working now"]]);
    chat.settled();
  },
);

it.each([false, true])("keeps the answer on the successful Claude retry (failure saved: %s)", async persisted => {
  const chat = conversation("retry-" + persisted, "claude");
  const first = chat.run("failed");
  const retry = chat.run("retry");
  const initial = first(1, "launch", {}, "Continue");
  const failure = first(2, "error", "exit 7");
  if (!persisted) delete failure.remoteRequestId;
  deliver(initial, failure);
  const next = retry(1, "launch", {}, "Continue", now + 500);
  deliver(next, retry(2, "delta", "Ready"), retry(3, "done", done));
  await chat.open([
    ...(persisted ? [saved(1, "user", "Continue", 25)] : []),
    saved(2, "user", "Continue", 525), saved(3, "assistant", "Ready", 600),
  ]);
  expect(chat.rows()).toMatchObject([
    { role: "user", text: "Continue", remoteRequestId: initial.runId, remoteFailed: true },
    { role: "user", text: "Continue", remoteRequestId: next.runId },
    { role: "assistant", text: "Ready" },
  ]);
  chat.settled();
});

it.each(["live", "history"])("matches a command by call ID across different tool titles (%s first)", async order => {
  const chat = conversation("command-title-" + order);
  const turn = chat.run("shell");
  const call = { role: "tool", text: "pwd", toolCallId: "cmd" };
  const history = [
    saved(1, "user", "Directory?"),
    { ...saved(2, "tool", "exec_command"), toolCallId: "cmd", args: { cmd: "pwd" }, result: "work" },
    saved(3, "assistant", "Here"),
  ];
  if (order === "history") await chat.open(history);
  deliver(
    turn(1, "launch", {}, "Directory?"), turn(2, "message", call),
    turn(3, "message", { ...call, patch: true, result: "work" }),
    turn(4, "delta", "Here"), turn(5, "done", done),
  );
  if (order === "live") await chat.open(history);
  expect(chat.rows()).toMatchObject([
    { role: "user", text: "Directory?" },
    { role: "tool", toolCallId: "cmd", args: { cmd: "pwd" }, result: "work" },
    { role: "assistant", text: "Here" },
  ]);
  chat.settled();
});

it.each(["live", "history"])("joins remote receipts to a two-file patch (%s first)", async order => {
  const chat = conversation("patch-parent-" + order);
  const turn = chat.run("edit");
  const args = "*** Begin Patch\n*** Update File: a.md\n*** Add File: b.md\n*** End Patch";
  const parent = { ...saved(2, "tool", "apply_patch"), toolCallId: "patch", args };
  const history = [saved(1, "user", "Edit"), parent];
  const inputs = ["a.md", "b.md"].map((path, i) => ({
    role: "tool", text: "apply_patch", toolCallId: "codex:file:patch:" + i, args: { path },
  }));
  const completed = { ...inputs[0], patch: true, result: { status: "completed", details: { path: "a.md" } } };
  const declined = { ...inputs[1], patch: true, result: { status: "declined", isError: true } };
  if (order === "history") await chat.open(history);
  deliver(turn(1, "launch", {}, "Edit"), turn(2, "message", inputs[0]), turn(3, "message", inputs[1]));
  deliver(turn(4, "message", declined), turn(5, "message", completed), turn(6, "done", done));
  if (order === "live") await chat.open(history);
  expect(chat.rows()).toMatchObject([
    { role: "user", text: "Edit" },
    { role: "tool", text: "apply_patch", toolCallId: "patch", args },
  ]);
  expect(chat.rows()[1].result).toMatchObject({
    details: { perFileResults: expect.arrayContaining([
      expect.objectContaining({ toolCallId: inputs[0].toolCallId, status: "completed", path: "a.md" }),
      expect.objectContaining({ toolCallId: inputs[1].toolCallId, status: "declined", isError: true }),
    ]) },
  });
  chat.settled();
});

it.each(["repeated path", "leading thought"])("retains one paged turn with a live-only thought (%s)", async mode => {
  const chat = conversation("mixed-page-" + mode);
  const turn = chat.run("paged");
  const leading = mode === "leading thought";
  const calls = Array.from({ length: 99 }, (_, i) => ({
    role: "tool", text: "Read", path: (!leading && i === 1 ? 0 : i) + ".txt",
    toolCallId: leading ? "file-" + i : undefined,
  }));
  const thought = { role: "thinking", text: "Checking" };
  const steps = leading ? [thought, ...calls] : [...calls, thought];
  deliver(
    turn(1, "launch", {}, "Inspect"),
    ...steps.map((step, i) => step === thought ? turn(i + 2, "thinking", step.text) : turn(i + 2, "message", step)),
    turn(102, "delta", "Ready"), turn(103, "done", done),
  );
  await chat.open([
    ...calls.map((call, i) => ({ ...saved(i + 2, "tool", call.text), ...call })),
    saved(101, "assistant", "Ready"),
  ], 2);
  expect.soft(chat.rows().filter(row => row.role === "tool")).toHaveLength(99);
  if (!leading) expect.soft(chat.rows()).toHaveLength(101);
  expect(chat.state().nextBefore).toBe(2);
  await chat.earlier([saved(1, "user", "Inspect")]);
  expect(chat.rows()).toHaveLength(102);
  expect(chat.rows().map(row => row.path ?? row.text))
    .toEqual(["Inspect", ...steps.map(step => "path" in step ? step.path : step.text), "Ready"]);
  chat.settled();
});

it.each(["live", "history"].flatMap(order => [true, false].map(thinking => ({ order, thinking }))))(
  "reconciles two complete assistant messages with a single saved answer ($order first, thinking=$thinking)",
  async ({ order, thinking }) => {
    const chat = conversation("split-reply-" + order + thinking);
    const turn = chat.run("split");
    const history = [saved(1, "user", "Explain"), saved(2, "assistant", "Before. After.")];
    if (order === "history") await chat.open(history);
    deliver(
      turn(1, "launch", {}, "Explain"),
      turn(2, "message", { role: "assistant", text: "Before. " }),
      ...(thinking ? [turn(3, "thinking", "Consider")] : []),
      turn(4, "message", { role: "assistant", text: "After." }),
      turn(5, "done", done),
    );
    if (order === "live") await chat.open(history);
    expect(chat.rows().filter(row => row.role === "assistant").map(row => row.text).join("")).toBe("Before. After.");
    if (thinking) {
      expect(chat.shown()).toEqual([
        ["user", "Explain"], ["assistant", "Before. "], ["thinking", "Consider"], ["assistant", "After."],
      ]);
    }
    chat.settled();
  },
);

it.each(["live", "history"])("keeps the first turn's extra tool before a later saved prompt (%s first)", async order => {
  const chat = conversation("trailing-tool-" + order);
  const a = chat.run("a");
  const b = chat.run("b");
  const history = [
    saved(1, "user", "A"), saved(2, "assistant", "First"),
    saved(3, "user", "B"), saved(4, "assistant", "Second"),
  ];
  if (order === "history") await chat.open(history);
  deliver(
    a(1, "launch", {}, "A"), a(2, "delta", "First"),
    a(3, "message", { role: "tool", text: "Read", toolCallId: "extra" }), a(4, "done", done),
    b(1, "launch", {}, "B"), b(2, "delta", "Second"), b(3, "done", done),
  );
  if (order === "live") await chat.open(history);
  expect(chat.shown()).toEqual([
    ["user", "A"], ["assistant", "First"], ["tool", "Read"],
    ["user", "B"], ["assistant", "Second"],
  ]);
  chat.settled();
});

it.each(["First.", "Second."])("keeps a new same-text prompt after a completed answer (new answer: %s)", async answer => {
  const chat = conversation("repeat-" + answer);
  await chat.open([saved(1, "user", "继续", -1000), saved(2, "assistant", "First.", -700)]);
  const next = chat.run("next");
  deliver(next(1, "launch", {}, "继续"), next(2, "delta", answer), next(3, "done", done));
  expect(chat.shown()).toEqual([
    ["user", "继续"], ["assistant", "First."], ["user", "继续"], ["assistant", answer],
  ]);
  chat.settled();
});

it.each(["live", "history"])("recognizes a pasted prompt with a trailing newline when %s arrives first", async order => {
  const chat = conversation("newline-" + order);
  const history = [saved(1, "user", "分析这个函数"), saved(2, "assistant", "Ready")];
  if (order === "history") await chat.open(history);
  const turn = chat.run("paste");
  const prompt = turn(1, "launch", {}, "分析这个函数\n");
  deliver(prompt, turn(2, "delta", "Ready"), turn(3, "done", done));
  if (order === "live") await chat.open(history);
  expect(chat.rows()).toMatchObject([
    { role: "user", text: "分析这个函数\n", remoteRequestId: prompt.runId },
    { role: "assistant", text: "Ready" },
  ]);
  chat.settled();
});

it.each([false, true])("keeps repeated supplements within one native reply (streaming: %s)", streaming => {
  const page = [
    saved(1, "user", "Start"), saved(2, "user", "More"), saved(3, "assistant", "First"),
    saved(4, "user", "More"), saved(5, "assistant", "Next"), saved(6, "user", "More"),
    saved(7, "assistant", "Other"),
  ];
  markTranscriptRows(page);
  const id = "local-" + streaming;
  const live = [
    { ...page[0], localPrompt: { requestId: id }, remoteRequestId: id, remoteAcceptedAt: now },
    { ...page[1], steerId: "a" }, { ...page[2], live: false },
    { ...page[3], steerId: "b" }, { ...page[4], live: streaming },
    { ...page[5], remoteRequestId: "other", remoteAcceptedAt: now + 6 }, page[6],
  ];
  const rows = mergeInitialHistory(page, live, streaming);
  expect(rows.map(row => [row.seq, row.text])).toEqual(page.map(row => [row.seq, row.text]));
  expect(rows[0].localPrompt).toBe(live[0].localPrompt);
  expect(rows[1]).toMatchObject({ steerId: "a" });
  expect(rows[3]).toMatchObject({ steerId: "b" });
  expect(rows[5].remoteRequestId).toBe("other");
  finishHistoryReplay(id);
  finishHistoryReplay("other");
});
