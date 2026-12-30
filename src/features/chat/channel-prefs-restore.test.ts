import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "./store";
import { EMPTY_SESSION, runRouting } from "./store/stream";
import { OPEN_TABS_KEY, sessionKey } from "./store/persistence";
import { sessionLaunchModel, sessionProvider } from "./store/selection";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    sendMessage: vi.fn(async () => ({ runId: "run-1", sessionId: null })),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
    listWorkspaces: vi.fn(async () => []),
    listExternalSessions: vi.fn(async () => []),
    listEngines: vi.fn(async () => []),
    listPendingPlanReviews: vi.fn(async () => []),
    listPlanReviews: vi.fn(async () => []),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    getCliConfig: vi.fn(async () => null),
    rememberSessionProvider: vi.fn(async () => {}),
    rememberSessionModel: vi.fn(async () => {}),
    setCurrentProvider: vi.fn(async () => {}),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));
vi.mock("@/features/plugins/runtime/session-source", () => ({
  listExternalSessionMetas: vi.fn(async () => []),
  setSessionSourcesChangedCallback: vi.fn(),
}));

const WS = "/tmp/prefs-restore";
const meta = (sessionId: string, provider: string | null, model: string | null): SessionMeta => ({
  engine: "omp",
  sessionId,
  workspacePath: WS,
  title: sessionId,
  updatedAt: 1,
  provider,
  model,
} as SessionMeta);

function reset() {
  localStorage.clear();
  runRouting.clear();
  vi.mocked(ipc.sendMessage).mockReset().mockResolvedValue({ runId: "retry", sessionId: null });
  vi.mocked(ipc.listSessions).mockResolvedValue([]);
  vi.mocked(ipc.listArchivedSessions).mockResolvedValue([]);
  useChatStore.setState({
    initialized: false,
    active: null,
    openTabs: [],
    activeEngine: "omp",
    providers: {},
    models: {},
    workspaceModels: {},
    drafts: {},
    composerAttachments: {},
    sessions: [],
    workspaces: [{ path: WS } as never],
    engines: [],
    bySession: {},
    archivedSessionKeys: {},
    streamingByKey: {},
    retryingByKey: {},
  });
}

beforeEach(reset);
afterEach(() => vi.clearAllMocks());

describe("channel preference restore regressions", () => {
  const key = sessionKey("omp", null, WS);
  async function failFirstLaunch() {
    useChatStore.setState({ providers: { omp: "A" }, models: { omp: "a-model" } });
    useChatStore.getState().startNewChat(WS, "omp");
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("launch failed"));
    await useChatStore.getState().send("first message", ["first.png"]);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      providerId: "A", model: "a-model", prompt: "first message", imagePaths: ["first.png"],
    }));
    expect(useChatStore.getState().bySession[key].error).toContain("launch failed");
    vi.mocked(ipc.sendMessage).mockClear();
  }

  it("keeps the rejected turn and the next draft until an explicit retry on B", async () => {
    await failFirstLaunch();
    const row = useChatStore.getState().bySession[key].messages[0];
    expect(row).toMatchObject({ role: "user", text: "first message", images: ["first.png"] });
    const attachments = { images: ["next.png"], previews: {}, error: null };
    useChatStore.getState().setDraft(key, "next message");
    useChatStore.getState().setComposerAttachments(key, attachments);
    await useChatStore.getState().setProvider("omp", "B");

    const state = useChatStore.getState();
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    expect(state.bySession[key].messages).toHaveLength(1);
    expect(state.bySession[key].messages[0]).toBe(row);
    expect(state.bySession[key].error).toContain("launch failed");
    expect(state.bySession[key].pendingRunId).toBeUndefined();
    expect(state.bySession[key].activeRunId).toBeUndefined();
    expect(state.drafts[key]).toBe("next message");
    expect(state.composerAttachments[key]).toBe(attachments);
    await state.resendLastUser(key);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      providerId: "B", model: null, prompt: "first message", imagePaths: ["first.png"],
    }));
  });

  it("retries the original text and image once on B after a manually selected C disappears", async () => {
    const store = useChatStore.getState();
    store.startNewChat(WS, "omp");
    await store.setProvider("omp", "C");
    await store.setModel("omp", "c-model");
    vi.mocked(ipc.sendMessage).mockRejectedValueOnce("CCGUI_PROVIDER_NOT_FOUND: C");
    const original = { prompt: "first message", imagePaths: ["first.png"] };
    expect(await store.send(original.prompt, original.imagePaths)).toBe(false);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      ...original, providerId: "C", model: "c-model",
    }));

    await store.setProvider("omp", "B");
    expect(ipc.sendMessage).toHaveBeenCalledTimes(1);
    expect(await store.resendLastUser(key)).toBe(true);
    expect(ipc.sendMessage).toHaveBeenCalledTimes(2);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
      ...original, providerId: "B", model: null,
    }));
  });

  it.each([false, true])("retries a background tab on B after a default change (dismissed %s)", async (dismiss) => {
    await failFirstLaunch();
    if (dismiss) useChatStore.getState().dismissSessionError(key);
    const otherWorkspace = "/tmp/other";
    useChatStore.getState().startNewChat(otherWorkspace, "omp");
    await useChatStore.getState().applyDefaultProvider("omp", "B", "A");
    expect(useChatStore.getState().active?.workspacePath).toBe(otherWorkspace);
    useChatStore.getState().focusTab("omp", null, WS);
    const state = useChatStore.getState();
    expect(state.active?.workspacePath).toBe(WS);
    expect(state.bySession[key].error === null).toBe(dismiss);
    expect(sessionProvider(state, state.active!)).toBe("B");
    expect(sessionLaunchModel(state, state.active!)).toBeUndefined();
    expect(ipc.sendMessage).not.toHaveBeenCalled();
    await state.resendLastUser(key);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      workspacePath: WS, providerId: "B", model: null, prompt: "first message", imagePaths: ["first.png"],
    }));
  });

  it("keeps an explicit C binding across A to B and resend", async () => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS, provider: "C", model: "c-model" };
    const key = sessionKey("omp", null, WS);
    useChatStore.setState({
      providers: { omp: "A" },
      active: tab,
      openTabs: [tab],
      bySession: {
        [key]: {
          ...EMPTY_SESSION,
          error: "CCGUI_PROVIDER_NOT_FOUND: C",
          activeProvider: "C",
          requestedModel: "c-model",
          activeModel: "c-model",
          messages: [{ role: "user", text: "retry me", ts: null }] as never,
        },
      },
    });

    await useChatStore.getState().applyDefaultProvider("omp", "B", "A");
    expect(useChatStore.getState().active).toMatchObject({ provider: "C", model: "c-model" });

    await useChatStore.getState().resendLastUser(key);
    expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ providerId: "C", model: "c-model" }));
  });

  it("drops A's cached default when a config refresh reports B after dismissal", async () => {
    await failFirstLaunch();
    useChatStore.getState().dismissSessionError(key);
    vi.mocked(ipc.getCliConfig).mockResolvedValueOnce({ omp: { current: "B", providers: {} } } as never);
    await useChatStore.getState().refreshEngines();
    await useChatStore.getState().resendLastUser(key);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      providerId: "B", model: null, prompt: "first message", imagePaths: ["first.png"],
    }));
  });

  it.each([false, true])("applies overlapping config reads in order unless a local edit intervened (edit %s)", async edit => {
    await failFirstLaunch();
    const first = Promise.withResolvers<Awaited<ReturnType<typeof ipc.getCliConfig>>>();
    const second = Promise.withResolvers<Awaited<ReturnType<typeof ipc.getCliConfig>>>();
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
    const store = useChatStore.getState();
    const older = store.refreshEngines();
    const newer = store.refreshEngines();
    try {
      if (edit) await store.applyDefaultProvider("omp", "local");
      first.resolve({ omp: { current: "B", providers: {} } } as never);
      await older;
      expect(useChatStore.getState().providers.omp).toBe(edit ? "local" : "B");
    } finally {
      first.resolve({} as never);
      second.resolve({ omp: { current: "C", providers: {} } } as never);
      await Promise.all([older, newer]);
    }
    await store.resendLastUser(key);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      providerId: edit ? "local" : "C", model: null, prompt: "first message", imagePaths: ["first.png"],
    }));
  });

  it("retargets a default-following failed pending tab", async () => {
    const tab = { engine: "omp", sessionId: null, workspacePath: WS, model: "a-model" };
    const key = sessionKey("omp", null, WS);
    useChatStore.setState({
      providers: { omp: "A" },
      active: tab,
      openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, error: "first launch failed", activeProvider: "A", requestedModel: "a-model" } },
    });

    await useChatStore.getState().applyDefaultProvider("omp", "B", "A");
    expect(useChatStore.getState().active).toMatchObject({ provider: undefined, model: undefined });
    expect(useChatStore.getState().bySession[key].activeProvider).toBeUndefined();
  });

  it("keeps refreshed B as the next provider while A remains in flight", async () => {
    const key = sessionKey("omp", "shared", WS);
    const old = meta("shared", "A", "a-model");
    const refreshed = meta("shared", "B", "b-model");
    const tab = { engine: "omp", sessionId: "shared", workspacePath: WS };
    useChatStore.setState({
      sessions: [old],
      active: tab,
      openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, streaming: true, activeProvider: "A", activeModel: "a-model", requestedModel: "a-model" } },
    });
    vi.mocked(ipc.listSessions).mockResolvedValue([refreshed]);

    await useChatStore.getState().refreshSessions();
    expect(useChatStore.getState().sessions[0].provider).toBe("B");
    expect(useChatStore.getState().bySession[key].activeProvider).toBe("A");

    useChatStore.setState({ bySession: { [key]: { ...useChatStore.getState().bySession[key], streaming: false } } });
    const state = useChatStore.getState();
    expect(sessionProvider(state, tab)).toBe("B");
    expect(sessionLaunchModel(state, tab)).toBe("b-model");
  });

  it("persists removal of stale overrides only for local unbound tabs", async () => {
    const pending = { engine: "omp", sessionId: null, workspacePath: WS, model: "a-model" };
    const remote = { ...pending, workspacePath: "/remote", model: "remote-model" };
    const bound = { ...pending, workspacePath: "/explicit", provider: "C", model: "c-model" };
    const pendingKey = sessionKey("omp", null, WS);
    useChatStore.setState({
      providers: { omp: "B" },
      active: bound,
      openTabs: [pending, remote, bound],
      workspaces: [{ path: remote.workspacePath, meta: { wsl: {} } }] as never,
      bySession: { [pendingKey]: { ...EMPTY_SESSION, activeProvider: "A" } },
    });
    await useChatStore.getState().applyDefaultProvider("omp", "B", "A");
    useChatStore.setState({ models: { omp: "b-model" } });
    const state = useChatStore.getState();
    expect(state.openTabs.map(tab => sessionLaunchModel(state, tab))).toEqual(["b-model", "remote-model", "c-model"]);
    expect(JSON.parse(localStorage.getItem(OPEN_TABS_KEY)!)).toEqual([
      { engine: "omp", sessionId: null, workspacePath: WS }, remote, bound,
    ]);
  });

  it("keeps a pick made during startup while restoring transcript updates", async () => {
    const tab = { engine: "omp", sessionId: "restoring", workspacePath: WS };
    const key = sessionKey(tab.engine, tab.sessionId, WS);
    const saved = { ...meta(tab.sessionId, "A", "m1"), modelStamp: "9007199254740992" };
    useChatStore.setState({
      sessions: [saved], active: tab, openTabs: [tab],
      bySession: { [key]: { ...EMPTY_SESSION, activeProvider: "A", requestedModel: "m1" } },
    });
    vi.mocked(ipc.listWorkspaces).mockResolvedValueOnce([{ path: WS } as never]);
    const list = Promise.withResolvers<SessionMeta[]>();
    vi.mocked(ipc.listSessions).mockReturnValueOnce(list.promise);
    const restoring = useChatStore.getState().init();
    await useChatStore.getState().setModel("omp", "m2");
    list.resolve([{ ...saved, title: "updated", modelStamp: "9007199254740993" }]);
    await restoring;
    const state = useChatStore.getState();
    expect(state.sessions[0]).toMatchObject({ title: "updated", model: "m1", modelStamp: saved.modelStamp });
    expect(state.bySession[key].localModelPick).toMatchObject({ model: "m2", baseStamp: saved.modelStamp });
    expect(state.openTabs[0].model).toBe("m2");
    expect(JSON.parse(localStorage.getItem(OPEN_TABS_KEY)!)[0].model).toBe("m2");
    await state.send("after restore", []);
    expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ providerId: "A", model: "m2" }));
  });

  it("drops a stale tab selector on an offline restore", async () => {
    const restored = { engine: "omp", sessionId: "offline", workspacePath: WS, model: "a-model" };
    const key = sessionKey("omp", "offline", WS);
    useChatStore.setState({
      sessions: [meta("offline", "B", "b-model")],
      bySession: { [key]: { ...EMPTY_SESSION, activeProvider: "B" } },
    });
    expect(sessionLaunchModel(useChatStore.getState(), restored)).toBe("b-model");
    expect(sessionLaunchModel(useChatStore.getState(), { ...restored, model: "b-model" })).toBe("b-model");

    vi.mocked(ipc.listWorkspaces).mockResolvedValue([{ path: WS } as never]);
    vi.mocked(ipc.listSessions).mockResolvedValue([meta("offline", "B", "b-model")]);
    localStorage.setItem(OPEN_TABS_KEY, JSON.stringify([restored]));
    localStorage.setItem("ccgui-next.activeSession:v1", JSON.stringify(restored));
    await useChatStore.getState().init();
    expect(useChatStore.getState().openTabs).toContainEqual(expect.objectContaining({
      sessionId: "offline",
      model: undefined,
    }));
    expect(useChatStore.getState().active?.model).toBeUndefined();
    expect(JSON.parse(localStorage.getItem(OPEN_TABS_KEY)!)[0].model).toBeUndefined();
  });
});
