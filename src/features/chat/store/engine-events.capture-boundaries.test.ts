import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { collectBeforeTurnContributions, registerTurnHooks } from "@/features/plugins/runtime/hooks";
import { notifyTurnComplete } from "@/lib/notifications";
import { useChatStore, sessionKey } from "../store";
import {
  handleEngineEvents,
  registerPendingRunLifecycle,
  settleOrphanedRuns,
  settledRuns,
  unregisterRunLifecycle,
  type ChatEngineEvent,
} from "./engine-events";
import { drainPending, EMPTY_SESSION, routeRun, runRouting, untrackRun } from "./stream";

vi.mock("@/lib/notifications", () => ({
  notifyTurnComplete: vi.fn(),
  notifyTurnError: vi.fn(),
  notifyInterrupted: vi.fn(),
  notifyPermissionRequest: vi.fn(),
  notifyQuestion: vi.fn(),
  notifyPlanReview: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({
  AGENT_STATUS_ROLE: "__agent_status__",
  ipc: {
    recordAcceptedInternalFrames: vi.fn(async () => {}),
    interruptSession: vi.fn(async () => true),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    rescanSessions: vi.fn(async () => {}),
  },
}));

const runId = "codex-frame-boundary";
const sessionId = "capture-session";
const workspace = { id: "capture-workspace", path: "/tmp/capture-workspace" };
const key = sessionKey("codex", sessionId, workspace.path);
const captured = vi.fn();
let dispose: () => void;

beforeEach(async () => {
  vi.useFakeTimers();
  captured.mockClear();
  vi.mocked(notifyTurnComplete).mockClear();
  dispose = registerTurnHooks("test.capture-boundaries", {
    beforeTurn: () => ({
      internalMessageCapture: { channel: "facts", nonce: "boundary", maxBytes: 1024 },
    }),
    onInternalMessage: captured,
  });
  const turn = { runId, turnId: "turn-1", engine: "codex", sessionId, workspace };
  const result = await collectBeforeTurnContributions({ ...turn, occurredAt: new Date().toISOString() });
  const settleLaunch = registerPendingRunLifecycle(runId, { ...turn, captures: result.internalMessageCaptures });
  settleLaunch(sessionId);
  routeRun(runId, key);
  useChatStore.setState({
    bySession: { [key]: { ...EMPTY_SESSION, streaming: true } },
    streamingByKey: { [key]: true },
    openTabs: [{ engine: "codex", sessionId, workspacePath: workspace.path }],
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

type TurnEvent = Omit<ChatEngineEvent, "runId" | "engine" | "sessionId" | "seq">;
const done: TurnEvent = { kind: "done", data: { usage: null } };

function send(...events: TurnEvent[]) {
  handleEngineEvents(events.map((event, i) => ({
    ...event, runId, engine: "codex", sessionId, seq: i + 1,
  })), {
    set: useChatStore.setState,
    get: useChatStore.getState,
    drainQueue: vi.fn(),
    markUnseenIfBackground: vi.fn(),
    upsertSessionMeta: vi.fn(),
  });
  return useChatStore.getState().bySession[key].messages;
}

function expectedItem(itemId: string, assistantPhase: string, text: string) {
  return { role: "assistant", text, assistantItemKey: JSON.stringify([runId, itemId]), assistantPhase };
}

const firstSource = { entries: [{ path: "MEMORY.md", lineStart: 2, lineEnd: 4, note: "第一处" }], threadIds: [] };
const secondSource = { entries: [{ path: "MEMORY.md", lineStart: 6, lineEnd: 8, note: "第二处" }], threadIds: [] };

it.each([done, { kind: "error", data: "engine failed" }] as const)(
  "keeps the final less-than sign on the same assistant item after $kind",
  (terminal) => {
    const messages = send(
      { kind: "delta", assistantItemId: "answer", data: "小于号是 <" },
      { kind: "assistant_phase", data: { itemId: "answer", phase: "final_answer" } },
      terminal,
    );

    expect(messages).toMatchObject([expectedItem("answer", "final_answer", "小于号是 <")]);
    expect(captured).not.toHaveBeenCalled();
  },
);

it.each(["session", "run"])("restores unresolved capture text before stopping by %s", async (target) => {
  send(
    { kind: "delta", assistantItemId: "answer", data: "小于号是 <" },
    { kind: "assistant_phase", data: { itemId: "answer", phase: "final_answer" } },
  );
  const state = useChatStore.getState();
  if (target === "run") await state.interrupt(null, runId);
  else await state.interrupt(state.openTabs[0]);
  const session = useChatStore.getState().bySession[key];
  expect(session.streaming).toBe(false);
  expect(session.messages).toMatchObject([expectedItem("answer", "final_answer", "小于号是 <")]);
  expect(captured).not.toHaveBeenCalled();
});

it("returns an incomplete tag to its commentary before a tool and final answer", () => {
  const messages = send(
    { kind: "delta", assistantItemId: "step", assistantPhase: "commentary", data: "比较 <" },
    { kind: "message", data: { role: "tool", text: "Read", toolCallId: "read" } },
    { kind: "delta", assistantItemId: "answer", assistantPhase: "final_answer", data: "完成" },
    done,
  );
  expect(messages).toMatchObject([
    expectedItem("step", "commentary", "比较 <"),
    { role: "tool", text: "Read" },
    expectedItem("answer", "final_answer", "完成"),
  ]);
  expect(captured).not.toHaveBeenCalled();
});

it("uses the complete answer for notifications when a tool follows a buffered suffix", () => {
  const messages = send(
    { kind: "delta", assistantItemId: "answer", assistantPhase: "final_answer", data: "小于号是 <" },
    { kind: "message", data: { role: "tool", text: "Read", toolCallId: "read" } },
    done,
  );
  expect(messages).toMatchObject([
    expectedItem("answer", "final_answer", "小于号是 <"),
    { role: "tool", text: "Read" },
  ]);
  expect(notifyTurnComplete).toHaveBeenCalledWith(key, "小于号是 <", false);
});

it("retains the pending less-than sign with its item when an orphaned run is settled", () => {
  send(
    { kind: "delta", assistantItemId: "answer", data: "小于号是 <" },
    { kind: "assistant_phase", data: { itemId: "answer", phase: "final_answer" } },
  );
  vi.advanceTimersByTime(200);
  settleOrphanedRuns(useChatStore.setState, [[runId, key]]);
  vi.runOnlyPendingTimers();

  const session = useChatStore.getState().bySession[key];
  expect(session.streaming).toBe(false);
  expect(session.messages).toMatchObject([expectedItem("answer", "final_answer", "小于号是 <")]);
  expect(captured).not.toHaveBeenCalled();
});

it("retains a late phase and citation when the only text is a buffered less-than sign", () => {
  const messages = send(
    { kind: "delta", assistantItemId: "answer", data: "<" },
    { kind: "assistant_phase", data: { itemId: "answer", phase: "final_answer", memoryCitation: firstSource } },
    done,
  );

  expect(messages).toMatchObject([expectedItem("answer", "final_answer", "<")]);
  expect(messages.map((message) => message.memoryCitation)).toEqual([firstSource]);
  expect(captured).not.toHaveBeenCalled();
});

it("attaches each citation only to the last visible fragment after interleaved text is released", () => {
  const pendingTag = "<CCGUI_INTERNAL_boundary>{";
  const messages = send(
    { kind: "delta", assistantItemId: "first", data: "甲" },
    { kind: "delta", assistantItemId: "second", data: "乙" },
    { kind: "delta", assistantItemId: "first", data: pendingTag },
    { kind: "delta", assistantItemId: "second", data: "尚未闭合" },
    { kind: "assistant_phase", data: { itemId: "first", phase: "partial_answer", memoryCitation: firstSource } },
    { kind: "assistant_phase", data: { itemId: "second", phase: "final_answer", memoryCitation: secondSource } },
    done,
  );

  expect(messages).toMatchObject([
    expectedItem("first", "partial_answer", "甲"),
    expectedItem("second", "final_answer", "乙"),
    expectedItem("first", "partial_answer", pendingTag),
    expectedItem("second", "final_answer", "尚未闭合"),
  ]);
  expect(messages.map((message) => message.memoryCitation)).toEqual([undefined, undefined, firstSource, secondSource]);
  expect(captured).not.toHaveBeenCalled();
});

it("keeps later commentary and final answers distinct after a cross-item capture", async () => {
  const messages = send(
    { kind: "delta", assistantItemId: "start", data: '<CCGUI_INTERNAL_boundary>{"ok":' },
    { kind: "delta", assistantItemId: "end", data: "true}</CCGUI_INTERNAL_boundary>" },
    { kind: "delta", assistantItemId: "step", data: "步骤" },
    { kind: "assistant_phase", data: { itemId: "step", phase: "commentary" } },
    { kind: "delta", assistantItemId: "answer", assistantPhase: "final_answer", data: "结论" },
    done,
  );
  await Promise.resolve();

  expect(captured).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ payload: { ok: true } }));
  expect(messages).toMatchObject([
    expectedItem("step", "commentary", "步骤"),
    expectedItem("answer", "final_answer", "结论"),
  ]);
});

it("keeps visible text on either side of a captured frame with its originating item", async () => {
  const messages = send(
    { kind: "delta", assistantItemId: "start", assistantPhase: "commentary", data: '前文<CCGUI_INTERNAL_boundary>{"ok":' },
    { kind: "delta", assistantItemId: "end", assistantPhase: "partial_answer", data: "true}</CCGUI_INTERNAL_boundary>后文" },
    { kind: "delta", assistantItemId: "end", assistantPhase: "partial_answer", data: "续写" },
    done,
  );
  await Promise.resolve();

  expect(captured).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ payload: { ok: true } }));
  expect(messages).toMatchObject([
    expectedItem("start", "commentary", "前文"),
    expectedItem("end", "partial_answer", "后文续写"),
  ]);
});
