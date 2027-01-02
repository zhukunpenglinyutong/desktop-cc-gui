import { engineDeps, resetStore, WS } from "../chat-store-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc, type Message } from "@/lib/ipc";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { sessionKey, useChatStore } from "../store";
import { handleEngineEvents, type ChatEngineEvent } from "./engine-events";
import { EMPTY_SESSION, runRouting } from "./stream";

const { getState, setState } = useChatStore;
const done = { usage: null };

function thread(sessionId: string) {
  return { engine: "codex", sessionId, workspacePath: WS };
}
type Thread = ReturnType<typeof thread>;

function key(tab: Thread) {
  return sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
}

function open(...tabs: Thread[]) {
  setState({
    active: tabs[0], activeEngine: "codex", openTabs: tabs,
    bySession: Object.fromEntries(tabs.map(tab => [key(tab), {
      ...EMPTY_SESSION, historyLoaded: true,
      messages: [{ seq: 1, role: "assistant", text: tab.sessionId + " history", ts: null }],
    }])),
  });
}

function remote(tab: Thread, runId: string) {
  return (seq: number, kind: ChatEngineEvent["kind"], data: unknown, prompt?: string): ChatEngineEvent => ({
    ...tab, runId, remoteRequestId: runId, seq, kind, data,
    ...(prompt && { remotePrompt: { text: prompt, ts: Date.now() } }),
  });
}

function deliver(...events: ChatEngineEvent[]) {
  handleEngineEvents(events, engineDeps());
}

function shown(tab: Thread) {
  return getState().bySession[key(tab)].messages.map((row: Message) => [row.role, row.text]);
}

beforeEach(() => {
  vi.useFakeTimers();
  resetStore();
});

afterEach(() => {
  vi.runOnlyPendingTimers();
  vi.useRealTimers();
  resetStore();
});

it.each(["batch", "separate"] as const)("keeps overlapping answers with their own prompts in %s delivery", delivery => {
  const tab = thread("overlap-" + delivery);
  open(tab);
  const a = remote(tab, "a-" + delivery);
  const b = remote(tab, "b-" + delivery);
  const first = a(1, "launch", {}, "A");
  const second = b(1, "launch", {}, "B");
  if (delivery === "batch") {
    deliver(first, second, a(2, "delta", "A1"), b(2, "delta", "B1"), a(3, "delta", "A2"));
  } else {
    deliver(first, a(2, "delta", "A1"));
    vi.advanceTimersByTime(150);
    deliver(second, b(2, "delta", "B1"));
    vi.advanceTimersByTime(150);
    deliver(a(3, "delta", "A2"));
  }
  const finishA = a(4, "done", done);
  deliver(finishA, finishA);
  expect.soft(getState().bySession[key(tab)].streaming).toBe(true);
  expect.soft(getState().streamingByKey[key(tab)]).toBe(true);
  expect(runRouting.has(first.runId)).toBe(false);
  expect(runRouting.get(second.runId)).toBe(key(tab));
  deliver(b(3, "delta", "B2"), b(4, "done", done));
  expect(shown(tab)).toEqual([
    ["assistant", tab.sessionId + " history"],
    ["user", "A"], ["assistant", "A1A2"],
    ["user", "B"], ["assistant", "B1B2"],
  ]);
  expect(getState().bySession[key(tab)].streaming).toBe(false);
  expect(getState().streamingByKey[key(tab)]).toBeFalsy();
  expect(runRouting.has(second.runId)).toBe(false);
});

it.each(["distinct", "identical"] as const)(
  "answers the selected question after an earlier turn inserts rows (%s prompts)",
  async variant => {
    const tab = thread("questions-" + variant);
    open(tab);
    vi.mocked(ipc.answerQuestion).mockClear();
    const a = remote(tab, "first-" + variant);
    const b = remote(tab, "second-" + variant);
    const title = (id: string) => variant === "identical" ? "Proceed?" : "Proceed with " + id + "?";
    const question = (id: string) => ({
      requestId: id,
      input: { questions: [{ question: title(id), options: [{ label: "yes" }, { label: "no" }] }] },
    });
    deliver(a(1, "launch", {}, "A"), b(1, "launch", {}, "B"), b(2, "question", question("qB")));
    deliver(a(2, "delta", "a1"), a(3, "question", question("qA")));
    const card = (id: string) => getState().bySession[key(tab)].messages.find(row => row.question?.requestId === id)!;
    const selected = card("qB");
    const answers = { [title("qB")]: "yes" };
    await getState().respondToQuestion(key(tab), selected.actionSeq ?? selected.seq, answers);
    expect(vi.mocked(ipc.answerQuestion).mock.calls).toEqual([["second-" + variant, "qB", answers]]);
    expect(card("qB").question?.status).toBe("answered");
    expect(card("qA").question?.status).toBe("pending");
    const remaining = card("qA");
    await getState().respondToQuestion(key(tab), remaining.actionSeq ?? remaining.seq, null);
    expect(ipc.answerQuestion).toHaveBeenLastCalledWith("first-" + variant, "qA", null);
    expect(ipc.answerQuestion).toHaveBeenCalledTimes(2);
    deliver(b(3, "done", done), a(4, "done", done));
    expect(getState().bySession[key(tab)].streaming).toBe(false);
    expect(runRouting.size).toBe(0);
  },
);

it.each(["projected", "native", "successor"] as const)(
  "moves a completed turn after a late session correction while retaining other history (%s)", mode => {
    const original = thread("old-" + mode);
    const corrected = thread("confirmed-" + mode);
    open(original, corrected);
    const runId = "reassigned-" + mode;
    const initial = remote(original, runId);
    const terminal = initial(3, "done", done);
    deliver(initial(1, "launch", {}, "question"), initial(2, "delta", "answer"), terminal);
    expect(runRouting.has(runId)).toBe(false);
    const successor = remote(original, "new-" + mode);
    if (mode === "successor") {
      deliver(successor(1, "launch", {}, "next question"), successor(2, "delta", "next "));
    }
    const update = remote(corrected, runId)(4, "session", corrected.sessionId);
    // The host can release the remote request metadata at done.
    if (mode === "native") delete update.remoteRequestId;
    deliver(update, update, terminal);
    expect.soft(shown(corrected)).toEqual([
      ["assistant", corrected.sessionId + " history"], ["user", "question"], ["assistant", "answer"],
    ]);
    expect(getState().bySession[key(corrected)].streaming).toBe(false);
    expect(getState().streamingByKey[key(corrected)]).toBeFalsy();
    expect(runRouting.has(runId)).toBe(false);
    if (mode === "successor") {
      expect(getState().bySession[key(original)].streaming).toBe(true);
      expect(getState().streamingByKey[key(original)]).toBe(true);
      deliver(successor(3, "delta", "answer"), successor(4, "done", done));
    }
    expect(shown(original)).toEqual([
      ["assistant", original.sessionId + " history"],
      ...(mode === "successor" ? [["user", "next question"], ["assistant", "next answer"]] : []),
    ]);
    expect(getState().bySession[key(original)].streaming).toBe(false);
    expect(getState().streamingByKey[key(original)]).toBeFalsy();
  },
);

it("bounds unopened transcripts when an error is the first event and keeps open history", async () => {
  const visible = thread("visible");
  open(visible);
  const tabs = Array.from({ length: 6 }, (_, index) => thread("first-error-" + index));
  for (const tab of tabs) {
    const error = remote(tab, "run-" + tab.sessionId)(1, "error", "failed", tab.sessionId);
    deliver(error, error);
  }
  await Promise.resolve();
  expect(tabs.filter(tab => getState().bySession[key(tab)])).toEqual(tabs.slice(-4));
  for (const tab of tabs.slice(-4)) {
    expect(getState().bySession[key(tab)]).toMatchObject({
      streaming: false, error: "failed", messages: [{ role: "user", text: tab.sessionId, remoteFailed: true }],
    });
    expect(getState().streamingByKey[key(tab)]).toBeFalsy();
  }
  expect(shown(visible)).toEqual([["assistant", "visible history"]]);
});

it.each(["done", "error"] as const)("preserves sibling tools and waits for the last reply after a newer %s", outcome => {
  const tab = thread("reverse-" + outcome);
  open(tab);
  const a = remote(tab, "earlier-" + outcome);
  const b = remote(tab, "later-" + outcome);
  const call = (name: string) => ({ role: "tool", text: "Read", path: name, toolCallId: "shared-id" });
  const deps = { ...engineDeps(), drainQueue: vi.fn() };
  handleEngineEvents([
    a(1, "launch", {}, "A"), a(2, "message", call("a.txt")),
    b(1, "launch", {}, "B"), b(2, "message", call("b.txt")),
    b(3, "message", { ...call("b.txt"), patch: true, result: "B result" }),
    a(3, "message", { ...call("a.txt"), patch: true, result: "A result" }),
    a(4, "delta", "first "), b(4, "delta", "second"), b(5, outcome, outcome === "error" ? "failed" : done),
  ], deps);
  expect(deps.drainQueue).not.toHaveBeenCalled();
  expect(getState().streamingByKey[key(tab)]).toBe(true);
  handleEngineEvents([a(5, "delta", "answer"), a(6, "done", done)], deps);
  expect(deps.drainQueue).toHaveBeenCalledTimes(1);
  const rows = getState().bySession[key(tab)].messages;
  expect(rows.filter(row => row.role === "tool").map(row => [row.path, row.result])).toEqual([
    ["a.txt", "A result"], ["b.txt", "B result"],
  ]);
  expect(rows.filter(row => row.role === "assistant").map(row => row.text)).toEqual([
    tab.sessionId + " history", "first answer", "second",
  ]);
  expect(rows.every((row, i) => !row.live && (!i || row.seq > rows[i - 1].seq))).toBe(true);
  expect(getState().streamingByKey[key(tab)]).toBeFalsy();
});

it("tracks each overlapping reply's own model and reasoning effort", () => {
  const tab = thread("overlapping-models");
  open(tab);
  const a = remote(tab, "model-first");
  const b = remote(tab, "model-second");
  const selectionA = { model: "model-a", effort: "high" };
  const selectionB = { model: "model-b", effort: "medium" };
  deliver(a(1, "launch", selectionA, "A"), b(1, "launch", selectionB, "B"));
  deliver(b(2, "delta", "Answer B"), a(2, "delta", "Answer A"));
  deliver(a(3, "done", done), b(3, "done", done));
  const replies = getState().bySession[key(tab)].messages.filter(row => row.role === "assistant").slice(1);
  expect(replies).toMatchObject([
    { text: "Answer A", ...selectionA },
    { text: "Answer B", ...selectionB },
  ]);
  expect(runRouting.size).toBe(0);
});

it("isolates a phone turn arriving while the desktop is waiting for a plugin", async () => {
  const tab = thread("desktop-preparing");
  open(tab);
  const entered = Promise.withResolvers<void>();
  const ready = Promise.withResolvers<void>();
  const dispose = registerTurnHooks("test.remote-overlap", {
    beforeTurn: () => {
      entered.resolve();
      return ready.promise;
    },
  });
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async input => ({ runId: input.runId!, sessionId: tab.sessionId }));
  const sending = getState().send("desktop", []);
  try {
    await entered.promise;
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    const phone = remote(tab, "during-preparation");
    deliver(phone(1, "launch", {}, "phone"), phone(2, "delta", "p1"));
    ready.resolve();
    await sending;
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    const request = vi.mocked(ipc.sendMessage).mock.calls[0][0];
    expect(request).toMatchObject({ prompt: "desktop", workspacePath: WS, sessionId: tab.sessionId });
    const runId = request.runId!;
    deliver(
      { ...tab, runId, seq: 1, kind: "delta", data: "d1" },
      phone(3, "delta", "p2"), phone(4, "done", done),
    );
    expect.soft(getState().streamingByKey[key(tab)]).toBe(true);
    expect.soft(runRouting.get(runId)).toBe(key(tab));
    deliver(
      { ...tab, runId, seq: 2, kind: "delta", data: "d2" },
      { ...tab, runId, seq: 3, kind: "done", data: done },
    );
    expect(shown(tab)).toEqual([
      ["assistant", tab.sessionId + " history"],
      ["user", "desktop"], ["assistant", "d1d2"],
      ["user", "phone"], ["assistant", "p1p2"],
    ]);
    expect(getState().streamingByKey[key(tab)]).toBeFalsy();
    expect(runRouting.size).toBe(0);
  } finally {
    ready.resolve();
    dispose();
    await sending;
  }
});

it.each([true, false])("keeps desktop and phone messages separate (desktop finishes first: %s)", async desktopFirst => {
  const tab = thread("desktop-phone-" + desktopFirst);
  open(tab);
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async input => ({ runId: input.runId!, sessionId: tab.sessionId }));
  await getState().send("desktop", []);
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const phone = remote(tab, "phone-" + desktopFirst);
  const desktop = (seq: number, kind: ChatEngineEvent["kind"], data: unknown) =>
    ({ ...tab, seq, kind, runId, data });
  deliver(desktop(1, "delta", "d1"), phone(1, "launch", {}, "phone"), phone(2, "delta", "p1"));
  if (desktopFirst) {
    deliver(desktop(2, "delta", "d2"), desktop(3, "done", done));
    expect.soft(getState().streamingByKey[key(tab)]).toBe(true);
    deliver(phone(3, "delta", "p2"), phone(4, "done", done));
  } else {
    deliver(phone(3, "delta", "p2"), phone(4, "done", done));
    expect.soft(getState().streamingByKey[key(tab)]).toBe(true);
    deliver(desktop(2, "delta", "d2"), desktop(3, "done", done));
  }
  expect(shown(tab)).toEqual([
    ["assistant", tab.sessionId + " history"],
    ["user", "desktop"], ["assistant", "d1d2"],
    ["user", "phone"], ["assistant", "p1p2"],
  ]);
  expect(getState().streamingByKey[key(tab)]).toBeFalsy();
});

it.each(["first", "last"] as const)("moves the %s active request without interrupting its sibling", target => {
  const source = thread("source-" + target);
  const destination = thread("destination-" + target);
  open(source, destination);
  const a = remote(source, "move-a-" + target);
  const b = remote(source, "move-b-" + target);
  const changed = remote(destination, "move-" + (target === "first" ? "a-" : "b-") + target);
  const keep = target === "first" ? b : a;
  const movedText = target === "first" ? "A" : "B";
  const keptText = target === "first" ? "B" : "A";
  deliver(a(1, "launch", {}, "A"), a(2, "delta", "A1"), b(1, "launch", {}, "B"), b(2, "delta", "B1"));
  deliver(changed(3, "session", destination.sessionId));
  expect.soft(getState().streamingByKey[key(source)]).toBe(true);
  expect.soft(getState().streamingByKey[key(destination)]).toBe(true);
  deliver(changed(4, "delta", "2"), changed(5, "done", done));
  expect.soft(getState().streamingByKey[key(source)]).toBe(true);
  expect.soft(getState().streamingByKey[key(destination)]).toBeFalsy();
  deliver(keep(3, "delta", "3"), keep(4, "done", done));
  expect(shown(source)).toEqual([
    ["assistant", source.sessionId + " history"], ["user", keptText], ["assistant", keptText + "13"],
  ]);
  expect(shown(destination)).toEqual([
    ["assistant", destination.sessionId + " history"], ["user", movedText], ["assistant", movedText + "12"],
  ]);
  expect(runRouting.size).toBe(0);
});

it.each(["projected", "native"] as const)("moves a live reply into a busy conversation (%s)", mode => {
  const source = thread("from-" + mode);
  const destination = thread("to-" + mode);
  open(source, destination);
  const a = remote(source, "initial-" + mode);
  const b = remote(destination, "existing-" + mode);
  const c = remote(destination, "initial-" + mode);
  const correction = c(3, "session", destination.sessionId);
  if (mode === "native") delete correction.remoteRequestId;
  deliver(a(1, "launch", {}, "A"), a(2, "delta", "A1"), b(1, "launch", {}, "B"), b(2, "delta", "B1"));
  deliver(correction, c(4, "delta", "2"), b(3, "delta", "2"), c(5, "done", done));
  expect(getState().streamingByKey[key(source)]).toBeFalsy();
  expect(getState().streamingByKey[key(destination)]).toBe(true);
  deliver(b(4, "delta", "3"), b(5, "done", done));
  expect(shown(source)).toEqual([["assistant", source.sessionId + " history"]]);
  expect(shown(destination)).toEqual([
    ["assistant", destination.sessionId + " history"], ["user", "B"], ["assistant", "B123"],
    ["user", "A"], ["assistant", "A12"],
  ]);
  expect(getState().streamingByKey[key(destination)]).toBeFalsy();
  expect(runRouting.size).toBe(0);
});

it.each([true, false])("keeps supplemental input before its tools and reply (desktop first: %s)", async desktopFirst => {
  const tab = thread("supplement-" + desktopFirst);
  open(tab);
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async input => ({ runId: input.runId!, sessionId: tab.sessionId }));
  await getState().send("first", []);
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const addition = { seq: 3, role: "user", text: "addition", ts: null, steerId: "more" };
  const session = getState().bySession[key(tab)];
  const messages = [...session.messages, addition].map(row => ({ ...row, seq: row.seq + 10 }));
  setState({ bySession: { [key(tab)]: { ...session, messages } } });
  const phone = remote(tab, "overlap-" + desktopFirst);
  const call = { role: "tool", text: "Read", path: "first.txt", toolCallId: "first-call" };
  deliver(phone(1, "launch", {}, "phone"), { ...tab, runId, seq: 1, kind: "message", data: call });
  const finishDesktop = () => deliver(
    { ...tab, runId, seq: 2, kind: "message", data: { ...call, patch: true, result: "contents" } },
    { ...tab, runId, seq: 3, kind: "delta", data: "local answer" },
    { ...tab, runId, seq: 4, kind: "done", data: done },
  );
  const finishPhone = () => deliver(phone(2, "delta", "remote answer"), phone(3, "done", done));
  for (const finish of desktopFirst ? [finishDesktop, finishPhone] : [finishPhone, finishDesktop]) finish();
  expect(shown(tab).slice(1)).toEqual([
    ["user", "first"], ["user", "addition"], ["tool", "Read"], ["assistant", "local answer"],
    ["user", "phone"], ["assistant", "remote answer"],
  ]);
  expect(getState().bySession[key(tab)].messages[3].result).toBe("contents");
});
