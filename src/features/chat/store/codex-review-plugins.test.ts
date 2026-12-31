import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { collectBeforeTurnContributions, registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { ipc } from "@/lib/ipc";
import { notifyQuestion, notifyTurnComplete } from "@/lib/notifications";
import { useChatStore, sessionKey } from "../store";
import {
  handleEngineEvents,
  registerPendingRunLifecycle,
  settledRuns,
  unregisterRunLifecycle,
  type ChatEngineEvent,
} from "./engine-events";
import { drainPending, EMPTY_SESSION, routeRun, runRouting, untrackRun } from "./stream";

vi.mock("@/lib/notifications", () => ({
  notifyTurnComplete: vi.fn(), notifyTurnError: vi.fn(), notifyInterrupted: vi.fn(),
  notifyPermissionRequest: vi.fn(), notifyQuestion: vi.fn(), notifyPlanReview: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({
  AGENT_STATUS_ROLE: "__agent_status__",
  ipc: { recordAcceptedInternalFrames: vi.fn(async () => {}), rescanSessions: vi.fn(async () => {}) },
}));

const runId = "live-codex-review";
const sessionId = "assistant-and-tools";
const workspace = { id: "w", path: "/tmp/codex-review" };
const key = sessionKey("codex", sessionId, workspace.path);
const captured = vi.fn();
let dispose: () => void;
let seq = 0;

beforeEach(async () => {
  vi.useFakeTimers();
  vi.clearAllMocks();
  seq = 0;
  dispose = registerTurnHooks("test.codex-review", {
    beforeTurn: () => ({ internalMessageCapture: { channel: "facts", nonce: "boundary", maxBytes: 1024 } }),
    onInternalMessage: captured,
  });
  const turn = { runId, turnId: "t", engine: "codex", sessionId, workspace };
  const contributions = await collectBeforeTurnContributions({ ...turn, occurredAt: new Date().toISOString() });
  registerPendingRunLifecycle(runId, { ...turn, captures: contributions.internalMessageCaptures })(sessionId);
  routeRun(runId, key);
  useChatStore.setState({
    bySession: { [key]: { ...EMPTY_SESSION, streaming: true } },
    streamingByKey: { [key]: true },
    openTabs: [{ engine: turn.engine, sessionId, workspacePath: workspace.path }],
  });
});

afterEach(() => {
  dispose();
  unregisterRunLifecycle(runId);
  untrackRun(runId);
  runRouting.delete(runId);
  settledRuns.delete(runId);
  drainPending(key);
  vi.runOnlyPendingTimers();
  vi.useRealTimers();
});

type Event = Pick<ChatEngineEvent, "kind" | "data" | "assistantItemId" | "assistantPhase">;
const done: Event = { kind: "done", data: { usage: null } };
const delta = (data: string, assistantItemId = "answer"): Event =>
  ({ kind: "delta", assistantItemId, assistantPhase: "final_answer", data });
const spawn = (patch: boolean): Event => ({
  kind: "message",
  data: {
    role: "tool", text: "spawn_agent", toolCallId: "agent", patch,
    result: { status: patch ? "completed" : "running" },
  },
});
const search: Event = { kind: "message", data: { role: "tool", text: "Search", toolCallId: "search" } };
const first = '<CCGUI_INTERNAL_boundary>{"ok":';
const last = "true}</CCGUI_INTERNAL_boundary>";

const primaryEvent = (event: Event): ChatEngineEvent =>
  ({ ...event, runId, engine: "codex", sessionId, seq: ++seq });

function sendBatch(events: ChatEngineEvent[]) {
  handleEngineEvents(events, {
    set: useChatStore.setState, get: useChatStore.getState,
    drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
  });
  return useChatStore.getState().bySession[key].messages;
}

function send(...events: Event[]) {
  return sendBatch(events.map(primaryEvent));
}

const agent = { role: "tool", text: "spawn_agent", toolCallId: "subagent-agent-1" };
const agentArgs = { tasks: [{ id: "agent-1", description: "alpha", agent: "gpt-6-luna" }] };
const nativeSpawn: Event = { kind: "message", data: { ...agent, args: agentArgs } };
const progress = (status: "running" | "completed") =>
  ({ details: { progress: [{ index: 0, id: "agent-1", status }] } });
const nativePatch = (status: "running" | "completed"): Event =>
  ({ kind: "message", data: { ...agent, patch: true, result: progress(status) } });
const invalidLast = "not-json}</CCGUI_INTERNAL_boundary>";

function expectCapture(accepted: boolean) {
  if (accepted) {
    expect(captured).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      runId, turnId: "t", sessionId, engine: "codex", workspace,
      channel: "facts", nonce: "boundary", payload: { ok: true },
    }));
    expect(ipc.recordAcceptedInternalFrames).toHaveBeenCalledExactlyOnceWith("codex", sessionId, [first + last], workspace.path);
  } else {
    expect(captured).not.toHaveBeenCalled();
    expect(ipc.recordAcceptedInternalFrames).not.toHaveBeenCalled();
  }
}

const nativeBatches = ["one batch", "separate batches", "other session first", "other session last"] as const;
it.each(nativeBatches.flatMap(batch => [true, false].map(accepted => ({ batch, accepted }))))(
  "preserves a split assistant frame across native spawn_agent updates ($batch, accepted=$accepted)",
  async ({ batch, accepted }) => {
    const start = delta("前文" + first);
    const end = delta((accepted ? last : invalidLast) + "后文");
    const expected = accepted ? "前文后文" : "前文" + first + invalidLast + "后文";
    const completed = nativePatch("completed");
    const otherRun = "other-codex-review";
    const otherSession = "other-assistant-and-tools";
    const otherKey = sessionKey("codex", otherSession, workspace.path);
    const mixed = batch === "other session first" || batch === "other session last";
    let otherSeq = 0;
    const otherEvent = (event: Event): ChatEngineEvent =>
      ({ ...event, runId: otherRun, engine: "codex", sessionId: otherSession, seq: ++otherSeq });
    try {
      if (batch === "one batch") {
        send(nativeSpawn, nativePatch("running"), start, completed, end, done);
      } else {
        expect(send(nativeSpawn, nativePatch("running"))).toMatchObject([
          { ...agent, args: agentArgs, result: progress("running") },
        ]);
        send(start);
        if (mixed) {
          routeRun(otherRun, otherKey);
          useChatStore.setState(state => ({
            bySession: { ...state.bySession, [otherKey]: { ...EMPTY_SESSION, streaming: true } },
            streamingByKey: { ...state.streamingByKey, [otherKey]: true },
            openTabs: [...state.openTabs, { engine: "codex", sessionId: otherSession, workspacePath: workspace.path }],
          }));
          // Both sessions use the same native call ID and assistant item ID.
          const other = [nativeSpawn, nativePatch("running")].map(otherEvent);
          const patch = primaryEvent(completed);
          sendBatch(batch === "other session first" ? [...other, patch] : [patch, ...other]);
          expect(useChatStore.getState().bySession[otherKey].messages).toMatchObject([
            { ...agent, args: agentArgs, result: progress("running") },
          ]);
        } else {
          send(completed);
        }
        send(end, done);
      }
      if (mixed) {
        sendBatch([nativePatch("completed"), delta("另一会话的答复"), done].map(otherEvent));
        expect(useChatStore.getState().bySession[otherKey].messages).toMatchObject([
          { ...agent, args: agentArgs, result: progress("completed") },
          { role: "assistant", assistantItemKey: JSON.stringify([otherRun, "answer"]), text: "另一会话的答复" },
        ]);
        expect(notifyTurnComplete).toHaveBeenCalledWith(otherKey, "另一会话的答复", false);
      }
      await Promise.resolve();
      expectCapture(accepted);
      expect(useChatStore.getState().bySession[key].messages).toMatchObject([
        { ...agent, args: agentArgs, result: progress("completed") },
        { role: "assistant", assistantItemKey: JSON.stringify([runId, "answer"]), assistantPhase: "final_answer", text: expected },
      ]);
      expect(notifyTurnComplete).toHaveBeenCalledTimes(mixed ? 2 : 1);
      expect(notifyTurnComplete).toHaveBeenCalledWith(key, expected, false);
    } finally {
      if (mixed) {
        untrackRun(otherRun);
        runRouting.delete(otherRun);
        settledRuns.delete(otherRun);
        drainPending(otherKey);
      }
    }
  },
);

it.each(["patch first", "new first"])("keeps both literal frame fragments across a new tool in the same session (%s)", async order => {
  send(nativeSpawn, nativePatch("running"), delta("前文" + first));
  const completed = nativePatch("completed");
  const mixed = order === "patch first" ? [completed, search] : [search, completed];
  const rows = send(...mixed, delta(last + "后文"), done);
  await Promise.resolve();

  expectCapture(false);
  expect(rows).toMatchObject([
    { ...agent, args: agentArgs, result: progress("completed") },
    { role: "assistant", text: "前文" + first },
    { role: "tool", text: "Search", toolCallId: "search" },
    { role: "assistant", text: last + "后文" },
  ]);
  expect(notifyTurnComplete).toHaveBeenCalledExactlyOnceWith(key, last + "后文", false);
});

it.each([true, false])("captures across an existing tool's state change (patch=%s)", async patch => {
  send(spawn(false), delta("前文" + first));
  if (patch) send(spawn(true));
  const messages = send(delta(last + "后文"), done);
  await Promise.resolve();

  expect(captured).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ payload: { ok: true } }));
  expect(ipc.recordAcceptedInternalFrames).toHaveBeenCalledExactlyOnceWith("codex", sessionId, [first + last], workspace.path);
  expect(messages).toMatchObject([
    { role: "tool", toolCallId: "agent", result: { status: patch ? "completed" : "running" } },
    { role: "assistant", text: "前文后文" },
  ]);
  expect(notifyTurnComplete).toHaveBeenCalledWith(key, "前文后文", false);
});

it.each(["patch first", "new first"])("preserves a real tool boundary in a mixed batch (%s)", order => {
  const batch = order === "patch first" ? [spawn(true), search] : [search, spawn(true)];
  const messages = send(spawn(false), delta("小于号是 <"), ...batch, delta("完成"), done);

  expect(messages).toMatchObject([
    { role: "tool", toolCallId: "agent", result: { status: "completed" } },
    { role: "assistant", text: "小于号是 <" },
    { role: "tool", toolCallId: "search" },
    { role: "assistant", text: "完成" },
  ]);
  expect(captured).not.toHaveBeenCalled();
});

it("keeps the last character before a question card in both chat and notification text", () => {
  const messages = send(delta("小于号是 <"), {
    kind: "question",
    data: { requestId: "ask", input: { questions: [{ question: "继续吗？", options: [{ label: "是" }] }] } },
  }, done);

  expect(messages).toMatchObject([{ role: "assistant", text: "小于号是 <" }, { role: "question" }]);
  expect(notifyTurnComplete).toHaveBeenCalledWith(key, "小于号是 <", expect.any(Boolean));
  expect(captured).not.toHaveBeenCalled();
});

it("continues a pending capture across a replay of an existing question card", async () => {
  const question: Event = {
    kind: "question",
    data: { requestId: "ask", input: { questions: [{ question: "继续吗？", options: [{ label: "是" }] }] } },
  };
  send(question, delta("前文" + first));
  send(question);
  const messages = send(delta(last + "后文"), done);
  await Promise.resolve();

  expect(notifyQuestion).toHaveBeenCalledExactlyOnceWith(key, "继续吗？");
  expect(captured).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ payload: { ok: true } }));
  expect(ipc.recordAcceptedInternalFrames).toHaveBeenCalledExactlyOnceWith("codex", sessionId, [first + last], workspace.path);
  expect(messages).toMatchObject([
    { role: "question", question: { requestId: "ask" } },
    { role: "assistant", text: "前文后文", assistantItemKey: JSON.stringify([runId, "answer"]) },
  ]);
  expect(notifyTurnComplete).toHaveBeenCalledWith(key, "前文后文", expect.any(Boolean));
});

it("keeps a lone opening angle bracket ahead of subsequent thinking", () => {
  const messages = send(delta("<"), { kind: "thinking", data: "思考" }, done);
  expect(messages).toMatchObject([{ role: "assistant", text: "<" }, { role: "thinking", text: "思考" }]);
  expect(captured).not.toHaveBeenCalled();
});

it("captures a single valid frame across two non-streaming assistant items", async () => {
  const snapshot = (assistantItemId: string, text: string): Event => ({
    kind: "message", assistantItemId, data: { role: "assistant", text },
  });
  const messages = send(snapshot("first", "前文" + first), snapshot("last", last + "后文"), done);
  await Promise.resolve();

  expect(captured).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ payload: { ok: true } }));
  expect(messages.map(m => [m.role, m.text])).toEqual([["assistant", "前文"], ["assistant", "后文"]]);
  expect(notifyTurnComplete).toHaveBeenCalledWith(key, "后文", false);
});

it("retains a source on its original item when all its text belongs to an accepted frame", async () => {
  const memoryCitation = {
    entries: [{ path: "MEMORY.md", lineStart: 3, lineEnd: 7, note: "来源" }], threadIds: [],
  };
  const messages = send(
    delta(first, "first"),
    { kind: "assistant_phase", data: { itemId: "first", phase: "final_answer", memoryCitation } },
    delta(last + "结论", "last"),
    done,
  );
  await Promise.resolve();

  expect(captured).toHaveBeenCalledTimes(1);
  expect(messages).toMatchObject([
    { role: "assistant", text: "", assistantItemKey: JSON.stringify([runId, "first"]), memoryCitation },
    { role: "assistant", text: "结论", assistantItemKey: JSON.stringify([runId, "last"]) },
  ]);
  expect(messages[1].memoryCitation).toBeUndefined();
  expect(notifyTurnComplete).toHaveBeenCalledWith(key, "结论", false);
});

it("returns a rejected non-streaming frame to its two original items in order", async () => {
  const prefix = "前文" + first;
  const suffix = "not-json}</CCGUI_INTERNAL_boundary>后文";
  const messages = send(
    { kind: "message", assistantItemId: "start", data: { role: "assistant", text: prefix } },
    { kind: "message", assistantItemId: "end", data: { role: "assistant", text: suffix } },
    done,
  );
  await Promise.resolve();

  expect(captured).not.toHaveBeenCalled();
  expect(ipc.recordAcceptedInternalFrames).not.toHaveBeenCalled();
  expect(messages).toMatchObject([
    { role: "assistant", text: prefix, assistantItemKey: JSON.stringify([runId, "start"]) },
    { role: "assistant", text: suffix, assistantItemKey: JSON.stringify([runId, "end"]) },
  ]);
});

it.each([true, false])("keeps three snapshots in order with a source on the middle item (accepted=%s)", async accepted => {
  const middle = accepted ? "true" : "not-json";
  const closing = "}</CCGUI_INTERNAL_boundary>";
  const memoryCitation = {
    entries: [{ path: "MEMORY.md", lineStart: 9, lineEnd: 11, note: "中段" }], threadIds: [],
  };
  send({
    kind: "message", assistantItemId: "start", assistantPhase: "commentary",
    data: { role: "assistant", text: "前文" + first },
  });
  send({
    kind: "message", assistantItemId: "middle", assistantPhase: "partial_answer",
    data: { role: "assistant", text: middle, memoryCitation },
  });
  const messages = send({
    kind: "message", assistantItemId: "end", assistantPhase: "final_answer",
    data: { role: "assistant", text: closing + "后文" },
  }, done);
  await Promise.resolve();

  if (accepted) {
    expect(captured).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ payload: { ok: true } }));
    expect(ipc.recordAcceptedInternalFrames).toHaveBeenCalledExactlyOnceWith("codex", sessionId, [first + last], workspace.path);
  } else {
    expect(captured).not.toHaveBeenCalled();
    expect(ipc.recordAcceptedInternalFrames).not.toHaveBeenCalled();
  }
  const finalText = accepted ? "后文" : closing + "后文";
  expect(messages).toMatchObject([
    {
      role: "assistant", text: accepted ? "前文" : "前文" + first,
      assistantItemKey: JSON.stringify([runId, "start"]), assistantPhase: "commentary",
    },
    {
      role: "assistant", text: accepted ? "" : middle,
      assistantItemKey: JSON.stringify([runId, "middle"]), assistantPhase: "partial_answer",
    },
    {
      role: "assistant", text: finalText,
      assistantItemKey: JSON.stringify([runId, "end"]), assistantPhase: "final_answer",
    },
  ]);
  expect(messages.map(m => m.memoryCitation)).toEqual([undefined, memoryCitation, undefined]);
  expect(notifyTurnComplete).toHaveBeenCalledWith(key, finalText, false);
});

it("keeps an assistant item intact while a pre-existing plan draft grows", async () => {
  const plan = (text: string): Event => ({ kind: "plan_draft", data: { planId: "draft", text } });
  send(plan("检查"), delta("前文" + first));
  send(plan("工具"));
  const messages = send(delta(last + "后文"), done);
  await Promise.resolve();
  expect(captured).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ payload: { ok: true } }));
  expect(messages).toMatchObject([
    { planReview: { planId: "draft", content: "检查工具" } },
    { role: "assistant", text: "前文后文", assistantItemKey: JSON.stringify([runId, "answer"]) },
  ]);
  expect(notifyTurnComplete).toHaveBeenCalledWith(key, "前文后文", false);
});

it("returns a rejected frame to three separate snapshots without item IDs", () => {
  const snapshot = (text: string): Event => ({ kind: "message", data: { role: "assistant", text } });
  const rows = ["前文" + first, "not-json", "}</CCGUI_INTERNAL_boundary>后文"];
  const messages = send(...rows.map(snapshot), done);
  expect(messages.map(row => row.text)).toEqual(rows);
  expect(captured).not.toHaveBeenCalled();
});

it.each([true, false])("preserves a late citation on a buffered delta between items (accepted=%s)", async accepted => {
  const memoryCitation = {
    entries: [{ path: "MEMORY.md", lineStart: 15, lineEnd: 17, note: "检查" }], threadIds: [],
  };
  const mid = accepted ? "true" : "invalid";
  const tail = "}</CCGUI_INTERNAL_boundary>后文";
  send(delta("前文" + first, "one"), delta(mid, "two"));
  send({ kind: "assistant_phase", data: { itemId: "two", phase: "commentary", memoryCitation } });
  const rows = send(delta(tail, "three"), done);
  await Promise.resolve();
  expect(captured).toHaveBeenCalledTimes(accepted ? 1 : 0);
  expect(rows.map(m => [m.text, m.assistantPhase, m.memoryCitation])).toEqual([
    [accepted ? "前文" : "前文" + first, "final_answer", undefined],
    [accepted ? "" : mid, "commentary", memoryCitation],
    [accepted ? "后文" : tail, "final_answer", undefined],
  ]);
});
