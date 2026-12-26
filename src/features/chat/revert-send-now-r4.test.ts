import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { clearSelectedBot, getSelectedBot, selectSelectedBot, selectionLeaseCountForTests } from "@/features/bots/selected-bot";
import { ownershipCountsForTests } from "./store/ownership";
import { resetPluginBusForTests } from "@/features/plugins/runtime/events";
import { ipc } from "@/lib/ipc";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION, runRouting, settledRuns, untrackRun } from "./store/stream";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "send-now-run", sessionId: null })),
    resolveEnabledBuiltInAgent: vi.fn(async () => ({ name: "Large", prompt: "preset", icon: null })),
    interruptSession: vi.fn(async () => true),
    rememberSessionModel: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null })),
    listWorkspaces: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    getCliConfig: vi.fn(async () => ({})),
  },
}));

vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const WS = "/tmp/ws-send-now";
const TAB = { engine: "claude", sessionId: "s-1", workspacePath: WS };
const KEY = sessionKey("claude", TAB.sessionId, WS);

function queued(id: string, text: string) {
  return { id, text, images: [], queuedAt: 0 };
}

function pendingPreset() {
  const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
  vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
  return pending;
}

function resetStore() {
  localStorage.clear();
  for (const id of runRouting.keys()) untrackRun(id);
  runRouting.clear();
  settledRuns.clear();
  resetPluginBusForTests();
  vi.mocked(ipc.sendMessage).mockClear();
  vi.mocked(ipc.interruptSession).mockClear();
  vi.mocked(ipc.interruptSession).mockResolvedValue(true);
  vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReset();
  vi.mocked(ipc.resolveEnabledBuiltInAgent).mockResolvedValue({
    id: "assistant-a",
    name: "Large",
    prompt: "preset",
    promptHash: "hash-a",
    icon: null,
  });
  clearSelectedBot(WS, TAB.sessionId);
  useChatStore.setState({
    active: TAB,
    activeEngine: TAB.engine,
    openTabs: [TAB],
    workspaces: [],
    models: {},
    drafts: {},
    streamingByKey: {},
    forkingByKey: {},
    bySession: {
      [KEY]: {
        ...EMPTY_SESSION,
        queue: [queued("A", "message A"), queued("B", "message B"), queued("C", "message C")],
      },
    },
  });
  selectSelectedBot(WS, TAB.sessionId, {
    id: "assistant-a",
    name: "A",
    avatar: { type: "emoji", value: "A" },
    source: "builtIn",
  });
}

async function startPendingHead() {
  const sending = useChatStore.getState().sendQueuedNow("A", KEY);
  await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledTimes(1));
  return { sending };
}

function resolvedPreset() {
  return { id: "assistant-a", name: "A", prompt: "A instructions", promptHash: "hash-a", icon: null };
}

describe("deferred sendQueuedNow ownership", () => {
  beforeEach(resetStore);
  afterEach(() => {
    expect(ownershipCountsForTests()).toEqual({ tabs: 0, drafts: 0 });
    expect(selectionLeaseCountForTests()).toBe(0);
  });

  it.each(["preparing", "deferred", "stopping"])("rejects A → B → A while %s", async (stage) => {
    const chat = useChatStore.getState();
    const stop = Promise.withResolvers<boolean>();
    const preset = stage === "stopping" ? null : pendingPreset();
    if (stage === "stopping") {
      vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
      useChatStore.setState({ bySession: { [KEY]: { ...chat.bySession[KEY], streaming: true } } });
    }
    const previous = stage === "deferred" ? (await startPendingHead()).sending : null;
    const id = previous ? "B" : "A";
    const sending = chat.sendQueuedNow(id, KEY);
    const order = useChatStore.getState().bySession[KEY].queue;
    chat.moveQueued(id, "up", KEY);
    chat.moveQueued(id, "down", KEY);
    expect(useChatStore.getState().bySession[KEY].queue).toEqual(order);
    stop.resolve(true);
    preset?.resolve(resolvedPreset());
    if (previous) expect(await previous).toBe(false);
    expect(await sending).toBe(false);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(getSelectedBot(WS, TAB.sessionId)?.block).toBeUndefined();
    expect(useChatStore.getState().bySession[KEY].queue).toEqual(order);
  });

  it("sends only the newest explicit A after A → B → A", async () => {
    const pending = pendingPreset();
    const { sending } = await startPendingHead();
    const chat = useChatStore.getState();
    const second = chat.sendQueuedNow("B", KEY);
    const latest = chat.sendQueuedNow("A", KEY);
    expect(await second).toBe(false);
    pending.resolve(resolvedPreset());
    expect(await Promise.all([sending, second, latest])).toEqual([false, false, true]);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      prompt: expect.stringContaining("message A"),
    }));
    expect(useChatStore.getState().bySession[KEY].queue.map(({ id }) => id)).toEqual(["B", "C"]);
  });

  it("does not transfer a deferred request to a newly selected assistant", async () => {
    const pending = pendingPreset();
    const { sending } = await startPendingHead();
    const deferred = useChatStore.getState().sendQueuedNow("B", KEY);
    selectSelectedBot(WS, TAB.sessionId, {
      id: "other", name: "Other", avatar: { type: "emoji", value: "B" }, source: "builtIn",
    });
    pending.resolve(resolvedPreset());
    expect(await Promise.all([sending, deferred])).toEqual([false, false]);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(getSelectedBot(WS, TAB.sessionId)?.id).toBe("other");
    expect(useChatStore.getState().bySession[KEY].queue[0].id).toBe("B");
  });

  it("keeps A current across tail-only edits and no-op moves", async () => {
    const pending = pendingPreset();
    const { sending } = await startPendingHead();
    const chat = useChatStore.getState();
    chat.moveQueued("A", "down", KEY);
    chat.moveQueued("B", "up", KEY);
    chat.removeQueued("C", KEY);
    chat.queueMessage("D", [], undefined, TAB);
    pending.resolve(resolvedPreset());
    expect(await sending).toBe(true);
    expect(ipc.sendMessage).toHaveBeenCalledOnce();
    expect(useChatStore.getState().bySession[KEY].queue.map(({ text }) => text)).toEqual(["message B", "D"]);
  });

  it("does not send B after the session tab is closed and reopened", async () => {
    const pending = pendingPreset();
    try {
      const { sending } = await startPendingHead();
      const deferred = useChatStore.getState().sendQueuedNow("B", KEY);
      expect(useChatStore.getState().bySession[KEY].queue.map((item) => item.id)).toEqual(["B", "A", "C"]);

      useChatStore.getState().closeTab(TAB.engine, TAB.sessionId, WS);
      expect(useChatStore.getState().openTabs).toEqual([]);
      useChatStore.getState().focusTab(TAB.engine, TAB.sessionId, WS);
      expect(useChatStore.getState().openTabs).toContainEqual(TAB);

      pending.resolve(resolvedPreset());
      expect(await sending).toBe(false);
      expect(await deferred).toBe(false);
      await new Promise((resolve) => setTimeout(resolve, 0));
      await new Promise((resolve) => setTimeout(resolve, 0));

      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(useChatStore.getState().bySession[KEY].queue.map((item) => item.id)).toEqual(["B", "A", "C"]);
    } finally {
      pending.resolve(resolvedPreset());
      clearSelectedBot(WS, TAB.sessionId);
    }
  });

  it("does not fall through to C after B and A are removed", async () => {
    const pending = pendingPreset();
    try {
      const { sending } = await startPendingHead();
      const deferred = useChatStore.getState().sendQueuedNow("B", KEY);
      useChatStore.getState().removeQueued("B", KEY);
      useChatStore.getState().removeQueued("A", KEY);
      expect(useChatStore.getState().bySession[KEY].queue.map((item) => item.id)).toEqual(["C"]);

      pending.resolve(resolvedPreset());
      expect(await sending).toBe(false);
      expect(await deferred).toBe(false);
      await new Promise((resolve) => setTimeout(resolve, 0));
      await new Promise((resolve) => setTimeout(resolve, 0));

      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(useChatStore.getState().bySession[KEY].queue.map((item) => item.id)).toEqual(["C"]);
    } finally {
      pending.resolve(resolvedPreset());
      clearSelectedBot(WS, TAB.sessionId);
    }
  });

  it("still sends B exactly once in the background after a focus switch", async () => {
    const pending = pendingPreset();
    const otherTab = { engine: "claude", sessionId: "s-2", workspacePath: WS };
    try {
      const { sending } = await startPendingHead();
      const deferred = useChatStore.getState().sendQueuedNow("B", KEY);
      useChatStore.setState({ openTabs: [TAB, otherTab], active: otherTab });

      pending.resolve(resolvedPreset());
      expect(await sending).toBe(false);
      expect(await deferred).toBe(true);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      await new Promise((resolve) => setTimeout(resolve, 0));

      expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({
          sessionId: TAB.sessionId,
          prompt: expect.stringContaining("message B"),
        }),
      );
      expect(useChatStore.getState().active).toBe(otherTab);
      expect(useChatStore.getState().bySession[KEY].queue.map((item) => item.id)).toEqual(["A", "C"]);
    } finally {
      pending.resolve(resolvedPreset());
      clearSelectedBot(WS, TAB.sessionId);
    }
  });
});
