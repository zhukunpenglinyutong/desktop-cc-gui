import { engineDeps, resetStore, WS } from "../chat-store-test-fixture";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ipc, type Message } from "@/lib/ipc";
import { sessionKey, useChatStore } from "../store";
import { handleEngineEvents, type ChatEngineEvent } from "./engine-events";
import { EMPTY_SESSION, runRouting } from "./stream";

const { getState: get, setState: set } = useChatStore;
const grantScope = vi.fn<typeof ipc.grantScope>();
const grantRoot = vi.mocked(ipc.grantRoot);
const answer = vi.mocked(ipc.answerQuestion);
const requestId = "shared-request";
const pathA = "/outside/a/report.txt";
const pathB = "/outside/b/report.txt";
const action = (row: Message) => row.actionSeq ?? row.seq;

beforeEach(() => {
  vi.useFakeTimers();
  resetStore();
  Object.assign(ipc, { grantScope });
  grantScope.mockReset();
  grantRoot.mockReset().mockResolvedValue(undefined);
  answer.mockReset().mockResolvedValue(undefined);
});

afterEach(() => {
  vi.runOnlyPendingTimers();
  vi.useRealTimers();
  resetStore();
});

function overlapping(name: string) {
  const tab = { engine: "codex", sessionId: name, workspacePath: WS };
  const key = sessionKey(tab.engine, tab.sessionId, WS);
  set({
    active: tab, activeEngine: tab.engine, openTabs: [tab],
    bySession: { [key]: { ...EMPTY_SESSION, historyLoaded: true, messages: [
      { seq: 1, role: "assistant", text: "history", ts: null },
    ] } },
  });
  const rows = () => get().bySession[key].messages;
  const runA = name + "-first";
  const runB = name + "-second";
  const deliver = (...events: ChatEngineEvent[]) => handleEngineEvents(events, engineDeps());
  const frame = (runId: string, seq: number, kind: ChatEngineEvent["kind"], data: unknown): ChatEngineEvent => ({
    ...tab, runId, remoteRequestId: runId, seq, kind, data,
    ...(kind === "launch" && { remotePrompt: { text: runId, ts: Date.now() } }),
  });
  deliver(frame(runA, 1, "launch", {}), frame(runB, 1, "launch", {}));
  // The second turn's card is already visible when the first turn inserts
  // both its reply and its own card above it.
  function showSecond(kind: "permission_denied" | "question", data: unknown) {
    deliver(frame(runB, 2, kind, data));
    return rows().at(-1)!;
  }
  function insertFirst(kind: "permission_denied" | "question", data: unknown) {
    deliver(frame(runA, 2, "delta", "first reply"), frame(runA, 3, kind, data));
  }
  function settle(runId: string, decision?: "allow" | "deny") {
    deliver(frame(runId, 4, "question_settled", { requestId, decision }));
  }
  function finish() {
    deliver(frame(runB, 5, "done", { usage: null }), frame(runA, 5, "done", { usage: null }));
    expect(get().bySession[key].streaming).toBe(false);
    expect(runRouting.size).toBe(0);
  }
  return {
    key, runA, runB, showSecond, insertFirst, settle, finish,
    grant: (path: string) => rows().find(row => row.role === "grant" && row.path === path)!,
    question: (runId: string) => rows().find(row => row.question?.runId === runId)!,
  };
}

const denial = (path: string) => ({ tool: "Read", path, toolUseId: "same-call", message: "Permission denied" });
const question = { requestId, input: { questions: [{ question: "Continue?", options: [{ label: "Yes" }] }] } };
const permission = (toolName: "commandExecution" | "permissions") => ({
  requestId, permission: { toolName, input: { reason: "review" } },
});

it.each(["first", "second"] as const)("keeps grant previews with their original paths when %s resolves last", async last => {
  const a = Promise.withResolvers<string>();
  const b = Promise.withResolvers<string>();
  grantScope.mockImplementation(path => path === pathA ? a.promise : b.promise);
  const { showSecond, insertFirst, grant, finish } = overlapping("scope-" + last);
  const selected = showSecond("permission_denied", denial(pathB));
  insertFirst("permission_denied", denial(pathA));
  expect(grantScope.mock.calls).toEqual([[pathB], [pathA]]);
  expect(grant(pathB).seq).toBeGreaterThan(selected.seq);
  const resolveA = () => a.resolve("/outside/a");
  const resolveB = () => b.resolve("/outside/b");
  (last === "first" ? resolveB : resolveA)();
  await Promise.resolve();
  expect.soft(grant(last === "first" ? pathA : pathB).grant?.dir).toBeUndefined();
  (last === "first" ? resolveA : resolveB)();
  await Promise.all([a.promise, b.promise]);
  expect.soft(grant(pathA).grant).toMatchObject({ status: "pending", dir: "/outside/a" });
  expect.soft(grant(pathB).grant).toMatchObject({ status: "pending", dir: "/outside/b" });
  expect(grantRoot).not.toHaveBeenCalled();
  finish();
});

it.each(["before", "after"] as const)("grants only the selected directory when rows move %s the click", async timing => {
  grantScope.mockResolvedValue("/outside");
  const approved = Promise.withResolvers<void>();
  grantRoot.mockReturnValueOnce(approved.promise);
  const { key, showSecond, insertFirst, grant, finish } = overlapping("grant-" + timing);
  const selected = showSecond("permission_denied", denial(pathB));
  if (timing === "before") insertFirst("permission_denied", denial(pathA));
  const sending = get().respondToGrant(key, action(selected), true);
  if (timing === "after") insertFirst("permission_denied", denial(pathA));
  approved.resolve();
  await sending;
  expect.soft(grantRoot).toHaveBeenCalledExactlyOnceWith(pathB);
  expect.soft(grant(pathB).grant?.status).toBe("granted");
  expect.soft(grant(pathA).grant?.status).toBe("pending");
  await get().respondToGrant(key, action(grant(pathA)), false);
  expect.soft(grant(pathA).grant?.status).toBe("declined");
  expect.soft(grant(pathB).grant?.status).toBe("granted");
  expect(grantRoot).toHaveBeenCalledTimes(1);
  finish();
});

it.each(["question", "tool"] as const)("answers the selected question when an earlier %s reuses its request id", async kind => {
  const { key, runA, runB, showSecond, insertFirst, question: card, settle, finish } = overlapping("question-" + kind);
  const selected = showSecond("question", question);
  insertFirst("question", kind === "tool" ? permission("commandExecution") : question);
  expect(card(runB).seq).toBeGreaterThan(selected.seq);
  const answers = { "Continue?": "Yes" };
  await get().respondToQuestion(key, action(selected), answers);
  expect.soft(answer.mock.calls).toEqual([[runB, requestId, answers]]);
  expect.soft(card(runB).question).toMatchObject({ status: "answered", answers });
  expect.soft(card(runA).question?.status).toBe("pending");
  if (kind === "tool") {
    await get().respondToToolPermission(key, runA, requestId, false);
    settle(runA, "deny");
  } else {
    await get().respondToQuestion(key, action(card(runA)), null);
  }
  expect.soft(answer.mock.calls).toEqual([[runB, requestId, answers], [runA, requestId, null]]);
  expect.soft(card(runA).question?.status).toBe("dismissed");
  expect.soft(card(runB).question?.status).toBe("answered");
  finish();
});

it("routes overlapping tool permissions by run and waits for the host's own settlement", async () => {
  const { key, runA, runB, showSecond, insertFirst, question: card, settle, finish } = overlapping("permissions");
  const selected = showSecond("question", permission("permissions"));
  insertFirst("question", permission("commandExecution"));
  expect(card(runB).seq).toBeGreaterThan(selected.seq);
  await get().respondToToolPermission(key, runB, requestId, true);
  expect(answer).toHaveBeenCalledExactlyOnceWith(runB, requestId, { decision: "allow" });
  expect(card(runB).question?.status).toBe("pending");
  await get().respondToToolPermission(key, runA, requestId, false);
  expect(answer).toHaveBeenLastCalledWith(runA, requestId, null);
  settle(runA, "deny");
  expect(card(runA).question?.status).toBe("dismissed");
  expect(card(runB).question).toMatchObject({ status: "pending", permission: { scope: "turn" } });
  settle(runB, "allow");
  expect(card(runB).question).toMatchObject({ status: "answered", permission: { scope: "turn" } });
  expect(card(runA).question?.status).toBe("dismissed");
  await get().respondToToolPermission(key, runB, requestId, false);
  expect(answer).toHaveBeenCalledTimes(2);
  finish();
});
