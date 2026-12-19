import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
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

function sessionMeta(provider: string) {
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
    model: "",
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
  useChatStore.setState({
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

  it("does not let a late send ack overwrite a provider switched by another window", async () => {
    const response = Promise.withResolvers<{ runId: string; sessionId: string }>();
    vi.mocked(ipc.sendMessage).mockReturnValueOnce(response.promise);
    const sending = useChatStore.getState().send("first on A", []);
    await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
    const request = vi.mocked(ipc.sendMessage).mock.calls[0][0];
    expect(request.providerId).toBe("A");

    // Window 2 switches the session to B; this window learns it via sessions.
    useChatStore.setState((state) => ({
      sessions: state.sessions.map((meta) =>
        meta.engine === "claude" && meta.sessionId === SESSION_ID
          ? { ...meta, provider: "B" }
          : meta,
      ),
    }));

    response.resolve({ runId: request.runId!, sessionId: SESSION_ID });
    await sending;

    expect(
      useChatStore.getState().sessions.find((meta) => meta.sessionId === SESSION_ID)?.provider,
    ).toBe("B");
    expect(ipc.rememberSessionProvider).not.toHaveBeenCalledWith("claude", SESSION_ID, "A");
    expect(useChatStore.getState().bySession[KEY]?.activeProvider).toBe("B");

    await useChatStore.getState().send("next on B", []);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(
      expect.objectContaining({ providerId: "B" }),
    );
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