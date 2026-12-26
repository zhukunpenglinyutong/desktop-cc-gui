import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { registerTurnHooks } from "@/features/plugins/runtime/hooks";
import type { EngineEventPayload } from "@/lib/events";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { sessionKey, useChatStore } from "./store";
import { settledRuns } from "./store/engine-events";
import { EMPTY_SESSION, runRouting, stoppingRuns } from "./store/stream";

let deliver: ((events: EngineEventPayload[]) => void) | null = null;

vi.mock("@/lib/ipc", () => ({
  ipc: {
    listWorkspaces: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    sendMessage: vi.fn(),
    interruptSession: vi.fn(async () => true),
    bindSessionProviderIfAbsent: vi.fn(async () => true),
    rememberSessionProvider: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    rememberSessionEffort: vi.fn(async () => {}),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({ defaultModels: {} })),
    updateAppSettings: vi.fn(async () => {}),
    rescanSessions: vi.fn(async () => {}),
    setCurrentProvider: vi.fn(async () => {}),
    listPlanReviews: vi.fn(async () => []),
  },
}));

vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async (cb: (events: EngineEventPayload[]) => void) => {
    deliver = cb;
    return () => {};
  }),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));

if (!globalThis.localStorage) {
  const memory = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: {
      getItem: (key: string) => memory.get(key) ?? null,
      setItem: (key: string, value: string) => void memory.set(key, String(value)),
      removeItem: (key: string) => void memory.delete(key),
      clear: () => memory.clear(),
    },
  });
}
const WS = "/tmp/ws-msg-r4";
const SESSION_ID = "s-msg-r4";
const KEY = sessionKey("claude", SESSION_ID, WS);
const TAB = { engine: "claude", sessionId: SESSION_ID, workspacePath: WS };

function sessionMeta(provider?: string, model = "") {
  return {
    engine: "claude",
    sessionId: SESSION_ID,
    workspacePath: WS,
    filePath: "",
    fileSize: 0,
    fileMtimeMs: 0,
    title: "existing",
    preview: "",
    createdAt: 1,
    updatedAt: 2,
    messageCount: 1,
    pinned: false,
    customTitle: null,
    provider,
    model,
  };
}

function ev(
  runId: string,
  kind: EngineEventPayload["kind"],
  seq: number,
  data: unknown,
  sessionId: string | null = SESSION_ID,
): EngineEventPayload {
  return { runId, sessionId, engine: "claude", seq, kind, data };
}

function queueOf(key = KEY) {
  return useChatStore.getState().bySession[key]?.queue ?? [];
}

function sentPrompts() {
  return vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.prompt);
}

function resetStore() {
  localStorage.clear();
  vi.clearAllMocks();
  runRouting.clear();
  stoppingRuns.clear();
  settledRuns.clear();
  vi.mocked(ipc.sendMessage).mockImplementation(async (request) => ({
    runId: request.runId!,
    sessionId: request.sessionId ?? null,
  }));
  vi.mocked(ipc.interruptSession).mockResolvedValue(true);
  vi.mocked(ipc.listSessions).mockResolvedValue([]);
  vi.mocked(ipc.bindSessionProviderIfAbsent).mockResolvedValue(true);
  vi.mocked(ipc.rememberSessionProvider).mockResolvedValue(undefined);
  useChatStore.setState({
    actionError: null,
    active: TAB,
    activeEngine: "claude",
    openTabs: [TAB],
    providers: { claude: "A" },
    models: {},
    efforts: {},
    engines: [],
    workspaces: [],
    sessions: [sessionMeta("A")],
    bySession: {
      [KEY]: {
        ...EMPTY_SESSION,
        activeProvider: "A",
      },
    },
    streamingByKey: {},
    unseen: {},
    drafts: {},
    composerAttachments: {},
    refreshSessionUsage: vi.fn(async () => {}),
  });
}

async function sendFirstAndQueueSecond() {
  await useChatStore.getState().send("first", []);
  const firstRunId = vi.mocked(ipc.sendMessage).mock.calls.at(-1)![0].runId!;
  useChatStore.getState().queueMessage("second", []);
  const item = queueOf()[0];
  expect(item?.text).toBe("second");
  return { firstRunId, item };
}

function resetPendingChat() {
  useChatStore.setState({
    active: null,
    openTabs: [],
    activeEngine: "claude",
    providers: { claude: "A" },
    sessions: [],
    bySession: {},
    streamingByKey: {},
  });
  useChatStore.getState().startNewChat(WS);
}
describe("messaging r4 regressions", () => {
  beforeAll(async () => {
    await useChatStore.getState().init();
  });

  beforeEach(resetStore);

  it("keeps the original image and text on a provider switch after a terminal error without a native id", async () => {
    resetPendingChat();
    await useChatStore.getState().setProvider("claude", "C");
    await useChatStore.getState().send("retry text", ["original.png"]);
    const key = sessionKey("claude", null, WS);
    const first = vi.mocked(ipc.sendMessage).mock.calls[0][0];
    deliver!([ev(first.runId!, "error", 1, "CCGUI_PROVIDER_NOT_FOUND: C", null)]);
    expect(useChatStore.getState().bySession[key].error).toBe(i18n.t("chat.channelMissing", { id: "C" }));
    useChatStore.getState().setDraft(key, "next draft");
    await useChatStore.getState().setProvider("claude", "B");
    expect(sentPrompts()).toEqual(["retry text"]);
    expect(useChatStore.getState().drafts[key]).toBe("next draft");
    expect(await useChatStore.getState().resendLastUser(key)).toBe(true);
    expect(sentPrompts()).toEqual(["retry text", "retry text"]);
    expect(vi.mocked(ipc.sendMessage).mock.calls[1][0]).toMatchObject({
      providerId: "B", imagePaths: ["original.png"], model: null,
    });
  });

  it("Send Now releases a backend-assigned run id on an existing session", async () => {
    vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "native-run", sessionId: SESSION_ID });
    const { item } = await sendFirstAndQueueSecond();
    expect(await useChatStore.getState().sendQueuedNow(item.id)).toBe(true);
    expect(sentPrompts()).toEqual(["first", "second"]);
    expect(queueOf()).toEqual([]);
  });

  it("a late native ACK after a terminal error cannot move the retryable row off B", async () => {
    resetPendingChat();
    const key = sessionKey("claude", null, WS);
    const ack = Promise.withResolvers<void>();
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      await ack.promise;
      return { runId: runId!, sessionId: "failed-native" };
    });
    const sending = useChatStore.getState().send("original", ["one.png"]);
    try {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
      const first = vi.mocked(ipc.sendMessage).mock.calls[0][0];
      deliver!([ev(first.runId!, "error", 1, "failed", null)]);
      await useChatStore.getState().setProvider("claude", "B");
    } finally {
      ack.resolve();
      await sending;
    }
    expect(useChatStore.getState().bySession[key]?.messages[0]?.text).toBe("original");
    expect(await useChatStore.getState().resendLastUser(key)).toBe(true);
    expect(sentPrompts()).toEqual(["original", "original"]);
    expect(vi.mocked(ipc.sendMessage).mock.calls[1][0]).toMatchObject({
      providerId: "B", imagePaths: ["one.png"], sessionId: null,
    });
  });

  it.each([null, "replacement-id"])("restores a superseded preparation even if the replacement got session id %s", async sessionId => {
    resetPendingChat();
    const preparation = Promise.withResolvers<void>();
    const beforeTurn = vi.fn().mockReturnValueOnce(preparation.promise);
    const dispose = registerTurnHooks("test.channel-preparation", { beforeTurn });
    const store = useChatStore.getState();
    const pending = sessionKey("claude", null, WS);
    const first = store.send("first", ["first.png"]);
    try {
      await vi.waitFor(() => expect(beforeTurn).toHaveBeenCalledOnce());
      store.queueMessage("queued", ["queued.png"]);
      await store.setProvider("claude", "B");
      store.setDraft(pending, "next draft");
      vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({ runId: runId!, sessionId }));
      await store.send("replacement", []);
    } finally {
      preparation.resolve();
      dispose();
      await first;
    }
    const key = sessionKey("claude", sessionId, WS);
    expect(sentPrompts()).toEqual(["replacement"]);
    expect(useChatStore.getState().streamingByKey).toEqual({ [key]: true });
    expect(useChatStore.getState().drafts).toEqual({ [key]: "first\nnext draft" });
    expect(useChatStore.getState().composerAttachments[key]?.images).toEqual(["first.png"]);
    expect(queueOf(key)).toMatchObject([{ text: "queued", images: ["queued.png"] }]);
    expect(useChatStore.getState().bySession[key].messages.map(m => m.text)).toEqual(["replacement"]);
  });

  it("keeps the running provider and selector together when B refreshes before the A ACK", async () => {
    const ack = Promise.withResolvers<void>();
    useChatStore.setState({ sessions: [sessionMeta("A", "a-model")] });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      await ack.promise;
      return { runId: runId!, sessionId: SESSION_ID };
    });
    const sending = useChatStore.getState().send("on A", []);
    try {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledOnce());
      vi.mocked(ipc.listSessions).mockResolvedValueOnce([sessionMeta("B", "b-model")]);
      await useChatStore.getState().refreshSessions();
    } finally {
      ack.resolve();
      await sending;
    }
    expect(useChatStore.getState().bySession[KEY]).toMatchObject({
      streaming: true, activeProvider: "A", requestedModel: "a-model",
    });
    expect(ipc.rememberSessionModel).toHaveBeenCalledExactlyOnceWith("claude", SESSION_ID, "a-model", "A");
  });

  it.each([
    { initial: "A", refreshFirst: true },
    { initial: "A", refreshFirst: false },
    { initial: undefined, refreshFirst: true },
    { initial: undefined, refreshFirst: false },
  ])("keeps another window's B across A's ACK (initial=$initial, refreshFirst=$refreshFirst)", async ({ initial, refreshFirst }) => {
    let saved = sessionMeta(initial, "model-A");
    useChatStore.setState({ sessions: [saved] });
    vi.mocked(ipc.rememberSessionProvider).mockImplementation(async (_engine, _id, provider) => {
      saved = { ...saved, provider };
    });
    vi.mocked(ipc.bindSessionProviderIfAbsent).mockImplementation(async (_engine, _id, provider, model) => {
      if (saved.provider != null) return false;
      saved = sessionMeta(provider, model ?? "");
      return true;
    });
    const ack = Promise.withResolvers<void>();
    const list = Promise.withResolvers<void>();
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => {
      await ack.promise;
      return { runId: runId!, sessionId: SESSION_ID };
    });
    vi.mocked(ipc.listSessions).mockImplementation(async () => {
      await list.promise;
      return [saved];
    });
    const sending = useChatStore.getState().send("first on A", []);
    let refreshing: Promise<void> | undefined;
    try {
      await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
      const { runId } = vi.mocked(ipc.sendMessage).mock.calls[0][0];
      if (!initial) expect(ipc.rememberSessionModel).not.toHaveBeenCalled();
      // Window 2 has committed B. This window may still see the old snapshot at ACK.
      saved = sessionMeta("B", "model-B");
      refreshing = useChatStore.getState().refreshSessions();
      if (refreshFirst) {
        list.resolve();
        await refreshing;
      }
      ack.resolve();
      expect(await sending).toBe(true);
      // The running turn remains A. The saved row owns the next turn.
      if (refreshFirst) expect(useChatStore.getState().bySession[KEY].activeProvider).toBe("A");
      list.resolve();
      await refreshing;
      expect(saved).toMatchObject({ provider: "B", model: "model-B" });
      expect(useChatStore.getState().sessions[0].provider).toBe("B");
      if (!initial && !refreshFirst) {
        expect(ipc.bindSessionProviderIfAbsent).toHaveBeenCalledExactlyOnceWith("claude", SESSION_ID, "A", "model-A");
        expect(ipc.listSessions).toHaveBeenCalledTimes(2);
      } else {
        expect(ipc.bindSessionProviderIfAbsent).not.toHaveBeenCalled();
      }
      expect(ipc.rememberSessionProvider).not.toHaveBeenCalled();
      deliver!([ev(runId!, "done", 1, {})]);
      expect(await useChatStore.getState().send("next on B", [])).toBe(true);
      expect(vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.providerId)).toEqual(["A", "B"]);
      expect(vi.mocked(ipc.sendMessage).mock.calls[1][0].model).toBe("model-B");
      expect(saved.provider).toBe("B");
    } finally {
      ack.resolve();
      list.resolve();
      await Promise.all([sending, refreshing]);
    }
  });

  it.each(["conflict", "rejection", "synchronous error"])("handles a first binding %s when the ACK assigns the native id", async result => {
    resetPendingChat();
    useChatStore.setState({ models: { claude: "model-A" } });
    vi.mocked(ipc.sendMessage).mockImplementationOnce(async ({ runId }) => ({ runId: runId!, sessionId: SESSION_ID }));
    if (result === "conflict") {
      vi.mocked(ipc.bindSessionProviderIfAbsent).mockResolvedValueOnce(false);
      vi.mocked(ipc.listSessions).mockResolvedValueOnce([sessionMeta("B", "model-B")]);
    } else if (result === "synchronous error") {
      vi.mocked(ipc.bindSessionProviderIfAbsent).mockImplementationOnce(() => { throw new Error("binding failed"); });
    } else {
      vi.mocked(ipc.bindSessionProviderIfAbsent).mockRejectedValueOnce(new Error("binding failed"));
    }
    expect(await useChatStore.getState().send("first", [])).toBe(true);
    expect(ipc.bindSessionProviderIfAbsent).toHaveBeenCalledExactlyOnceWith("claude", SESSION_ID, "A", "model-A");
    expect(ipc.rememberSessionProvider).not.toHaveBeenCalled();
    expect(ipc.rememberSessionModel).not.toHaveBeenCalled();
    if (result === "conflict") {
      await vi.waitFor(() => expect(useChatStore.getState().sessions[0]?.provider).toBe("B"));
    } else {
      await vi.waitFor(() => expect(useChatStore.getState().actionError).toBe("binding failed"));
    }
  });

  it.each([
    ["zh-CN", "CCGUI_PROVIDER_NOT_FOUND: C", "渠道 C 已不可用，请在模型菜单中重新选择。"],
    ["en", "CCGUI_PROVIDER_NOT_FOUND: C", "Channel C is unavailable. Choose another channel in the model menu."],
    ["en", new Error("launch failed"), "launch failed"],
  ] as const)("releases a rejected first launch and keeps its images for retry (%s, %s)", async (language, error, expected) => {
    const previousLanguage = i18n.language;
    try {
      await i18n.changeLanguage(language);
      resetPendingChat();
      const key = sessionKey("claude", null, WS);
      const images = ["image.png"];
      vi.mocked(ipc.sendMessage).mockRejectedValueOnce(error);
      expect(await useChatStore.getState().send("retry me", images)).toBe(false);
      const failed = useChatStore.getState().bySession[key];
      expect(failed.activeRunId).toBeUndefined();
      expect(failed.pendingRunId).toBeUndefined();
      expect(failed.streaming).toBe(false);
      expect(failed.error).toBe(expected);
      expect(failed.messages).toMatchObject([{ role: "user", text: "retry me", images }]);
      useChatStore.getState().dismissSessionError(key);
      expect(await useChatStore.getState().resendLastUser(key)).toBe(true);
      expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ prompt: "retry me", imagePaths: images }));
    } finally {
      await i18n.changeLanguage(previousLanguage);
    }
  });

  it.each(["Send Now", "Stop then Send Now", "replacement during Stop"])("releases only the cancelled beforeTurn owner on %s", async action => {
    const preparation = Promise.withResolvers<void>();
    const interrupt = Promise.withResolvers<boolean>();
    const beforeTurn = vi.fn().mockReturnValueOnce(preparation.promise);
    const dispose = registerTurnHooks("test.queue-preparation", { beforeTurn });
    vi.mocked(ipc.interruptSession).mockReturnValueOnce(interrupt.promise);
    const store = useChatStore.getState();
    const first = store.send("first", []);
    let stopping: Promise<boolean | void> | undefined;
    try {
      await vi.waitFor(() => expect(beforeTurn).toHaveBeenCalledTimes(1));
      const owner = useChatStore.getState().bySession[KEY].activeRunId!;
      expect(owner).toBeTruthy();
      expect(runRouting.has(owner)).toBe(false);
      store.queueMessage("second", []);
      const [item] = queueOf();
      stopping = action === "Stop then Send Now" ? store.interrupt() : store.sendQueuedNow(item.id);
      await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalledWith(SESSION_ID));
      expect(useChatStore.getState().bySession[KEY].activeRunId).toBeUndefined();
      expect(ipc.sendMessage).not.toHaveBeenCalled();
      if (action === "replacement during Stop") {
        expect(await store.send("replacement", [])).toBe(true);
      }
      interrupt.resolve(true);
      const accepted = await stopping;
      if (action === "Stop then Send Now") {
        expect(queueOf()).toEqual([item]);
        expect(ipc.sendMessage).not.toHaveBeenCalled();
        expect(await store.sendQueuedNow(item.id)).toBe(true);
      } else {
        expect(accepted).toBe(action === "Send Now");
      }
      preparation.resolve();
      expect(await first).toBe(false);
      const replaced = action === "replacement during Stop";
      expect(sentPrompts()).toEqual([replaced ? "replacement" : "second"]);
      expect(queueOf()).toEqual(replaced ? [item] : []);
      expect(useChatStore.getState().bySession[KEY].activeRunId).toBe(vi.mocked(ipc.sendMessage).mock.calls[0][0].runId);
    } finally {
      interrupt.resolve(true);
      preparation.resolve();
      dispose();
      await Promise.all([first, stopping]);
    }
  });

  it("sends both messages when the user clicks send-now on the running turn", async () => {
    const { item } = await sendFirstAndQueueSecond();

    await useChatStore.getState().sendQueuedNow(item.id);

    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(sentPrompts()).toEqual(["first", "second"]);
    expect(queueOf()).toHaveLength(0);
    expect(useChatStore.getState().bySession[KEY]?.streaming).toBe(true);
  });

  it("keeps the queue on a standalone stop and sends both after send-now", async () => {
    const { item } = await sendFirstAndQueueSecond();

    await useChatStore.getState().interrupt();
    expect(queueOf().map((entry) => entry.text)).toEqual(["second"]);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    expect(useChatStore.getState().bySession[KEY]?.activeRunId).toBeUndefined();

    await useChatStore.getState().sendQueuedNow(item.id);

    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(sentPrompts()).toEqual(["first", "second"]);
    expect(queueOf()).toHaveLength(0);
  });

  it("sends both messages after stop, the old done, and send-now", async () => {
    const { firstRunId, item } = await sendFirstAndQueueSecond();

    await useChatStore.getState().interrupt();
    deliver?.([ev(firstRunId, "done", 2, { usage: null })]);
    await Promise.resolve();
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    expect(queueOf().map((entry) => entry.text)).toEqual(["second"]);

    await useChatStore.getState().sendQueuedNow(item.id);

    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    expect(sentPrompts()).toEqual(["first", "second"]);
    expect(queueOf()).toHaveLength(0);
  });
  it("keeps a newer retry's activeRunId when the stopped run settles", async () => {
    const { firstRunId } = await sendFirstAndQueueSecond();
    const stopIpc = Promise.withResolvers<boolean>();
    vi.mocked(ipc.interruptSession).mockImplementation(() => stopIpc.promise);
    const stopping = useChatStore.getState().interrupt();
    await vi.waitFor(() => expect(ipc.interruptSession).toHaveBeenCalled());

    await useChatStore.getState().send("retry", []);
    const retryRunId = vi.mocked(ipc.sendMessage).mock.calls.at(-1)![0].runId!;
    expect(retryRunId).not.toBe(firstRunId);
    expect(useChatStore.getState().bySession[KEY]?.activeRunId).toBe(retryRunId);
    expect(useChatStore.getState().bySession[KEY]?.streaming).toBe(true);

    stopIpc.resolve(true);
    await stopping;

    expect(useChatStore.getState().bySession[KEY]?.activeRunId).toBe(retryRunId);
    expect(useChatStore.getState().bySession[KEY]?.streaming).toBe(true);
  });

  it("does not show an old launch error after a newer retry succeeded", async () => {
    resetPendingChat();
    const oldResponse = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(oldResponse.promise);
    const oldSending = useChatStore.getState().send("old", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const oldRunId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;

    deliver?.([ev(oldRunId, "session", 1, SESSION_ID, SESSION_ID)]);
    await Promise.resolve();

    const retryResponse = Promise.withResolvers<{ runId: string; sessionId: string }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(retryResponse.promise);
    const retrying = useChatStore.getState().send("retry", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
    const retryRunId = vi.mocked(ipc.sendMessage).mock.calls[1][0].runId!;
    retryResponse.resolve({ runId: retryRunId, sessionId: SESSION_ID });
    await retrying;
    deliver?.([ev(retryRunId, "done", 2, { usage: null }, SESSION_ID)]);
    await Promise.resolve();
    expect(useChatStore.getState().bySession[KEY]?.streaming).toBe(false);

    oldResponse.reject(new Error("old launch failed"));
    await oldSending;

    expect(useChatStore.getState().bySession[KEY]?.error ?? null).toBeNull();
    expect(useChatStore.getState().bySession[KEY]?.streaming).toBe(false);
  });
  it("does not show an old launch error while a newer retry owns the session", async () => {
    resetPendingChat();
    const oldResponse = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(oldResponse.promise);
    const oldSending = useChatStore.getState().send("old", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const oldRunId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;

    deliver?.([ev(oldRunId, "session", 1, SESSION_ID, SESSION_ID)]);
    await Promise.resolve();

    vi.mocked(ipc.sendMessage).mockImplementationOnce(async (request) => ({
      runId: request.runId!,
      sessionId: SESSION_ID,
    }));
    await useChatStore.getState().send("retry", []);
    const retryRunId = vi.mocked(ipc.sendMessage).mock.calls[1][0].runId!;
    expect(useChatStore.getState().bySession[KEY]?.activeRunId).toBe(retryRunId);

    oldResponse.reject(new Error("old launch failed"));
    await oldSending;

    expect(useChatStore.getState().bySession[KEY]?.error ?? null).toBeNull();
    expect(useChatStore.getState().bySession[KEY]?.streaming).toBe(true);
  });
});
