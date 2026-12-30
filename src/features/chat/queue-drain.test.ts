import { selectSelectedBot, freezeSelectedBotBlock, clearSelectedBot, getSelectedBot } from "@/features/bots/selected-bot";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION } from "./store/stream";

/** Captured by the mocked listener so a test can settle a turn the way the
 *  backend does: through the store's real wiring, queue drain included. */
let deliver: ((events: EngineEventPayload[]) => void) | null = null;

vi.mock("@/lib/ipc", () => ({
  ipc: {
    listWorkspaces: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    sendMessage: vi.fn(async () => ({ runId: `queued-run-${++runCounter}`, sessionId: null })),
    resolveEnabledBuiltInAgent: vi.fn(async () => ({ name: "Large", prompt: "preset", icon: null })),
    interruptSession: vi.fn(async () => true),
    rememberSessionModel: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    getCliConfig: vi.fn(async () => ({})),
  },
}));

vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(
    async (cb: (events: EngineEventPayload[]) => void) => {
      deliver = cb;
      return () => {};
    },
  ),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

const WS = "/tmp/ws";
const KEY = sessionKey("claude", "s-1", WS);
const TAB = { engine: "claude", sessionId: "s-1", workspacePath: WS };
let runCounter = 0;
let runId: string;

/** Deliver a terminal event; sending may still wait on asynchronous plugin
 * preparation, so positive send assertions wait for the IPC boundary. */
async function settle(kind: "done" | "error", interrupted = false) {
  useChatStore.setState((s) => ({
    bySession: {
      ...s.bySession,
      [KEY]: { ...s.bySession[KEY], interrupted },
    },
  }));
  deliver?.([
    {
      runId,
      sessionId: "s-1",
      engine: "claude",
      seq: 9,
      kind,
      data: kind === "done" ? { usage: null } : "400 upstream rejected the request",
    },
  ]);
  await Promise.resolve();
}

function queueOf(key = KEY) {
  return useChatStore.getState().bySession[key]?.queue ?? [];
}

describe("queued messages after a turn settles", () => {
  // The store wires `drainQueue` into the engine listener once, at init.
  beforeAll(async () => {
    await useChatStore.getState().init();
  });

  beforeEach(() => {
    runId = `queue-run-${++runCounter}`;
    vi.clearAllMocks();
    localStorage.clear();
    useChatStore.setState({
      active: TAB,
      activeEngine: "claude",
      openTabs: [TAB],
      streamingByKey: {},
      forkingByKey: {},
      drafts: {},
      composerAttachments: {},
      models: { claude: "claude-sonnet-4" },
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          streaming: true,
          turnStartedAt: Date.now(),
          messages: [{ seq: 1, role: "user", text: "hi", ts: null }],
          queue: [{ id: "q-1", text: "继续", images: [], queuedAt: 0 }],
        },
      },
    });
  });

  it("sends the oldest queued message when the turn ends", async () => {
    await settle("done");

    expect(deliver, "engine listener registered").not.toBeNull();
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "继续" }),
    ));
    expect(queueOf()).toHaveLength(0);
  });

  /** The reported bug: a turn that dies with an engine error is still over, so
   *  the messages typed behind it must go out instead of parking forever. */
  it("sends the oldest queued message when the turn fails", async () => {
    await settle("error");

    expect(deliver, "engine listener registered").not.toBeNull();
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "继续" }),
    ));
    expect(queueOf()).toHaveLength(0);
  });

  it("retains the editable queued text and images when the full preset exceeds the limit", async () => {
    const text = "x".repeat(61 * 1024);
    const images = ["draft.png"];
    selectSelectedBot(WS, TAB.sessionId, { id: "large", name: "Large", avatar: { type: "emoji", value: "🎨" }, source: "builtIn" });
    freezeSelectedBotBlock(WS, TAB.sessionId, "y".repeat(4 * 1024));
    useChatStore.setState((s) => ({ bySession: { ...s.bySession, [KEY]: {
      ...s.bySession[KEY], queue: [{ id: "large", text, images, queuedAt: 0 }],
    } } }));
    try {
      await settle("done");
      await vi.waitFor(() => expect(useChatStore.getState().bySession[KEY].error).toBeTruthy());
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(queueOf()).toEqual([{ id: "large", text, images, queuedAt: 0 }]);
    } finally { clearSelectedBot(WS, TAB.sessionId); }
  });

  it("allows 512 KiB through an ordinary queue drain", async () => {
    const chat = useChatStore.getState();
    chat.clearQueue(KEY);
    chat.queueMessage("x".repeat(512 * 1024), [], undefined, TAB);
    await settle("done");
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
    expect(vi.mocked(ipc.sendMessage).mock.calls[0][0].prompt.length).toBe(512 * 1024);
    expect(queueOf()).toEqual([]);
  });

  it.each(["text", "images", "backend"])("keeps the rewind queue intact after %s validation fails", async (reason) => {
    const item = {
      id: "oversize", text: reason === "text" ? "\n".repeat(32 * 1024) : "edit",
      images: Array.from({ length: reason === "images" ? 9 : 1 }, (_, i) => `image-${i}.png`), queuedAt: 0,
    };
    const queue = [item, ...queueOf()];
    useChatStore.setState({
      bySession: { [KEY]: { ...EMPTY_SESSION, rewindAttachments: true, queue } },
      drafts: { [KEY]: "other draft" },
    });
    if (reason === "backend") vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("send_images_too_large"));
    expect(await useChatStore.getState().sendQueuedNow(item.id, KEY)).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(reason === "backend" ? 1 : 0);
    expect(queueOf()).toEqual(queue);
    expect(useChatStore.getState().drafts[KEY]).toBe("other draft");
    expect(useChatStore.getState().bySession[KEY]).toMatchObject({
      messages: [], streaming: false, rewindAttachments: true,
      error: i18n.t(reason === "text" ? "chat.promptTooLarge" : "chat.sendImagesTooLarge"),
    });
  });

  it.each(["remove", "clear", "edit", "reorder", "close", "busy"])("does not send a stale queue head after %s while its assistant preset is loading", async (change) => {
    let finish!: (value: Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>) => void;
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
    selectSelectedBot(WS, TAB.sessionId, { id: "async-bot", name: "Large", avatar: { type: "emoji", value: "🎨" }, source: "builtIn" });
    useChatStore.setState((s) => ({ bySession: { ...s.bySession, [KEY]: {
      ...s.bySession[KEY], queue: [{ id: "async-head", text: "old queued prompt", images: [], queuedAt: 0 }],
    } } }));
    try {
      await settle("done");
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce());
      if (change === "clear") useChatStore.getState().clearQueue(KEY);
      else if (change === "edit") {
        useChatStore.getState().setDraft(KEY, "old queued prompt");
        useChatStore.getState().removeQueued("async-head", KEY);
      } else if (change === "reorder") {
        useChatStore.getState().queueMessage("replacement head", [], undefined, TAB);
        useChatStore.getState().moveQueued("async-head", "up", KEY);
      } else if (change === "close") useChatStore.getState().closeTab(TAB.engine, TAB.sessionId, WS);
      else if (change === "busy") useChatStore.setState((s) => ({ bySession: { ...s.bySession, [KEY]: { ...s.bySession[KEY], streaming: true } } }));
      else useChatStore.getState().removeQueued("async-head", KEY);
      finish({ id: "async-bot", name: "Large", prompt: "preset", promptHash: "hash", icon: null });
      // Cross a macrotask so every async send continuation has finished.
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      if (["remove", "clear", "edit"].includes(change)) expect(queueOf()).toEqual([]);
      if (change === "edit") expect(useChatStore.getState().drafts[KEY]).toBe("old queued prompt");
    } finally { clearSelectedBot(WS, TAB.sessionId); }
  });

  it.each(["edit tail", "reinsert head", "replace head"])("checks queue head identity during preset preparation (%s)", async change => {
    const preset = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(preset.promise);
    selectSelectedBot(WS, TAB.sessionId, { id: "async-bot", name: "Large", avatar: { type: "emoji", value: "🎨" }, source: "builtIn" });
    const a = { id: "A", text: "first", images: ["a.png"], queuedAt: 1 };
    const c = { id: "C", text: "tail", images: ["c.png"], queuedAt: 2 };
    useChatStore.setState({ bySession: { [KEY]: { ...EMPTY_SESSION, queue: [a, c] } } });
    const chat = useChatStore.getState();
    try {
      const sending = chat.sendQueuedNow(a.id, KEY);
      expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce();
      if (change === "edit tail") {
        expect(chat.editQueued(c.id, KEY)).toBe(true);
      } else {
        if (change === "reinsert head") chat.removeQueued(a.id, KEY);
        const head = change === "reinsert head" ? a : { ...a };
        useChatStore.setState({ bySession: { [KEY]: { ...EMPTY_SESSION, queue: [head, c] } } });
      }
      preset.resolve({ id: "async-bot", name: "Large", prompt: "preset", promptHash: "hash", icon: null });
      expect(await sending).toBe(change === "edit tail");
      if (change === "edit tail") {
        expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
          prompt: expect.stringContaining("first"), imagePaths: a.images,
        }));
        expect(queueOf()).toEqual([]);
        expect(useChatStore.getState().drafts[KEY]).toBe(c.text);
        expect(useChatStore.getState().composerAttachments[KEY].images).toEqual(c.images);
      } else {
        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(queueOf()).toEqual([a, c]);
      }
    } finally { clearSelectedBot(WS, TAB.sessionId); }
  });

  it("does not send a prepared queue head after its tab is closed and reopened", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, TAB.sessionId, { id: "async-bot", name: "Large", avatar: { type: "emoji", value: "🎨" }, source: "builtIn" });
    useChatStore.setState((s) => ({ bySession: { ...s.bySession, [KEY]: {
      ...s.bySession[KEY], queue: [{ id: "reopen-head", text: "old queued prompt", images: [], queuedAt: 0 }],
    } } }));
    try {
      await settle("done");
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce());
      useChatStore.getState().closeTab(TAB.engine, TAB.sessionId, WS);
      expect(useChatStore.getState().openTabs).toHaveLength(0);
      useChatStore.getState().focusTab(TAB.engine, TAB.sessionId, WS);
      expect(useChatStore.getState().openTabs).toContainEqual(TAB);
      pending.resolve({ id: "async-bot", name: "Large", prompt: "preset", promptHash: "hash", icon: null });
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(queueOf()).toEqual([{ id: "reopen-head", text: "old queued prompt", images: [], queuedAt: 0 }]);
    } finally { clearSelectedBot(WS, TAB.sessionId); }
  });

  it.each(["resolve", "reject"])("keeps a newly selected assistant intact when the queued preset %s", async (outcome) => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, TAB.sessionId, { id: "assistant-a", name: "A", avatar: { type: "emoji", value: "🅰️" }, source: "builtIn" });
    useChatStore.setState((s) => ({ bySession: { ...s.bySession, [KEY]: {
      ...s.bySession[KEY], queue: [{ id: "assistant-head", text: "queued prompt", images: [], queuedAt: 0 }],
    } } }));
    try {
      await settle("done");
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce());
      selectSelectedBot(WS, TAB.sessionId, { id: "assistant-b", name: "B", avatar: { type: "emoji", value: "🅱️" }, source: "builtIn" });
      freezeSelectedBotBlock(WS, TAB.sessionId, "B frozen instructions");
      if (outcome === "resolve") {
        pending.resolve({ id: "assistant-a", name: "A", prompt: "A instructions", promptHash: "a-hash", icon: null });
      } else {
        pending.reject(new Error("preset disabled"));
      }
      await new Promise((resolve) => setTimeout(resolve, 0));
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      expect(getSelectedBot(WS, TAB.sessionId)).toMatchObject({ id: "assistant-b", block: "B frozen instructions" });
      expect(queueOf()).toEqual([{ id: "assistant-head", text: "queued prompt", images: [], queuedAt: 0 }]);
      await useChatStore.getState().sendQueuedNow("assistant-head", KEY);
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
        sessionId: TAB.sessionId, prompt: "queued prompt\n\nB frozen instructions",
      })));
      expect(getSelectedBot(WS, TAB.sessionId)).toMatchObject({ id: "assistant-b", block: "B frozen instructions" });
      expect(queueOf()).toEqual([]);
    } finally { clearSelectedBot(WS, TAB.sessionId); }
  });

  it("sends the original queued thread in the background after switching tabs", async () => {
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof ipc.resolveEnabledBuiltInAgent>>>();
    vi.mocked(ipc.resolveEnabledBuiltInAgent).mockReturnValueOnce(pending.promise);
    selectSelectedBot(WS, TAB.sessionId, { id: "assistant-a", name: "A", avatar: { type: "emoji", value: "🅰️" }, source: "builtIn" });
    useChatStore.setState((s) => ({ bySession: { ...s.bySession, [KEY]: {
      ...s.bySession[KEY], queue: [{ id: "switch-head", text: "queued prompt", images: [], queuedAt: 0 }],
    } } }));
    try {
      await settle("done");
      await vi.waitFor(() => expect(ipc.resolveEnabledBuiltInAgent).toHaveBeenCalledOnce());
      const otherTab = { engine: "claude", sessionId: "s-2", workspacePath: WS };
      selectSelectedBot(WS, otherTab.sessionId, { id: "assistant-b", name: "B", avatar: { type: "emoji", value: "🅱️" }, source: "builtIn" });
      freezeSelectedBotBlock(WS, otherTab.sessionId, "B thread instructions");
      useChatStore.setState({ active: otherTab, openTabs: [TAB, otherTab] });
      pending.resolve({ id: "assistant-a", name: "A", prompt: "A instructions", promptHash: "a-hash", icon: null });
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ sessionId: TAB.sessionId, prompt: expect.stringContaining("A instructions") })));
      expect(getSelectedBot(WS, TAB.sessionId)?.block).toContain("A instructions");
      expect(getSelectedBot(WS, otherTab.sessionId)).toMatchObject({ id: "assistant-b", block: "B thread instructions" });
      expect(useChatStore.getState().active).toBe(otherTab);
      expect(queueOf()).toEqual([]);
    } finally {
      clearSelectedBot(WS, TAB.sessionId);
      clearSelectedBot(WS, "s-2");
    }
  });

  it("keeps the queue parked when the user stopped the turn", async () => {
    await settle("error", true);

    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queueOf()).toHaveLength(1);
  });

  /** Jumping the queue: the chosen row goes first, and the turn in flight is
   *  stopped because an engine takes one prompt at a time. */
  it("sends the chosen row now and stops the running turn", async () => {
    useChatStore.setState((s) => ({
      bySession: {
        ...s.bySession,
        [KEY]: {
          ...s.bySession[KEY],
          queue: [
            { id: "q-1", text: "继续", images: [], queuedAt: 0 },
            { id: "q-2", text: "再看一遍", images: [], queuedAt: 1 },
          ],
        },
      },
    }));

    expect(await useChatStore.getState().sendQueuedNow("q-2")).toBe(true);

    expect(ipc.interruptSession).toHaveBeenCalled();
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "再看一遍" }),
    ));
    expect(queueOf().map((item) => item.text)).toEqual(["继续"]);
  });

  it("sends without stopping when no turn is running", async () => {
    useChatStore.setState((s) => ({
      bySession: { ...s.bySession, [KEY]: { ...s.bySession[KEY], streaming: false } },
    }));

    expect(await useChatStore.getState().sendQueuedNow("q-1")).toBe(true);

    expect(ipc.interruptSession).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledWith(
      expect.objectContaining({ prompt: "继续" }),
    ));
  });

  it("does not send a replacement if the selected item is removed during Stop", async () => {
    const stop = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(stop.promise);
    const chat = useChatStore.getState();
    chat.queueMessage("leave queued", []);
    const sending = chat.sendQueuedNow("q-1");
    chat.removeQueued("q-1");
    stop.resolve(true);
    expect(await sending).toBe(false);
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(queueOf()).toMatchObject([{ text: "leave queued" }]);
  });

  it("does not report a rejected manual queue launch as accepted", async () => {
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("CCGUI_FOLLOWUP_CHANGED"));
    expect(await useChatStore.getState().sendQueuedNow("q-1")).toBe(false);
    expect(useChatStore.getState().drafts[KEY]).toContain("继续");
  });

  /** A send that never becomes a turn reports no engine event, so the queue
   *  has to keep moving on its own or the rest waits forever. */
  it("keeps draining when the send itself fails", async () => {
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("spawn failed"));
    useChatStore.setState((s) => ({
      bySession: {
        ...s.bySession,
        [KEY]: {
          ...s.bySession[KEY],
          queue: [
            { id: "q-1", text: "继续", images: [], queuedAt: 0 },
            { id: "q-2", text: "再看一遍", images: [], queuedAt: 1 },
          ],
        },
      },
    }));

    await settle("error");

    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(
      expect.objectContaining({ prompt: "再看一遍" }),
    );
    expect(queueOf()).toHaveLength(0);
  });
});

describe("queued message reorder", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    useChatStore.setState({
      active: TAB,
      activeEngine: "claude",
      openTabs: [TAB],
      bySession: {
        [KEY]: {
          ...EMPTY_SESSION,
          streaming: true,
          queue: ["继续", "再看一遍", "再改一版"].map((text, index) => ({
            id: `q-${index + 1}`,
            text,
            images: [],
            queuedAt: index,
          })),
        },
      },
    });
  });

  /** Screen directions: the card paints newest-first, so "down" walks a row
   *  toward the head of the send order and "up" toward its tail. */
  it("moves a row one step toward the head when asked down", () => {
    useChatStore.getState().moveQueued("q-3", "down");

    expect(queueOf().map((item) => item.id)).toEqual(["q-1", "q-3", "q-2"]);
  });

  it("moves a row one step toward the tail when asked up", () => {
    useChatStore.getState().moveQueued("q-1", "up");

    expect(queueOf().map((item) => item.id)).toEqual(["q-2", "q-1", "q-3"]);
  });

  it("ignores moves past either end and unknown ids", () => {
    const { moveQueued } = useChatStore.getState();
    moveQueued("q-1", "down");
    moveQueued("q-3", "up");
    moveQueued("q-404", "up");

    expect(queueOf().map((item) => item.id)).toEqual(["q-1", "q-2", "q-3"]);
  });
});
