import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc, type Message, type SessionMeta, type SessionPage } from "@/lib/ipc";
import { sessionKey, useChatStore } from "../store";
import { parseUsage } from "../usage";
import {
  handleEngineEvents,
  settledRuns,
  unregisterRunLifecycle,
  upsertSessionMetaInto,
  type ChatEngineEvent,
  type EngineEventDeps,
} from "./engine-events";
import { drainPending, EMPTY_SESSION, runRouting, untrackRun } from "./stream";

vi.mock("@/lib/ipc", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/lib/ipc")>();
  return {
    ...actual,
    ipc: {
      sendMessage: vi.fn(),
      loadSessionPage: vi.fn(),
      loadRemoteSessionPage: vi.fn(),
      listPlanReviews: vi.fn(async () => []),
      rescanSessions: vi.fn(async () => {}),
      getAppSettings: vi.fn(async () => ({ notificationsEnabled: false })),
    },
  };
});

const { getState, setState, getInitialState } = useChatStore;
const hostTime = Date.UTC(2026, 11, 10, 10);
const deps: EngineEventDeps = {
  get: getState,
  set: setState,
  drainQueue: vi.fn(),
  markUnseenIfBackground: vi.fn(),
  upsertSessionMeta: (meta) => upsertSessionMetaInto(setState, meta),
};

function thread(sessionId: string) {
  return { engine: "codex", sessionId, workspacePath: "D:/shared" };
}

type Thread = ReturnType<typeof thread>;

function key(t: Thread) {
  return sessionKey(t.engine, t.sessionId, t.workspacePath);
}

function meta(t: Thread): SessionMeta {
  return {
    ...t,
    filePath: `${t.workspacePath}/${t.sessionId}.jsonl`,
    fileSize: 400,
    fileMtimeMs: hostTime,
    title: "Existing conversation",
    preview: "",
    messageCount: 2,
    createdAt: hostTime - 120_000,
    updatedAt: hostTime - 60_000,
    pinned: false,
    customTitle: null,
  };
}

function installOpen(...threads: Thread[]) {
  setState({
    active: threads[0],
    activeEngine: threads[0].engine,
    openTabs: threads,
    sessions: threads.map(meta),
    bySession: Object.fromEntries(threads.map((t) => [key(t), { ...EMPTY_SESSION, messages: [] }])),
  });
}

function remoteTurn(t: Thread, runId: string, requestId = runId) {
  return (
    seq: number,
    kind: ChatEngineEvent["kind"],
    data: unknown,
    remotePrompt?: ChatEngineEvent["remotePrompt"],
  ): ChatEngineEvent => ({ ...t, runId, remoteRequestId: requestId, seq, kind, data, remotePrompt });
}

function apply(...events: ChatEngineEvent[]) {
  handleEngineEvents(events, deps);
}

function messages(t: Thread): Message[] {
  return getState().bySession[key(t)]?.messages ?? [];
}

function shown(t: Thread) {
  return messages(t).map((row) => [row.role, row.text]);
}

function historyPage(messages: Message[] = []): SessionPage {
  return { messages, nextBefore: null, subagentHistory: [] };
}

function nativeRow(seq: number, role: string, text: string, time: number, images?: string[]): Message {
  return { seq, role, text, ts: new Date(time).toISOString(), images };
}

function olderRows(): Message[] {
  return [
    nativeRow(1, "user", "Earlier question", hostTime - 20_000),
    nativeRow(2, "assistant", "Earlier answer", hostTime - 10_000),
  ];
}

const oldText = [["user", "Earlier question"], ["assistant", "Earlier answer"]];
const latest = { text: "New question from phone", ts: hostTime };
const done = { usage: null };

function select(t: Thread) {
  return getState().selectSession(t.engine, t.sessionId, t.workspacePath);
}

function startLoading(t: Thread) {
  setState({ sessions: [meta(t)] });
  const page = Promise.withResolvers<SessionPage>();
  vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
  const opening = select(t);
  expect(ipc.loadSessionPage).toHaveBeenCalledOnce();
  return { opening, page };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(hostTime);
  vi.clearAllMocks();
  setState(getInitialState(), true);
  vi.mocked(ipc.sendMessage).mockImplementation(async ({ runId, sessionId }) => ({
    runId: runId!,
    sessionId: sessionId ?? null,
  }));
  vi.mocked(ipc.loadSessionPage).mockResolvedValue(historyPage());
});

afterEach(() => {
  for (const runId of runRouting.keys()) {
    unregisterRunLifecycle(runId);
    untrackRun(runId);
  }
  runRouting.clear();
  for (const key of Object.keys(getState().bySession)) drainPending(key);
  settledRuns.clear();
  vi.clearAllTimers();
  vi.useRealTimers();
  localStorage.clear();
});

it("loads native history on first open after a remote prompt arrived in an unopened session", async () => {
  const t = thread("not-open");
  setState({ sessions: [meta(t)] });
  vi.mocked(ipc.loadSessionPage).mockResolvedValue(historyPage([
    ...olderRows(), nativeRow(3, "user", latest.text, latest.ts + 25),
  ]));
  const event = remoteTurn(t, "unopened-run");
  apply(event(1, "session", t.sessionId, latest));
  await select(t);
  expect(ipc.loadSessionPage).toHaveBeenCalledOnce();
  expect(shown(t)).toEqual([...oldText, ["user", latest.text]]);
});

it("preserves live updates if the older page requested on first open resolves afterward", async () => {
  const t = thread("loading");
  const { opening, page } = startLoading(t);
  const event = remoteTurn(t, "loading-run");
  apply(event(1, "session", t.sessionId, latest), event(2, "delta", "Live reply"));
  vi.advanceTimersByTime(150);
  expect(shown(t)).toEqual([["user", latest.text], ["assistant", "Live reply"]]);
  page.resolve(historyPage(olderRows()));
  await opening;
  apply(event(3, "delta", " continued"), event(4, "done", done));
  expect(shown(t)).toEqual([...oldText, ["user", latest.text], ["assistant", "Live reply continued"]]);
});

it.each([0, 1, 2])("merges two identical prompts when the pending native page contains %i of the turns", async (persisted) => {
  const t = thread(`overlap-${persisted}`);
  const { opening, page } = startLoading(t);
  const body = "Continue";
  const turns = [
    { time: hostTime, answer: "First answer" },
    { time: hostTime + 5_000, answer: "Second answer" },
  ];
  const nativeMessages = olderRows();
  const expected = [...oldText];
  vi.setSystemTime(hostTime + 300_000);
  for (const [i, { time, answer }] of turns.entries()) {
    const event = remoteTurn(t, `${t.sessionId}-${i}`);
    apply(event(1, "session", t.sessionId, { text: body, ts: time }), event(2, "delta", answer), event(3, "done", done));
    expected.push(["user", body], ["assistant", answer]);
    if (i < persisted) {
      nativeMessages.push(
        nativeRow(3 + i * 2, "user", body, time + 25),
        nativeRow(4 + i * 2, "assistant", answer, time + 500),
      );
    }
  }
  page.resolve(historyPage(nativeMessages));
  await opening;
  expect(shown(t)).toEqual(expected);
  const sequences = messages(t).map((row) => row.seq);
  expect(new Set(sequences).size).toBe(sequences.length);
});

it.each([0, 2])("displays a completed native reply once when %i remote frames arrive before the page", async (earlyFrames) => {
  const t = thread(`complete-reply-${earlyFrames}`);
  const { opening, page } = startLoading(t);
  const event = remoteTurn(t, t.sessionId);
  const frames = [
    event(1, "session", t.sessionId, latest),
    event(2, "delta", "Live "),
    event(3, "delta", "reply"),
    event(4, "done", done),
  ];
  apply(...frames.slice(0, earlyFrames));
  vi.advanceTimersByTime(150);
  page.resolve(historyPage([
    ...olderRows(),
    nativeRow(3, "user", latest.text, hostTime + 25),
    nativeRow(4, "assistant", "Live reply", hostTime + 500),
  ]));
  await opening;
  apply(...frames.slice(earlyFrames));
  expect(shown(t)).toEqual([...oldText, ["user", latest.text], ["assistant", "Live reply"]]);
});

it("attributes usage to a remote reply already present in history without duplicating it", async () => {
  const t = thread("remote-snapshot-usage");
  const { opening, page } = startLoading(t);
  page.resolve(historyPage([
    ...olderRows(),
    nativeRow(3, "user", latest.text, hostTime + 25),
    nativeRow(4, "assistant", "Complete reply", hostTime + 500),
  ]));
  await opening;
  const event = remoteTurn(t, t.sessionId);
  apply(
    event(1, "session", t.sessionId, latest),
    event(2, "message", { role: "assistant", text: "Complete reply" }),
    event(3, "done", { usage: { last_token_usage: { input_tokens: 40, output_tokens: 8 } } }),
  );
  expect(shown(t)).toEqual([...oldText, ["user", latest.text], ["assistant", "Complete reply"]]);
  expect(parseUsage(messages(t)[3].usage)).toMatchObject({ input: 40, output: 8 });
  expect(messages(t)[1].usage).toBeUndefined();
});

it.each(["Live ", "Live re"])("continues the native assistant row ending in %j as the remaining deltas arrive", async (prefix) => {
  const t = thread(`partial-reply-${prefix.length}`);
  const { opening, page } = startLoading(t);
  page.resolve(historyPage([
    nativeRow(1, "user", latest.text, hostTime + 25),
    nativeRow(2, "assistant", prefix, hostTime + 50),
  ]));
  await opening;
  const event = remoteTurn(t, t.sessionId);
  apply(event(1, "session", t.sessionId, latest), event(2, "delta", "Live "));
  vi.advanceTimersByTime(150);
  apply(event(3, "delta", "reply"), event(4, "done", done));
  expect(shown(t)).toEqual([["user", latest.text], ["assistant", "Live reply"]]);
});

it("pairs live tool results to their existing native rows when two calls have the same tool name", async () => {
  const t = thread("native-tools");
  const { opening, page } = startLoading(t);
  const call = (path: string) => ({ role: "tool", text: "Read", path, args: { file_path: path } });
  page.resolve(historyPage([
    nativeRow(1, "user", latest.text, hostTime + 25),
    { ...nativeRow(2, "tool", "Read", hostTime + 50), ...call("first.txt") },
    { ...nativeRow(3, "tool", "Read", hostTime + 75), ...call("second.txt") },
  ]));
  await opening;
  const event = remoteTurn(t, t.sessionId);
  const result = (toolCallId: string, text: string) => ({ role: "tool", text: "Read", toolCallId, patch: true, result: text });
  apply(
    event(1, "session", t.sessionId, latest),
    event(2, "message", { ...call("first.txt"), toolCallId: "call-1" }),
    event(3, "message", { ...call("second.txt"), toolCallId: "call-2" }),
    event(4, "message", result("call-2", "second contents")),
    event(5, "message", result("call-1", "first contents")),
    event(6, "done", done),
  );
  expect(messages(t)).toMatchObject([
    { role: "user", text: latest.text },
    { seq: 2, ...call("first.txt"), result: "first contents" },
    { seq: 3, ...call("second.txt"), result: "second contents" },
  ]);
});

it("keeps one copy per request when the native page already contains two identical prompts", async () => {
  const t = thread("loaded-repeated");
  setState({ sessions: [meta(t)] });
  const text = "Continue";
  const firstTime = hostTime - 20_000;
  vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(historyPage([
    nativeRow(1, "user", text, firstTime + 25),
    nativeRow(2, "assistant", "First answer", firstTime + 500),
    nativeRow(3, "user", text, hostTime + 25),
  ]));
  await select(t);
  const first = remoteTurn(t, "loaded-first");
  const second = remoteTurn(t, "loaded-second");
  apply(first(1, "session", t.sessionId, { text, ts: firstTime }), first(2, "done", done));
  const secondPrompt = second(1, "session", t.sessionId, { text, ts: hostTime });
  apply(secondPrompt, secondPrompt, second(2, "delta", "Second answer"), second(3, "done", done));
  expect(shown(t)).toEqual([
    ["user", text], ["assistant", "First answer"], ["user", text], ["assistant", "Second answer"],
  ]);
});

it("keeps distinct image-only prompts with the same timestamp and preserves attachment order", async () => {
  const t = thread("attachments");
  setState({ sessions: [meta(t)] });
  const older = ["D:/shared/first.png"];
  const newer = ["D:/shared/second.png", "D:/shared/third.png"];
  vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(historyPage([nativeRow(1, "user", "", hostTime, older)]));
  await select(t);
  const event = remoteTurn(t, "image-only-turn");
  const prompt = event(1, "session", t.sessionId, { text: "", ts: hostTime, images: newer });
  apply(prompt, prompt, event(2, "done", done));
  expect(messages(t).map(({ role, text, images }) => [role, text, images])).toEqual([
    ["user", "", older], ["user", "", newer],
  ]);
});

it.each([-300_000, 0, 300_000])("keeps a local send and a second remote request with observer clock offset %i ms", async (skew) => {
  const t = thread("repeated-" + skew);
  const body = "Continue";
  const image = "D:/shared/picture.png";
  installOpen(t);
  vi.setSystemTime(hostTime + skew);
  await getState().send(body, [image]);
  expect(ipc.sendMessage).toHaveBeenCalledOnce();
  const firstId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const first = remoteTurn(t, firstId);
  apply(first(1, "delta", "First answer", { text: body, ts: hostTime, images: [image] }), first(2, "done", done));
  expect(messages(t)[0]).toMatchObject({ images: [image], ts: new Date(hostTime + skew).toISOString() });
  vi.setSystemTime(hostTime + skew + 5_000);
  const second = remoteTurn(t, `another-device-${skew}`);
  const remotePrompt = second(1, "session", t.sessionId, { text: body, ts: hostTime + 5_000, images: [image] });
  apply(remotePrompt, remotePrompt, second(2, "delta", "Second answer"), second(3, "done", done));
  expect(shown(t)).toEqual([
    ["user", body], ["assistant", "First answer"], ["user", body], ["assistant", "Second answer"],
  ]);
  expect(messages(t)[2].images).toEqual([image]);
});

it("keeps an independent remote session separate while a local send waits for acknowledgement", async () => {
  const a = thread("local-a");
  const b = thread("remote-b");
  installOpen(a, b);
  const entered = Promise.withResolvers<string>();
  const ack = Promise.withResolvers<Awaited<ReturnType<typeof ipc.sendMessage>>>();
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async (args) => {
    entered.resolve(args.runId!);
    return ack.promise;
  });
  const sending = getState().send("A question", []);
  const aId = await entered.promise;
  const local = remoteTurn(a, aId);
  const remote = remoteTurn(b, "remote-b-run");
  apply(
    remote(1, "session", b.sessionId, { text: "B question", ts: hostTime }),
    local(1, "delta", "A reply", { text: "A question", ts: hostTime }),
    remote(2, "delta", "B reply"),
  );
  ack.resolve({ runId: aId, sessionId: a.sessionId });
  await sending;
  apply(local(2, "done", done), remote(3, "done", done));
  expect(getState().active).toEqual(a);
  expect(shown(a)).toEqual([["user", "A question"], ["assistant", "A reply"]]);
  expect(shown(b)).toEqual([["user", "B question"], ["assistant", "B reply"]]);
});

it("separates two remote requests handled by the same parked run", () => {
  const t = { ...thread("parked-session"), engine: "claude" };
  installOpen(t);
  const first = remoteTurn(t, "parked-run");
  const second = remoteTurn(t, "parked-run", "parked-followup");
  const prompt = { text: "Continue", ts: hostTime };
  apply(first(1, "session", t.sessionId, prompt), first(2, "delta", "First answer"), first(3, "done", done));
  const nextPrompt = second(4, "turn_resumed", null, { ...prompt, ts: hostTime + 500 });
  apply(nextPrompt, nextPrompt, second(5, "delta", "Second answer"), second(6, "done", done));
  expect(shown(t)).toEqual([
    ["user", prompt.text], ["assistant", "First answer"], ["user", prompt.text], ["assistant", "Second answer"],
  ]);
  expect(getState().bySession[key(t)]?.streaming).toBe(false);
});

it("preserves an observed delta prefix preceding the first native session id", () => {
  const t = thread("late-id");
  const event = remoteTurn(t, "late-session-run");
  apply({ ...event(1, "delta", "prefix "), sessionId: null });
  apply(event(2, "session", t.sessionId, latest), event(3, "delta", "suffix"), event(4, "done", done));
  expect(shown(t)).toEqual([["user", latest.text], ["assistant", "prefix suffix"]]);
});

it("settles an observed turn when both the reply and done precede the first native session id", () => {
  const t = thread("done-before-id");
  const event = remoteTurn(t, "done-before-id-run");
  apply({ ...event(1, "delta", "Completed reply"), sessionId: null });
  apply({ ...event(2, "done", done), sessionId: null });
  apply(event(3, "session", t.sessionId, latest));
  expect(shown(t)).toEqual([["user", latest.text], ["assistant", "Completed reply"]]);
  expect(getState().bySession[key(t)]?.streaming).toBe(false);
  expect(getState().streamingByKey[key(t)]).toBeFalsy();
});

it.each([-300_000, 300_000])("merges the sender's in-flight history read with its host echo at clock offset %i ms", async (skew) => {
  const t = thread(`sender-reading-${skew}`);
  vi.setSystemTime(hostTime + skew);
  const { opening, page } = startLoading(t);
  await getState().send(latest.text, []);
  expect(shown(t)).toEqual([["user", latest.text]]);
  expect(messages(t)[0].ts).toBe(new Date(hostTime + skew).toISOString());
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const event = remoteTurn(t, runId);
  apply(event(1, "delta", "Reply from host", latest), event(2, "done", done));
  page.resolve(historyPage([
    ...olderRows(),
    nativeRow(3, "user", latest.text, hostTime + 25),
    nativeRow(4, "assistant", "Reply from host", hostTime + 500),
  ]));
  await opening;
  expect(shown(t)).toEqual([...oldText, ["user", latest.text], ["assistant", "Reply from host"]]);
});

it.each(["same", "reversed"] as const)("matches a sender's pasted images to native references in %s order", async (order) => {
  const t = thread(`sender-pasted-${order}`);
  const { opening, page } = startLoading(t);
  const images = [
    { digest: "a".repeat(64), uuid: "5eaf7edf-c369-48ff-b577-696c70010f01", ext: "png" },
    { digest: "b".repeat(64), uuid: "35578396-f23b-4679-a3e8-4e09501986c0", ext: "jpg" },
  ];
  const paths = images.map(({ digest, uuid, ext }) => `D:\\test-app\\pasted-images\\paste-${digest}-${uuid}.${ext}`);
  const refs = images.map(({ digest, ext }) => `ccgui-image:${digest}.${ext}`);
  const nativeImages = order === "same" ? refs : [...refs].reverse();
  await getState().send("", paths);
  expect(messages(t)).toMatchObject([{ role: "user", text: "", images: paths }]);
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const event = remoteTurn(t, runId);
  apply(event(1, "session", t.sessionId, { text: "", ts: hostTime, images: paths }), event(2, "done", done));
  page.resolve(historyPage([nativeRow(1, "user", "", hostTime, nativeImages)]));
  await opening;
  const aliases = new Map(paths.map((path, index) => [path, refs[index]]));
  const visible = messages(t).map((row) => row.images?.map((image) => aliases.get(image) ?? image));
  expect(visible).toEqual(order === "same" ? [refs] : [nativeImages, refs]);
});

it("keeps a fully loaded parked run settled when its old turn_resumed event is replayed", async () => {
  const t = { ...thread("parked-history"), engine: "claude" };
  const { opening, page } = startLoading(t);
  page.resolve(historyPage([
    nativeRow(1, "user", "First", hostTime + 25),
    nativeRow(2, "assistant", "First reply", hostTime + 250),
    nativeRow(3, "user", "Next", hostTime + 525),
    nativeRow(4, "assistant", "Next reply", hostTime + 750),
  ]));
  await opening;
  const original = remoteTurn(t, "parked-replay-run");
  const followup = remoteTurn(t, "parked-replay-run", "parked-replay-followup");
  const resume = followup(4, "turn_resumed", null, { text: "Next", ts: hostTime + 500 });
  apply(
    original(1, "session", t.sessionId, { text: "First", ts: hostTime }),
    original(2, "delta", "First reply"), original(3, "done", done),
    resume, followup(5, "delta", "Next reply"), followup(6, "done", done),
  );
  expect(getState().bySession[key(t)]?.streaming).toBe(false);
  apply(resume);
  expect(shown(t)).toEqual([
    ["user", "First"], ["assistant", "First reply"], ["user", "Next"], ["assistant", "Next reply"],
  ]);
  expect(getState().bySession[key(t)]?.streaming).toBe(false);
  expect(getState().streamingByKey[key(t)]).toBeFalsy();
});

it.each([["delta", "assistant"], ["thinking", "thinking"]] as const)(
  "continues a partial %s when joining an open remote transcript in the middle of an emoji",
  async (kind, role) => {
    const t = thread(`midstream-remote-${kind}`);
    const remotePath = `/work/history/${t.sessionId}.jsonl`;
    setState({ sessions: [{ ...meta(t), remote: true, remotePath }] });
    const earlierThinking: Message[] = kind === "delta"
      ? [nativeRow(2, "thinking", "Checked the requirements.", hostTime + 100)]
      : [];
    const initial = "Progress 👩";
    vi.mocked(ipc.loadRemoteSessionPage).mockResolvedValueOnce(historyPage([
      nativeRow(1, "user", latest.text, hostTime + 25),
      ...earlierThinking,
      nativeRow(2 + earlierThinking.length, role, initial, hostTime + 250),
    ]));
    await select(t);
    expect(ipc.loadRemoteSessionPage).toHaveBeenCalledOnce();
    const event = remoteTurn(t, t.sessionId);
    apply({ ...event(20, kind, "👩", latest), ts: hostTime + 240 });
    vi.advanceTimersByTime(150);
    apply(event(21, kind, "\u200d💻"), event(22, kind, " complete."), event(23, "done", done));
    expect(shown(t)).toEqual([
      ["user", latest.text], ...earlierThinking.map((row) => [row.role, row.text]), [role, "Progress 👩‍💻 complete."],
    ]);
  },
);

it("moves only the active remote exchange when the engine changes its session ID", () => {
  const original = thread("old-thread");
  const updated = thread("confirmed-thread");
  installOpen(original);
  setState({ bySession: { [key(original)]: { ...EMPTY_SESSION, messages: olderRows() } } });
  const start = remoteTurn(original, "reassigned");
  const next = remoteTurn(updated, "reassigned");
  apply(start(1, "launch", {}, latest), start(2, "delta", "First "), next(3, "session", updated.sessionId));
  expect(shown(original)).toEqual(oldText);
  expect(getState().bySession[key(original)].streaming).toBe(false);
  expect(getState().streamingByKey[key(original)]).toBeUndefined();
  expect(getState().streamingByKey[key(updated)]).toBe(true);
  expect(runRouting.get("reassigned")).toBe(key(updated));
  apply(next(4, "delta", "answer"), next(5, "done", done));
  expect(shown(updated)).toEqual([["user", latest.text], ["assistant", "First answer"]]);
  expect(getState().bySession[key(updated)].streaming).toBe(false);
  expect(runRouting.has("reassigned")).toBe(false);
});

it("keeps the newest four unopened sessions after their remote turns settle", async () => {
  const threads = Array.from({ length: 6 }, (_, index) => thread(`background-${index}`));
  for (const conversation of threads) {
    const event = remoteTurn(conversation, conversation.sessionId);
    apply(event(1, "session", conversation.sessionId, latest), event(2, "delta", "Answer"), event(3, "done", done));
  }
  await Promise.resolve();
  expect(threads.filter(item => getState().bySession[key(item)])).toEqual(threads.slice(-4));
});

it("releases an oversized unopened remote exchange after completion", async () => {
  const conversation = thread("oversized-background");
  const event = remoteTurn(conversation, conversation.sessionId);
  apply(event(1, "launch", {}, latest), event(2, "message", { role: "tool", text: "Read", result: "x".repeat(8_000_001) }));
  await Promise.resolve();
  expect(getState().bySession[key(conversation)]?.streaming).toBe(true);
  apply(event(3, "done", done));
  await Promise.resolve();
  expect(Boolean(getState().bySession[key(conversation)])).toBe(false);
});

it("uses host timestamps for a whole reply delivered in a single batch", () => {
  const conversation = thread("elapsed-batch");
  const event = remoteTurn(conversation, conversation.sessionId);
  vi.setSystemTime(hostTime + 300_000);
  apply(event(1, "launch", {}, latest), event(2, "delta", "Answer"),
    { ...event(3, "done", done), ts: hostTime + 2000, remoteTurnStartedAt: hostTime });
  expect(messages(conversation).at(-1)?.durationMs).toBe(2000);
});

it.each([-300_000, 300_000])("measures observed duration on one clock at offset %i", offset => {
  const conversation = thread(`elapsed-${offset}`);
  const event = remoteTurn(conversation, conversation.sessionId);
  vi.setSystemTime(hostTime + offset);
  apply(event(1, "launch", {}, latest), event(2, "delta", "Answer"));
  vi.advanceTimersByTime(2000);
  apply(event(3, "done", done));
  expect(messages(conversation).at(-1)?.durationMs).toBe(2000);
});

it("ignores completion from the previous request on a resumed Claude process", () => {
  const conversation = { ...thread("claude-continued"), engine: "claude" };
  const first = remoteTurn(conversation, "reused-claude", "old-request");
  const second = remoteTurn(conversation, "reused-claude", "next-request");
  const completion = first(3, "done", done);
  apply(first(1, "session", conversation.sessionId, latest), first(2, "delta", "First"), completion,
    second(4, "turn_resumed", null, { text: "Continue", ts: hostTime + 1000 }),
    completion, first(5, "done", done), { ...completion, remoteRequestId: undefined });
  expect(getState().bySession[key(conversation)].streaming).toBe(true);
  apply(second(6, "delta", "Second"), second(7, "done", done));
  expect(shown(conversation)).toEqual([["user", latest.text], ["assistant", "First"], ["user", "Continue"], ["assistant", "Second"]]);
  expect(getState().bySession[key(conversation)].streaming).toBe(false);
});

it("matches a local reply to the history returned before the first output event", async () => {
  const conversation = thread("desktop-history-first");
  const { opening, page } = startLoading(conversation);
  await getState().send(latest.text, []);
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const event = remoteTurn(conversation, runId);
  apply(event(1, "launch", {}, latest));
  page.resolve(historyPage([nativeRow(1, "user", latest.text, hostTime + 25), nativeRow(2, "assistant", "Answer", hostTime + 500)]));
  await opening;
  apply({ ...event(2, "delta", "Answer"), remoteRequestId: undefined }, { ...event(3, "done", done), remoteRequestId: undefined });
  expect(shown(conversation)).toEqual([["user", latest.text], ["assistant", "Answer"]]);
});

it("keeps identical prompts from distinct requests when native timestamps are numeric millisecond strings", async () => {
  const conversation = thread("numeric-milliseconds");
  const { opening, page } = startLoading(conversation);
  const first = remoteTurn(conversation, "numeric-first");
  const second = remoteTurn(conversation, "numeric-second");
  apply(first(1, "session", conversation.sessionId, latest), first(2, "delta", "First answer"), first(3, "done", done));
  const repeated = second(1, "session", conversation.sessionId, { text: latest.text, ts: hostTime + 5_000 });
  apply(repeated, repeated, second(2, "delta", "Second answer"), second(3, "done", done));
  page.resolve(historyPage([
    { seq: 1, role: "user", text: latest.text, ts: String(hostTime + 25) },
    { seq: 2, role: "assistant", text: "First answer", ts: String(hostTime + 500) },
  ]));
  await opening;
  expect(shown(conversation)).toEqual([
    ["user", latest.text], ["assistant", "First answer"], ["user", latest.text], ["assistant", "Second answer"],
  ]);
});

it("shows the latest 100 messages of 51 live turns and restores all 102 in order when loading earlier history", async () => {
  const conversation = thread("paged-live-turns");
  const { opening, page } = startLoading(conversation);
  const rows: Message[] = [];
  const expected: string[][] = [];
  for (let turn = 1; turn <= 51; turn++) {
    const time = hostTime + turn * 1_000;
    const text = `Question ${turn}`;
    const answer = `Answer ${turn}`;
    const event = remoteTurn(conversation, `paged-run-${turn}`);
    apply(event(1, "session", conversation.sessionId, { text, ts: time }), event(2, "delta", answer), event(3, "done", done));
    rows.push(nativeRow(turn * 2 - 1, "user", text, time + 25), nativeRow(turn * 2, "assistant", answer, time + 500));
    expected.push(["user", text], ["assistant", answer]);
  }
  page.resolve({ ...historyPage(rows.slice(2)), nextBefore: 3 });
  await opening;
  expect(shown(conversation)).toEqual(expected.slice(2));
  vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce(historyPage(rows.slice(0, 2)));
  await getState().loadEarlier(key(conversation));
  expect(ipc.loadSessionPage).toHaveBeenLastCalledWith(conversation.engine, conversation.sessionId, 100, 3);
  expect(shown(conversation)).toEqual(expected);
  expect(getState().bySession[key(conversation)].nextBefore).toBeNull();
});

it.each(["live", "history"] as const)(
  "keeps a live-only tool between the prompt and reply without duplicates when %s arrives first",
  async (order) => {
    const conversation = thread(`missing-tool-${order}`);
    const { opening, page } = startLoading(conversation);
    const history = historyPage([
      nativeRow(1, "user", latest.text, hostTime + 25),
      nativeRow(2, "assistant", "File checked", hostTime + 500),
    ]);
    const event = remoteTurn(conversation, conversation.sessionId);
    const call = { role: "tool", text: "Read", path: "file.txt", toolCallId: "read-file" };
    if (order === "history") {
      page.resolve(history);
      await opening;
    }
    apply(
      event(1, "session", conversation.sessionId, latest),
      event(2, "message", call),
      event(3, "message", { ...call, patch: true, result: "File contents" }),
      event(4, "delta", "File checked"),
      event(5, "done", done),
    );
    if (order === "live") {
      page.resolve(history);
      await opening;
    }
    expect(messages(conversation)).toMatchObject([
      { role: "user", text: latest.text },
      { ...call, result: "File contents" },
      { role: "assistant", text: "File checked" },
    ]);
  },
);
