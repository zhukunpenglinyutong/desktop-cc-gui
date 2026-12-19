import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "./store";
import { EMPTY_SESSION } from "./store/stream";
import { sessionKey } from "./store/persistence";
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
    getAppSettings: vi.fn(async () => ({})),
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
  vi.mocked(ipc.sendMessage).mockReset().mockResolvedValue({ runId: "retry", sessionId: null });
  vi.mocked(ipc.listSessions).mockResolvedValue([]);
  vi.mocked(ipc.listArchivedSessions).mockResolvedValue([]);
  useChatStore.setState({
    active: null,
    openTabs: [],
    activeEngine: "omp",
    providers: {},
    models: {},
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

  it("drops stale models for backgrounded unbound tabs and offline restores", async () => {
    const pending = { engine: "omp", sessionId: null, workspacePath: WS, model: "a-model" };
    useChatStore.setState({ providers: { omp: "B" }, models: { omp: "b-model" } });
    const pendingKey = sessionKey("omp", null, WS);
    useChatStore.setState({
      active: pending,
      openTabs: [pending],
      bySession: { [pendingKey]: { ...EMPTY_SESSION, error: "first launch failed", activeProvider: "A" } },
    });
    await useChatStore.getState().applyDefaultProvider("omp", "B", "A");
    useChatStore.setState({ models: { omp: "b-model" } });
    expect(sessionLaunchModel(useChatStore.getState(), useChatStore.getState().active!)).toBe("b-model");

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
    localStorage.setItem("ccgui-next.openTabs:v1", JSON.stringify([restored]));
    await useChatStore.getState().init();
    expect(useChatStore.getState().openTabs).toContainEqual(expect.objectContaining({
      sessionId: "offline",
      model: undefined,
    }));
  });
});
