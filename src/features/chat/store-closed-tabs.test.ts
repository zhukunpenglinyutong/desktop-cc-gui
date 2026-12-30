import { WS, resetStore } from "./chat-store-test-fixture";
import { clearSelectedBot, freezeSelectedBotBlock, getSelectedBot, selectSelectedBot } from "@/features/bots/selected-bot";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type PlanReview, type SessionPage } from "@/lib/ipc";
import { useChatStore } from "./store";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION, runRouting, untrackRun } from "./store/stream";
import { listenEngineEvents } from "@/lib/events";
import { settledRuns } from "./store/engine-events";

describe("closing a CodeBuddy tab", () => {
  it("releases only the closed session's CLI process", () => {
    resetStore();
    const closing = { engine: "codebuddy", sessionId: "closing", workspacePath: WS };
    const remaining = { engine: "codebuddy", sessionId: "remaining", workspacePath: WS };
    useChatStore.setState({ active: remaining, openTabs: [closing, remaining] });

    useChatStore.getState().closeTab(closing.engine, closing.sessionId, WS);

    expect(ipc.closeIdleCodeBuddy).toHaveBeenCalledExactlyOnceWith("closing");
    expect(ipc.interruptSession).not.toHaveBeenCalled();
    expect(useChatStore.getState().openTabs).toEqual([remaining]);
  });
});

describe("assistant selection during send preparation", () => {
  const tab = { engine: "omp", sessionId: "preset-thread", workspacePath: WS };
  const key = sessionKey(tab.engine, tab.sessionId, WS);
  const assistant = (id: string) => ({ id, name: id, source: "builtIn" as const, avatar: { type: "emoji" as const, value: "🤖" } });

  beforeEach(() => {
    resetStore();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReset();
    useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: { ...EMPTY_SESSION } } });
  });

  it.each(["resolve", "reject", "reselect A"])("does not accept a send after assistant A changes to B (%s)", async (outcome) => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const accepted = vi.fn();
    const sending = useChatStore.getState().send("prepared for A", [], { onAccepted: accepted });
    selectSelectedBot(WS, tab.sessionId, assistant("B"));
    if (outcome === "reselect A") selectSelectedBot(WS, tab.sessionId, assistant("A"));
    freezeSelectedBotBlock(WS, tab.sessionId, "current selection instructions");
    const current = getSelectedBot(WS, tab.sessionId);
    try {
      if (outcome === "reject") pending.reject(new Error("preset disabled"));
      else pending.resolve({ id: "A", name: "A", icon: null, prompt: "outdated A instructions", promptHash: "a" });
      await sending;
      expect(getSelectedBot(WS, tab.sessionId)).toBe(current);
      expect(current).toMatchObject({ id: outcome === "reselect A" ? "A" : "B", block: "current selection instructions" });
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(accepted).not.toHaveBeenCalled();
      expect(useChatStore.getState().bySession[key]).toMatchObject({ messages: [], streaming: false, error: null });
    } finally { clearSelectedBot(WS, tab.sessionId); }
  });

  it.each(["reopen", "replace"])("cancels a direct store send on draft %s during preset resolution", async (change) => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const chat = useChatStore.getState();
    chat.setDraft(key, "original");
    const accepted = vi.fn();
    const sending = chat.send("original", ["original.png"], { onAccepted: accepted });
    try {
      if (change === "reopen") {
        chat.closeTab(tab.engine, tab.sessionId, WS);
        chat.focusTab(tab.engine, tab.sessionId, WS);
      } else {
        chat.setDraft(key, "new");
        chat.setDraft(key, "original");
      }
      pending.resolve({ id: "A", name: "A", icon: null, prompt: "old instructions", promptHash: "a" });
      expect(await sending).toBe(false);
      expect(accepted).not.toHaveBeenCalled();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(getSelectedBot(WS, tab.sessionId)?.block).toBeUndefined();
    } finally {
      clearSelectedBot(WS, tab.sessionId);
    }
  });

  it("keeps the existing bare-send fallback when the unchanged preset is unavailable", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const sending = useChatStore.getState().send("bare prompt", []);
    try {
      pending.reject(new Error("preset disabled"));
      await sending;
      expect(getSelectedBot(WS, tab.sessionId)).toBeNull();
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ sessionId: tab.sessionId, prompt: "bare prompt" }));
      expect(useChatStore.getState().bySession[key].error).toBeTruthy();
    } finally { clearSelectedBot(WS, tab.sessionId); }
  });

  it("honors send-now for the second queued item while the first preset is resolving", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const first = { id: "first", text: "first queued", images: [], queuedAt: 1 };
    const second = { id: "second", text: "second queued", images: [], queuedAt: 2 };
    useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, queue: [first, second] } } });

    try {
      const sendingFirst = useChatStore.getState().sendQueuedNow(first.id, key);
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledTimes(1));
      const sendingSecond = useChatStore.getState().sendQueuedNow(second.id, key);
      pending.resolve({ id: "A", name: "A", icon: null, prompt: "A instructions", promptHash: "a" });
      expect(await sendingFirst).toBe(false);
      expect(await sendingSecond).toBe(true);

      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ prompt: expect.stringContaining("second queued") }));
      expect(useChatStore.getState().bySession[key].queue.map(({ id }) => id)).toEqual([first.id]);
    } finally {
      pending.resolve({ id: "A", name: "A", icon: null, prompt: "A instructions", promptHash: "a" });
      clearSelectedBot(WS, tab.sessionId);
    }
  });

  it("finishes an unchanged selection on its original thread after switching tabs", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, tab.sessionId, assistant("A"));
    const sending = useChatStore.getState().send("send on original thread", []);
    const other = { ...tab, sessionId: "other-preset-thread" };
    selectSelectedBot(WS, other.sessionId, assistant("B"));
    freezeSelectedBotBlock(WS, other.sessionId, "B instructions");
    const selectedB = getSelectedBot(WS, other.sessionId);
    useChatStore.setState({ active: other, openTabs: [tab, other] });
    try {
      pending.resolve({ id: "A", name: "A", icon: null, prompt: "A instructions", promptHash: "a" });
      await sending;
      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ sessionId: tab.sessionId, prompt: expect.stringContaining("A instructions") }));
      expect(getSelectedBot(WS, tab.sessionId)?.block).toContain("A instructions");
      expect(getSelectedBot(WS, other.sessionId)).toBe(selectedB);
      expect(selectedB).toMatchObject({ id: "B", block: "B instructions" });
      expect(useChatStore.getState().active).toBe(other);
      expect(useChatStore.getState().bySession[key].messages[0].text).toContain("A instructions");
    } finally {
      clearSelectedBot(WS, tab.sessionId);
      clearSelectedBot(WS, other.sessionId);
    }
  });
});

describe("closed history budget after asynchronous updates", () => {
  const engine = "codex";
  const sessionId = "cache-native";
  const runId = "cache-run";
  const key = sessionKey(engine, sessionId, WS);
  const event = { engine, sessionId, runId };
  const done = { ...event, seq: 1, kind: "done" as const, data: { usage: null } };
  // One tool result exceeds the entire closed-tab budget.
  const largeRow = { seq: 1, role: "tool", text: "", result: "x".repeat(8_000_000), ts: null };
  let emit: Parameters<typeof listenEngineEvents>[0];

  beforeAll(async () => {
    resetStore();
    await useChatStore.getState().init();
    emit = vi.mocked(listenEngineEvents).mock.calls.at(-1)![0];
  });
  beforeEach(resetStore);
  afterEach(() => {
    runRouting.delete(runId);
    untrackRun(runId);
    settledRuns.delete(runId);
    resetStore();
    useChatStore.setState({ sessions: [] });
  });

  it.each([false, true])("checks the tab again when history lands (reopened=%s)", async (reopened) => {
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(engine, sessionId, WS);
    useChatStore.getState().closeTab(engine, sessionId, WS);
    if (reopened) await useChatStore.getState().selectSession(engine, sessionId, WS);
    page.resolve({ messages: [largeRow], subagentHistory: [], nextBefore: null });
    await loading;
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(reopened ? 1 : 0);
  });

  async function closeRunningTab(id: string | null) {
    const tab = { engine, sessionId: id, workspacePath: WS };
    const from = sessionKey(engine, id, WS);
    runRouting.set(runId, from);
    useChatStore.setState({
      active: tab, openTabs: [tab],
      bySession: { [from]: { ...EMPTY_SESSION, streaming: true, messages: [largeRow] } },
      streamingByKey: { [from]: true },
    });
    useChatStore.getState().closeTab(engine, id, WS);
    await Promise.resolve();
    expect(useChatStore.getState().openTabs).toHaveLength(0);
    expect(useChatStore.getState().bySession[from]?.messages).toHaveLength(1);
  }

  it.each(["done", "error"] as const)("releases the closed transcript on %s without another close", async (kind) => {
    await closeRunningTab(sessionId);
    emit([kind === "done" ? done : { ...event, seq: 1, kind, data: "failed" }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(0);
  });

  it("keeps a tab reopened before the terminal event's cleanup runs", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await useChatStore.getState().selectSession(engine, sessionId, WS);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages).toHaveLength(1);
  });

  it("keeps the transcript when a run resumes in the same batch, then releases it on the final done", async () => {
    await closeRunningTab(sessionId);
    emit([done, { ...event, seq: 2, kind: "turn_resumed", data: null }]);
    await Promise.resolve();
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    expect(useChatStore.getState().bySession[key]?.messages).toHaveLength(1);
    emit([{ ...done, seq: 3 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(0);
  });

  it("requires an explicit resume after eviction, then budgets the follow-up too", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    emit([{ ...event, seq: 2, kind: "message", data: largeRow }]);
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    emit([{ ...event, seq: 3, kind: "turn_resumed", data: null },
      { ...event, seq: 4, kind: "message", data: largeRow }]);
    const state = useChatStore.getState();
    expect(state.streamingByKey[key]).toBe(true);
    expect(state.bySession[key].historyEvicted).toBe(true);
    expect(state.bySession[key].messages).toHaveLength(1);
    emit([{ ...done, seq: 5 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
  });

  it("does not restore an evicted follow-up route after deletion", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    await useChatStore.getState().deleteSession(engine, sessionId);
    emit([{ ...event, seq: 2, kind: "turn_resumed", data: null }]);
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(runRouting.has(runId)).toBe(false);
  });

  it("does not send late events to a different engine sharing the native id", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    const other = sessionKey("omp", sessionId, WS);
    useChatStore.setState({ bySession: { [other]: EMPTY_SESSION } });
    emit([{ ...event, seq: 2, kind: "warn", data: "late" },
      { ...event, seq: 3, kind: "usage", data: { input_tokens: 42 } }]);
    expect(useChatStore.getState().bySession[other]).toBe(EMPTY_SESSION);
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    emit([{ ...event, runId: "observed", seq: 4, kind: "message", data: largeRow }]);
    expect(useChatStore.getState().streamingByKey[key]).toBe(true);
    emit([{ ...done, runId: "observed", seq: 5 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]).toBeUndefined();
    expect(useChatStore.getState().bySession[other]).toBe(EMPTY_SESSION);
    settledRuns.delete("observed");
  });

  it("merges a plan arriving after eviction with the reloaded transcript", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    const review: PlanReview = {
      planId: "after", revision: 1, engine, sessionId, workspacePath: WS, runId,
      title: "Plan", content: "Plan", contentHash: "hash", complete: true, reviewKind: "next_turn",
      nativePlanId: null, execPermission: "auto", status: "awaiting_review", execution: "not_started",
      decisionIntentAt: null, appliedAt: null, createdAt: 1, updatedAt: 1, supersededBy: null,
    };
    emit([{ ...event, seq: 2, kind: "plan_review", data: review }]);
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({
      messages: [largeRow], subagentHistory: [], nextBefore: null,
    });
    await useChatStore.getState().selectSession(engine, sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages.map(m => m.role)).toEqual(["tool", "plan_review"]);
  });

  it("a history read across an explicit resume cannot erase the live follow-up", async () => {
    await closeRunningTab(sessionId);
    emit([done]);
    await Promise.resolve();
    const page = Promise.withResolvers<SessionPage>();
    vi.mocked(ipc.loadSessionPage).mockReturnValueOnce(page.promise);
    const loading = useChatStore.getState().selectSession(engine, sessionId, WS);
    emit([{ ...event, seq: 2, kind: "turn_resumed", data: null },
      { ...event, seq: 3, kind: "message", data: { ...largeRow, result: "follow-up" } }]);
    page.resolve({ messages: [largeRow], subagentHistory: [], nextBefore: null });
    await loading;
    await useChatStore.getState().selectSession(engine, sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages.map(m => m.result)).toEqual(["follow-up"]);
    emit([{ ...done, seq: 4 }]);
    const messages = [largeRow, { ...largeRow, seq: 2, result: "follow-up" }];
    vi.mocked(ipc.loadSessionPage).mockResolvedValueOnce({ messages, subagentHistory: [], nextBefore: null });
    await useChatStore.getState().selectSession(engine, sessionId, WS);
    expect(useChatStore.getState().bySession[key].messages).toEqual(messages);
    expect(useChatStore.getState().bySession[key].historyEvicted).toBe(false);
  });

  it("follows a closed first turn when its session event assigns the native id", async () => {
    await closeRunningTab(null);
    emit([{ ...event, sessionId: null, seq: 1, kind: "session", data: sessionId }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages).toHaveLength(1);
    emit([{ ...done, seq: 2 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(0);
  });

  it("follows a closed first turn when the send response assigns the native id", async () => {
    const tab = { engine, sessionId: null, workspacePath: WS };
    useChatStore.setState({ activeEngine: engine, active: tab, openTabs: [tab] });
    const launch = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    useChatStore.getState().closeTab(engine, null, WS);
    launch.resolve({ runId, sessionId });
    await sending;
    emit([{ ...event, seq: 1, kind: "message", data: largeRow }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages).toHaveLength(2);
    emit([{ ...done, seq: 2 }]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[key]?.messages.length ?? 0).toBe(0);
  });

  it.each([true, false])("a late send response cannot revive routing (announced=%s)", async (announced) => {
    const tab = { engine, sessionId: null, workspacePath: WS };
    const pending = sessionKey(engine, null, WS);
    useChatStore.setState({ activeEngine: engine, active: tab, openTabs: [tab] });
    const launch = Promise.withResolvers<{ runId: string; sessionId: string }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(launch.promise);
    const sending = useChatStore.getState().send("hello", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const id = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
    useChatStore.setState({ drafts: { [pending]: "next draft" } });
    useChatStore.getState().closeTab(engine, null, WS);
    if (announced) emit([{ ...event, runId: id, sessionId: null, seq: 1, kind: "session", data: sessionId }]);
    emit([{ ...event, runId: id, seq: 2, kind: "message", data: largeRow }, { ...done, runId: id, seq: 3 }]);
    await Promise.resolve();
    expect(runRouting.has(id)).toBe(false);
    launch.resolve({ runId: id, sessionId });
    await sending;
    expect(runRouting.has(id)).toBe(false);
    expect(useChatStore.getState().drafts[key]).toBe("next draft");
    expect(useChatStore.getState().bySession[pending]).toBeUndefined();
    emit([{ ...event, runId: id, seq: 4, kind: "turn_resumed", data: null }]);
    expect(runRouting.get(id)).toBe(key);
    emit([{ ...done, runId: id, seq: 5 }]);
    settledRuns.delete(id);
  });

  it.each(["draft", "sending", "rejected"] as const)(
    "a late receipt cannot claim a replacement pending tab (%s)", async (replacement) => {
      const tab = { engine, sessionId: null, workspacePath: WS };
      const pending = sessionKey(engine, null, WS);
      useChatStore.setState({ activeEngine: engine, active: tab, openTabs: [tab] });
      const original = Promise.withResolvers<{ runId: string; sessionId: string }>();
      vi.mocked(ipc.sendMessage).mockReturnValueOnce(original.promise);
      const sending = useChatStore.getState().send("first", []);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      const id = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
      useChatStore.getState().closeTab(engine, null, WS);
      emit([{ ...event, runId: id, seq: 1, kind: "message", data: largeRow }, { ...done, runId: id }]);
      await Promise.resolve();
      expect(useChatStore.getState().bySession[pending]).toBeUndefined();

      useChatStore.getState().startNewChat(WS, engine);
      if (replacement !== "draft") {
        vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId, sessionId: null });
        await useChatStore.getState().send("second", []);
      }
      useChatStore.setState({ drafts: { [pending]: "another draft" } });
      const before = useChatStore.getState();
      if (replacement === "rejected") original.reject(new Error("late receipt"));
      else original.resolve({ runId: id, sessionId });
      await sending;
      const after = useChatStore.getState();
      expect(after.active).toEqual(before.active);
      expect(after.bySession[pending]).toBe(before.bySession[pending]);
      expect(after.drafts[pending]).toBe("another draft");
      expect(after.streamingByKey).toEqual(before.streamingByKey);
      expect(runRouting.has(id)).toBe(false);
      settledRuns.delete(id);
    },
  );

});
