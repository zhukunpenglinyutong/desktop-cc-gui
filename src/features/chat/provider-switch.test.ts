import { beforeEach, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { PSEUDO_LOCAL } from "@/features/settings/providers";
import { useChatStore } from "./store";
import { sessionProvider, sessionSelection } from "./store/selection";
import { EMPTY_SESSION, flushPendingStreams } from "./store/stream";
import { handleEngineEvents, optimisticMeta, settledRuns } from "./store/engine-events";
import { runRouting } from "./store/stream";
import { readPersistedTabs, readWorkspaceModels } from "./store/persistence";

vi.mock("@/lib/ipc", () => ({ ipc: {
  setCurrentProvider: vi.fn(async () => {}),
  interruptSession: vi.fn(async () => true),
  rememberSessionProvider: vi.fn(async () => {}),
  sendMessage: vi.fn(),
  getAppSettings: vi.fn(async () => ({ defaultModels: {} })),
  updateAppSettings: vi.fn(async () => {}),
  rememberSessionModel: vi.fn(async () => {}),
  loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
  listPlanReviews: vi.fn(async () => []),
  rescanSessions: vi.fn(async () => {}),
} }));

const tab = { engine: "codex", sessionId: null, workspacePath: "/ws", provider: "old" };
const appSettings = (defaultModels: Record<string, string>): Awaited<ReturnType<typeof ipc.getAppSettings>> => ({
  theme: "system",
  titlebar: "native",
  workspaceGroups: [],
  workspaceAliases: {},
  archivedWorkspaces: [],
  language: "en",
  claudeBin: null,
  kimiBin: null,
  grokBin: null,
  codexBin: null,
  piBin: null,
  ompBin: null,
  dshBin: null,
  agyBin: null,
  opencodeBin: null,
  qoderBin: null,
  qoderCnBin: null,
  minimaxBin: null,
  codebuddyBin: null,
  defaultModels,
  customModels: {},
  defaultEfforts: {},
  sidebarThreadLimit: 5,
  fontFamily: "",
  fontFile: "",
  uiFontSize: 14,
  contentFontSize: 14,
  codeFontSize: 13,
  uiFontWeight: "standard",
  codeFontFamily: "",
  codeFontFile: "",
  composerSendShortcut: "enter",
  terminalShellPath: null,
  systemProxyEnabled: false,
  systemProxyUrl: null,
});

beforeEach(() => {
  vi.resetAllMocks();
  localStorage.clear();
  runRouting.clear();
  settledRuns.clear();
  useChatStore.setState({
    active: tab, openTabs: [tab], providers: { codex: "old" }, actionError: null,
    bySession: {}, sessions: [], models: {}, streamingByKey: {}, drafts: {}, workspaces: [],
    workspaceModels: {}, activeEngine: "codex", engines: [],
    refreshSessionUsage: vi.fn(async () => {}),
  });
});

it("preserves the old selection when the backend refuses a channel switch", async () => {
  vi.mocked(ipc.setCurrentProvider).mockRejectedValueOnce("migration conflict");
  await useChatStore.getState().setProvider("codex", "new");
  expect(useChatStore.getState().providers.codex).toBe("old");
  expect(useChatStore.getState().active?.provider).toBe("old");
  expect(useChatStore.getState().actionError).toBe("migration conflict");
});

it("does not stamp a different tab after a delayed successful switch", async () => {
  let resolve!: () => void;
  vi.mocked(ipc.setCurrentProvider).mockImplementationOnce(() => new Promise<void>((done) => { resolve = done; }));
  const pending = useChatStore.getState().setProvider("codex", "new");
  expect(useChatStore.getState().providers.codex).toBe("old");
  const other = { ...tab, workspacePath: "/other", provider: "other" };
  useChatStore.setState({ active: other, openTabs: [tab, other] });
  resolve();
  await pending;
  expect(useChatStore.getState().providers.codex).toBe("new");
  expect(useChatStore.getState().active?.provider).toBe("other");
});

it("uses the new channel's default on an explicit switch without taking it from another tab", async () => {
  const native = { ...tab, sessionId: "native", model: "relay-model" };
  useChatStore.setState({
    active: native, openTabs: [native], providers: { codex: "old" }, models: { codex: "relay-model" },
    bySession: { "codex/native": { ...EMPTY_SESSION, activeProvider: "old", activeModel: "relay-model" } },
  });
  await useChatStore.getState().setProvider("codex", PSEUDO_LOCAL);
  const state = useChatStore.getState();
  expect(state.models.codex).toBe("relay-model");
  expect(sessionSelection(state, "codex", "native", "/ws")).toEqual({ model: null, provider: null });
  expect(state.bySession["codex/native"].activeModel).toBe("");
});

it.each([false, true])("sends with the new Codex channel default without a whitelist (reopen=%s)", async (reopen) => {
  const sessionId = "reopened";
  const workspacePath = tab.workspacePath;
  const key = `codex/${sessionId}`;
  const native = { engine: "codex", sessionId, workspacePath, model: "a-model" };
  useChatStore.setState({
    active: native, openTabs: [native], providers: { codex: "channel-a" },
    sessions: [{
      ...optimisticMeta("codex", sessionId, workspacePath, "existing"),
      provider: "channel-a", model: "a-model",
    }],
    bySession: {
      [key]: {
        ...EMPTY_SESSION,
        activeProvider: "channel-a",
        activeModel: "a-model", requestedModel: "a-requested",
        messages: [{ role: "assistant", text: "previous reply", ts: "", model: "a-model", seq: 1 }],
      },
    },
    refreshSessionUsage: vi.fn(async () => {}),
  });
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "reopened-run", sessionId });

  await useChatStore.getState().setProvider("codex", "channel-b");
  expect(ipc.rememberSessionProvider).toHaveBeenCalledExactlyOnceWith("codex", sessionId, "channel-b", true);
  expect(useChatStore.getState().sessions[0]).toMatchObject({ provider: "channel-b", model: "" });
  if (reopen) {
    useChatStore.getState().closeTab("codex", sessionId, workspacePath);
    await useChatStore.getState().selectSession("codex", sessionId, workspacePath);
  }
  await useChatStore.getState().send("continue", []);

  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
    sessionId, providerId: "channel-b", model: null,
  }));
});

it("does not retry a send on another account when its bound provider was deleted", async () => {
  const deleted = "8ceb5a82-f714-42c2-868f-1fa779fe22b8";
  const native = { ...tab, sessionId: "native", model: "" };
  const error = `CCGUI_PROVIDER_NOT_FOUND: ${deleted}`;
  vi.mocked(ipc.sendMessage).mockRejectedValueOnce(error);
  useChatStore.setState({
    active: native, openTabs: [native], providers: { codex: "backup" }, models: { codex: "backup-model" },
    bySession: { "codex/native": { ...EMPTY_SESSION, activeProvider: deleted } },
    refreshSessionUsage: vi.fn(async () => {}),
  });

  await useChatStore.getState().send("hello", []);
  expect(ipc.sendMessage).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ providerId: deleted, model: null }));
  expect(ipc.rememberSessionProvider).not.toHaveBeenCalled();
  const state = useChatStore.getState();
  expect(state.bySession["codex/native"].error).toBe(i18n.t("chat.channelMissing", { id: deleted }));
  expect(sessionProvider(state, native)).toBe(deleted);
});

it("retargeting a pending tab drops the previous engine's channel and keeps the draft", () => {
  const pending = { ...tab, engine: "claude", provider: "shared-id" };
  const sourceKey = "new:claude:/ws";
  const targetKey = "new:codex:/ws";
  useChatStore.setState({
    active: pending, activeEngine: "claude", openTabs: [pending],
    providers: { claude: "shared-id", codex: "codex-default" },
    bySession: { [sourceKey]: { ...EMPTY_SESSION, activeProvider: "shared-id", activeModel: "old-model" } },
    drafts: { [sourceKey]: "Keep this draft" },
  });

  useChatStore.getState().setActiveEngine("codex");
  const state = useChatStore.getState();
  expect(state.active?.provider).toBeUndefined();
  expect(state.bySession[targetKey].activeProvider).toBeUndefined();
  expect(state.bySession[targetKey].activeModel).toBeUndefined();
  expect(state.drafts[targetKey]).toBe("Keep this draft");
  expect(sessionProvider(state, state.active!)).toBe("codex-default");
});

it("retargeting after a failed first launch drops the old engine request model", () => {
  const pending = { ...tab, engine: "claude", provider: "shared-id" };
  const sourceKey = "new:claude:/ws";
  const targetKey = "new:codex:/ws";
  useChatStore.setState({
    active: pending, activeEngine: "claude", openTabs: [pending],
    providers: { claude: "shared-id", codex: "codex-default" },
    models: { codex: "codex-model" },
    bySession: { [sourceKey]: { ...EMPTY_SESSION, requestedModel: "claude-model", activeModel: "served-claude-model" } },
  });

  useChatStore.getState().setActiveEngine("codex");
  const state = useChatStore.getState();
  expect(state.bySession[targetKey]).toMatchObject({
    requestedModel: undefined,
    reportedModel: undefined,
    activeModel: undefined,
  });
  expect(sessionSelection(state, "codex", null, "/ws")).toEqual({
    provider: "codex-default", model: "codex-model",
  });
});

it("a settings default change clears the old default model without rerouting a bound tab", async () => {
  const native = { ...tab, sessionId: "native", model: "relay-model" };
  useChatStore.setState({
    active: native, openTabs: [native], providers: { codex: "old" },
    models: { codex: "relay-model", claude: "opus" },
    bySession: { "codex/native": { ...EMPTY_SESSION, activeProvider: "old", activeModel: "relay-model" } },
  });
  await useChatStore.getState().applyDefaultProvider("codex", "new", "old");
  const state = useChatStore.getState();
  expect(state.providers.codex).toBe("new");
  expect(state.models).toEqual({ claude: "opus" });
  expect(sessionSelection(state, "codex", "native", "/ws"))
    .toEqual({ provider: "old", model: "relay-model" });
});

it("applies a default channel change before its settings write can finish", async () => {
  const native = { ...tab, sessionId: "native" };
  let finishRead!: (value: Awaited<ReturnType<typeof ipc.getAppSettings>>) => void;
  useChatStore.setState({
    active: native, openTabs: [native], providers: { codex: "old" },
    models: { codex: "old-model" },
  });
  vi.mocked(ipc.getAppSettings).mockImplementationOnce(() => new Promise((resolve) => { finishRead = resolve; }));

  const applying = useChatStore.getState().applyDefaultProvider("codex", "new", "old");
  expect(useChatStore.getState().providers.codex).toBe("new");
  expect(useChatStore.getState().models.codex).toBeUndefined();
  finishRead(appSettings({ codex: "old-model" }));
  await applying;
});

it("keeps a pending tab's model scoped to its original channel after the default changes", async () => {
  const pending = { ...tab, provider: undefined };
  useChatStore.setState({ active: pending, openTabs: [pending] });
  await useChatStore.getState().setModel("codex", "old-model");
  expect(useChatStore.getState().active?.provider).toBe("old");

  await useChatStore.getState().applyDefaultProvider("codex", "new", "old");
  await useChatStore.getState().setModel("codex", "another-old-model");
  const state = useChatStore.getState();
  expect(state.models.codex).toBeUndefined();
  expect(sessionSelection(state, "codex", null, "/ws")).toEqual({
    provider: "old", model: "another-old-model",
  });
});

it("keeps a remote model pick out of local defaults even through the store API", async () => {
  useChatStore.setState({ models: { codex: "local-choice" }, workspaces: [{ path: "/ws", meta: { wsl: { distro: "Ubuntu" } } }] as never });
  await useChatStore.getState().setModel("codex", "remote-choice");
  expect(useChatStore.getState().models.codex).toBe("local-choice");
  expect(useChatStore.getState().active?.model).toBe("remote-choice");
  const local = { ...tab, workspacePath: "/local", model: undefined };
  useChatStore.setState({ active: local, openTabs: [local], refreshSessionUsage: vi.fn(async () => {}) });
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "local-run", sessionId: null });
  await useChatStore.getState().send("local", []);
  expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ model: "local-choice" }));
});

it("does not implicitly bind a remote workspace to the local default channel", async () => {
  const remoteTab = { ...tab, provider: undefined };
  useChatStore.setState({
    active: remoteTab, openTabs: [remoteTab],
    providers: { codex: "local-channel" },
    workspaces: [{ path: "/ws", meta: { wsl: { distro: "Ubuntu" } } }] as never,
    refreshSessionUsage: vi.fn(async () => {}),
  });
  expect(sessionProvider(useChatStore.getState(), remoteTab)).toBeUndefined();
  expect(sessionSelection(useChatStore.getState(), "codex", null, "/ws")).toEqual({
    provider: null, model: null,
  });
  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "remote-run", sessionId: null });
  await useChatStore.getState().send("remote", []);
  expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
    workspacePath: "/ws", providerId: null, model: null,
  }));
});


function eventDeps() {
  return { set: useChatStore.setState, get: useChatStore.getState,
    drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(),
    upsertSessionMeta: vi.fn(), refreshSessionUsage: vi.fn(async () => {}) };
}

it.each([false, true])("keeps consecutive request channels A,A unless the session explicitly switches to B (%s)", async (explicit) => {
  const native = { ...tab, sessionId: "bound", provider: undefined };
  useChatStore.setState({ active: native, openTabs: [native],
    bySession: { "codex/bound": { ...EMPTY_SESSION, activeProvider: "A" } },
    providers: { codex: "A" } });
  vi.mocked(ipc.sendMessage).mockImplementation(async (request) => ({ runId: request.runId!, sessionId: "bound" }));
  await useChatStore.getState().send("first", []);
  const first = vi.mocked(ipc.sendMessage).mock.calls[0][0];
  handleEngineEvents([{ engine: "codex", runId: first.runId!, sessionId: "bound", seq: 1, kind: "done", data: {} }], eventDeps());
  await useChatStore.getState().applyDefaultProvider("codex", "B");
  if (explicit) await useChatStore.getState().setProvider("codex", "B");
  await useChatStore.getState().send("second", []);
  expect(vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.providerId)).toEqual(explicit ? ["A", "B"] : ["A", "A"]);
});

it.each([true, false])("binds the first actual channel on an unbound existing session when the default changes before acknowledgement (session event first: %s)", async (eventFirst) => {
  const native = { ...tab, sessionId: "legacy-unbound", provider: undefined };
  const key = "codex/legacy-unbound";
  useChatStore.setState({
    active: native,
    openTabs: [native],
    providers: { codex: "A" },
    bySession: { [key]: { ...EMPTY_SESSION } },
    refreshSessionUsage: vi.fn(async () => {}),
  });
  const response = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(response.promise);
  const firstSend = useChatStore.getState().send("first on A", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const firstRequest = vi.mocked(ipc.sendMessage).mock.calls[0][0];
  expect(firstRequest.providerId).toBe("A");

  await useChatStore.getState().applyDefaultProvider("codex", "B");
  const sessionEvent = [{
    engine: "codex", runId: firstRequest.runId!, sessionId: null,
    seq: 1, kind: "session" as const, data: native.sessionId,
  }];
  if (eventFirst) handleEngineEvents(sessionEvent, eventDeps());
  response.resolve({ runId: firstRequest.runId!, sessionId: native.sessionId });
  await firstSend;
  if (!eventFirst) handleEngineEvents(sessionEvent, eventDeps());
  expect(useChatStore.getState().bySession[key].activeProvider).toBe("A");
  handleEngineEvents([{
    engine: "codex", runId: firstRequest.runId!, sessionId: native.sessionId,
    seq: 2, kind: "done", data: {},
  }], eventDeps());

  vi.mocked(ipc.sendMessage).mockImplementationOnce(async (request) => ({
    runId: request.runId!,
    sessionId: native.sessionId,
  }));
  await useChatStore.getState().send("second on A", []);

  expect(vi.mocked(ipc.sendMessage).mock.calls.map(([request]) => request.providerId)).toEqual(["A", "A"]);
});

it.each([false, true])("clears a pending tab's old model before settings persistence and after reopen (%s)", async (reopen) => {
  const pending = { ...tab, model: "A-model" };
  useChatStore.setState({ active: pending, openTabs: [pending], models: { codex: "A-model" },
    bySession: { "new:codex:/ws": { ...EMPTY_SESSION, requestedModel: "A-model", activeModel: "A-alias" } } });
  const settings = Promise.withResolvers<Awaited<ReturnType<typeof ipc.getAppSettings>>>();
  vi.mocked(ipc.getAppSettings).mockReturnValueOnce(settings.promise);
  const switching = useChatStore.getState().setProvider("codex", "B");
  await vi.waitFor(() => expect(useChatStore.getState().active?.provider).toBe("B"));
  if (reopen) {
    const saved = readPersistedTabs();
    expect(saved[0]).toMatchObject({ provider: "B", model: "" });
    useChatStore.getState().closeTab("codex", null, "/ws");
    const restored = readPersistedTabs();
    expect(restored).toEqual([]);
    // Restore the saved selection as a fresh renderer would.
    useChatStore.setState({ active: saved[0], openTabs: saved, bySession: {} });
  }
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async (request) => ({ runId: request.runId!, sessionId: null }));
  await useChatStore.getState().send("immediate", []);
  expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({ providerId: "B", model: null }));
  settings.resolve(appSettings({ codex: "A-model" }));
  await switching;
});

it("persists remote choices by workspace and engine across retargets and reloads", async () => {
  useChatStore.setState({ workspaces: [{ path: "/ws", meta: { wsl: {} } }, { path: "/other", meta: { wsl: {} } }] as never,
    providers: { codex: "local", claude: "local-claude" }, models: { codex: "local-model" } });
  await useChatStore.getState().setModel("claude", "remote-claude", false);
  useChatStore.getState().setActiveEngine("claude");
  expect(sessionSelection(useChatStore.getState(), "claude", null, "/ws").model).toBe("remote-claude");
  await useChatStore.getState().setModel("codex", "remote-codex", false);
  useChatStore.getState().setActiveEngine("codex");
  expect(sessionSelection(useChatStore.getState(), "codex", null, "/ws").model).toBe("remote-codex");
  useChatStore.setState({ workspaceModels: readWorkspaceModels() });
  expect(sessionSelection(useChatStore.getState(), "claude", null, "/ws").model).toBe("remote-claude");
  expect(sessionSelection(useChatStore.getState(), "codex", null, "/other")).toEqual({ provider: null, model: null });
  expect(useChatStore.getState().models).toEqual({ codex: "local-model" });
  expect(ipc.updateAppSettings).not.toHaveBeenCalled();
});

it("clears requested and reported models after an actual first launch failure and engine switch", async () => {
  const pending = { ...tab, engine: "claude", model: "claude-model" };
  useChatStore.setState({ active: pending, openTabs: [pending], activeEngine: "claude",
    models: { codex: "codex-model" }, providers: { codex: "codex-channel" } });
  vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("launch failed"));
  await useChatStore.getState().send("first", []);
  expect(useChatStore.getState().bySession["new:claude:/ws"].error).toContain("launch failed");
  useChatStore.getState().setActiveEngine("codex");
  expect(useChatStore.getState().bySession["new:codex:/ws"]).toMatchObject({ requestedModel: undefined, reportedModel: undefined, activeModel: undefined });
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async (request) => ({ runId: request.runId!, sessionId: null }));
  await useChatStore.getState().send("next engine", []);
  expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ engine: "codex", model: "codex-model" }));
});

it("clears a failed first round before retrying after the default channel changes", async () => {
  const pending = { ...tab, provider: undefined };
  useChatStore.setState({
    active: pending,
    openTabs: [pending],
    providers: { codex: "channel-a" },
    models: { codex: "a-model" },
    bySession: {
      "new:codex:/ws": { ...EMPTY_SESSION },
    },
  });
  vi.mocked(ipc.sendMessage).mockRejectedValueOnce(new Error("launch failed"));
  await useChatStore.getState().send("first", []);
  expect(ipc.sendMessage).toHaveBeenCalledWith(expect.objectContaining({
    providerId: "channel-a", model: "a-model",
  }));
  expect(useChatStore.getState().bySession["new:codex:/ws"]).toMatchObject({
    error: "launch failed", requestedModel: "a-model", streaming: false,
  });

  await useChatStore.getState().applyDefaultProvider("codex", "channel-b", "channel-a");
  expect(sessionSelection(useChatStore.getState(), "codex", null, "/ws")).toEqual({
    provider: "channel-b", model: null,
  });
  expect(useChatStore.getState().bySession["new:codex:/ws"]).toMatchObject({
    activeModel: undefined,
    requestedModel: undefined,
    reportedModel: undefined,
  });

  vi.mocked(ipc.sendMessage).mockResolvedValueOnce({ runId: "retry", sessionId: null });
  await useChatStore.getState().send("retry", []);
  expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({
    providerId: "channel-b",
    model: null,
  }));
});

it.each(["session event", "launch response"])("does not bind a late %s from channel A to the pending tab switched to B", async (first) => {
  const response = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(response.promise);
  const firstSend = useChatStore.getState().send("first on A", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  await useChatStore.getState().setProvider("codex", "B");
  useChatStore.setState({ drafts: { "new:codex:/ws": "B draft" } });
  if (first === "session event") handleEngineEvents([{ engine: "codex", runId, sessionId: null, seq: 1, kind: "session", data: "A-session" }], eventDeps());
  response.resolve({ runId, sessionId: "A-session" });
  await firstSend;
  if (first === "launch response") handleEngineEvents([{ engine: "codex", runId, sessionId: null, seq: 1, kind: "session", data: "A-session" }], eventDeps());
  expect(useChatStore.getState().active).toMatchObject({ sessionId: null, provider: "B", model: "" });
  expect(useChatStore.getState().openTabs).toHaveLength(1);
  expect(useChatStore.getState().drafts["new:codex:/ws"]).toBe("B draft");
  expect(useChatStore.getState().bySession["codex/A-session"].activeProvider).toBe("old");
  expect(ipc.rememberSessionProvider).toHaveBeenCalledWith("codex", "A-session", "old");
  expect(ipc.rememberSessionProvider).not.toHaveBeenCalledWith("codex", "A-session", "B");
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async (request) => ({ runId: request.runId!, sessionId: null }));
  await useChatStore.getState().send("next on B", []);
  expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ sessionId: null, providerId: "B", model: null }));
});

it.each(["session event", "launch response"])("does not let a stopped A run adopt the B retry when its %s arrives", async (first) => {
  useChatStore.setState({
    active: { ...tab, provider: "A" },
    openTabs: [{ ...tab, provider: "A" }],
    providers: { codex: "A" },
  });
  const oldResponse = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(oldResponse.promise);
  const oldSending = useChatStore.getState().send("first on A", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const oldRequest = vi.mocked(ipc.sendMessage).mock.calls[0][0];
  expect(oldRequest.providerId).toBe("A");

  await useChatStore.getState().interrupt({ ...tab, provider: "A" });
  const oldRouteKey = Object.keys(useChatStore.getState().bySession).find((candidate) =>
    useChatStore.getState().bySession[candidate]?.pendingRunId === oldRequest.runId,
  )!;
  expect(useChatStore.getState().bySession[oldRouteKey]).toMatchObject({ interrupted: true, activeProvider: "A" });
  await useChatStore.getState().setProvider("codex", "B");
  const newResponse = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(newResponse.promise);
  const newSending = useChatStore.getState().send("retry on B", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
  const newRequest = vi.mocked(ipc.sendMessage).mock.calls[1][0];
  expect(newRequest).toMatchObject({ providerId: "B", sessionId: null });

  if (first === "session event") {
    handleEngineEvents([{
      engine: "codex", runId: oldRequest.runId!, sessionId: null,
      seq: 1, kind: "session", data: "old-A-session",
    }], eventDeps());
  }
  oldResponse.resolve({ runId: oldRequest.runId!, sessionId: "old-A-session" });
  await oldSending;
  if (first === "launch response") {
    handleEngineEvents([{
      engine: "codex", runId: oldRequest.runId!, sessionId: null,
      seq: 1, kind: "session", data: "old-A-session",
    }], eventDeps());
  }

  expect(useChatStore.getState().active).toMatchObject({ sessionId: null, provider: "B" });
  expect(useChatStore.getState().openTabs).toHaveLength(1);
  expect(useChatStore.getState().bySession["codex/old-A-session"]?.activeProvider).toBe("A");
  expect(useChatStore.getState().bySession["new:codex:/ws"]?.messages.map((message) => message.text)).toContain("retry on B");

  newResponse.resolve({ runId: newRequest.runId!, sessionId: null });
  await newSending;
  expect(useChatStore.getState().active).toMatchObject({ sessionId: null, provider: "B" });
});

it("applies a channel switch to the native session when its id arrives during the config write", async () => {
  const response = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(response.promise);
  const sending = useChatStore.getState().send("A turn", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const configWrite = Promise.withResolvers<void>();
  vi.mocked(ipc.setCurrentProvider).mockReturnValueOnce(configWrite.promise);
  const switching = useChatStore.getState().setProvider("codex", "B");
  handleEngineEvents([{ engine: "codex", runId, sessionId: null, seq: 1, kind: "session", data: "native-race" }], eventDeps());
  configWrite.resolve();
  await switching;
  response.resolve({ runId, sessionId: "native-race" });
  await sending;
  expect(sessionSelection(useChatStore.getState(), "codex", "native-race", "/ws")).toEqual({ provider: "B", model: null });
  expect(ipc.rememberSessionProvider).toHaveBeenLastCalledWith("codex", "native-race", "B", true);
});

it.each(["session event", "launch response"])("does not let a late %s adopt a tab closed and recreated at the same key", async (first) => {
  const response = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(response.promise);
  const sending = useChatStore.getState().send("old tab", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const runId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  useChatStore.getState().closeTab("codex", null, "/ws");
  useChatStore.getState().startNewChat("/ws");
  await useChatStore.getState().setModel("codex", "replacement-model", false);
  if (first === "session event") handleEngineEvents([{ engine: "codex", runId, sessionId: null, seq: 1, kind: "session", data: "closed-native" }], eventDeps());
  response.resolve({ runId, sessionId: "closed-native" });
  await sending;
  if (first === "launch response") handleEngineEvents([{ engine: "codex", runId, sessionId: null, seq: 1, kind: "session", data: "closed-native" }], eventDeps());
  expect(useChatStore.getState().active).toMatchObject({ sessionId: null, model: "replacement-model" });
  expect(useChatStore.getState().bySession["codex/closed-native"].messages[0].text).toBe("old tab");
});

it.each([
  { order: "session event before launch response", eventFirst: true, responseSessionId: "A-native" },
  { order: "session event before launch response without id", eventFirst: true, responseSessionId: null },
  { order: "launch response before session event", eventFirst: false, responseSessionId: "A-native" },
  { order: "launch response without id before session event", eventFirst: false, responseSessionId: null },
].flatMap((scenario) => [false, true].map((reopen) => ({ ...scenario, reopen }))))("moves the detached A run to its native key when $order (reopen B: $reopen)", async ({ eventFirst, responseSessionId, reopen }) => {
  await useChatStore.getState().setModel("codex", "A-model", false);
  const response = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(response.promise);
  const sending = useChatStore.getState().send("A request", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const requestA = vi.mocked(ipc.sendMessage).mock.calls[0][0];
  const runId = requestA.runId!;
  expect(requestA).toMatchObject({ sessionId: null, providerId: "old", model: "A-model" });

  await useChatStore.getState().setProvider("codex", "B");
  if (reopen) {
    useChatStore.getState().closeTab("codex", null, "/ws");
    useChatStore.getState().startNewChat("/ws");
    await useChatStore.getState().setProvider("codex", "B");
  }
  await useChatStore.getState().setModel("codex", "B-model", false);
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async (request) => ({ runId: request.runId!, sessionId: null }));
  await useChatStore.getState().send("B request", []);
  const requestB = vi.mocked(ipc.sendMessage).mock.calls.at(-1)![0];
  expect(requestB).toMatchObject({ sessionId: null, providerId: "B", model: "B-model" });
  useChatStore.setState({ drafts: { "new:codex:/ws": "B draft" } });
  handleEngineEvents([{ engine: "codex", runId, sessionId: null, seq: 0, kind: "delta", data: "A prefix" }], eventDeps());
  const nativeKey = "codex/A-native";
  const sessionEvent = [{ engine: "codex", runId, sessionId: null, seq: 1, kind: "session" as const, data: "A-native" }];
  if (eventFirst) handleEngineEvents(sessionEvent, eventDeps());
  response.resolve({ runId, sessionId: responseSessionId });
  await sending;
  if (!eventFirst) handleEngineEvents(sessionEvent, eventDeps());
  handleEngineEvents([{ engine: "codex", runId, sessionId: null, seq: 2, kind: "delta", data: " A suffix" }], eventDeps());
  flushPendingStreams(useChatStore.setState);

  const state = useChatStore.getState();
  expect(runRouting.get(runId)).toBe(nativeKey);
  expect(state.bySession[nativeKey]?.messages.map((message) => message.text)).toContain("A request");
  expect(state.bySession[nativeKey]?.messages.map((message) => message.text)).toContain("A prefix A suffix");
  expect(state.bySession[`launch:${runId}:new:codex:/ws`]).toBeUndefined();
  expect(state.active).toMatchObject({ sessionId: null, provider: "B", model: "B-model" });
  expect(state.openTabs).toHaveLength(1);
  expect(state.drafts["new:codex:/ws"]).toBe("B draft");
  expect(state.bySession[nativeKey]).toMatchObject({ activeProvider: "old", streaming: true });
  expect(state.streamingByKey[nativeKey]).toBe(true);
  expect(sessionSelection(state, "codex", "A-native", "/ws")).toEqual({ provider: "old", model: "A-model" });
  expect(sessionSelection(state, "codex", null, "/ws")).toEqual({ provider: "B", model: "B-model" });

  expect(state.bySession["new:codex:/ws"].messages.map((message) => message.text)).toEqual(["B request"]);
  expect(runRouting.get(runId)).toBe(nativeKey);
  handleEngineEvents([{ engine: "codex", runId, sessionId: "A-native", seq: 3, kind: "done", data: {} }], eventDeps());
  expect(useChatStore.getState().bySession["new:codex:/ws"].streaming).toBe(true);
  await useChatStore.getState().selectSession("codex", "A-native", "/ws");
  vi.mocked(ipc.sendMessage).mockImplementationOnce(async (request) => ({ runId: request.runId!, sessionId: "A-native" }));
  await useChatStore.getState().send("A continuation", []);
  expect(ipc.sendMessage).toHaveBeenLastCalledWith(expect.objectContaining({ sessionId: "A-native", providerId: "old", model: "A-model" }));
});

it.each(["session event", "launch response"])("does not move a same-channel Grok retry to an old stopped run's session when its late %s arrives", async (first) => {
  useChatStore.setState({
    active: { ...tab, provider: "Grok" },
    openTabs: [{ ...tab, provider: "Grok" }],
    providers: { codex: "Grok" },
  });
  const oldResponse = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(oldResponse.promise);
  const oldSending = useChatStore.getState().send("first on Grok", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const oldRequest = vi.mocked(ipc.sendMessage).mock.calls[0][0];
  expect(oldRequest.providerId).toBe("Grok");

  await useChatStore.getState().interrupt({ ...tab, provider: "Grok" });
  const retryResponse = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(retryResponse.promise);
  const retrySending = useChatStore.getState().send("retry on Grok", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
  const retryRequest = vi.mocked(ipc.sendMessage).mock.calls[1][0];
  expect(retryRequest).toMatchObject({ providerId: "Grok", sessionId: null });

  if (first === "session event") {
    handleEngineEvents([{
      engine: "codex", runId: oldRequest.runId!, sessionId: null,
      seq: 1, kind: "session", data: "old-grok-session",
    }], eventDeps());
  }
  oldResponse.resolve({ runId: oldRequest.runId!, sessionId: "old-grok-session" });
  await oldSending;
  if (first === "launch response") {
    handleEngineEvents([{
      engine: "codex", runId: oldRequest.runId!, sessionId: null,
      seq: 1, kind: "session", data: "old-grok-session",
    }], eventDeps());
  }

  expect(useChatStore.getState().active).toMatchObject({ sessionId: null, provider: "Grok" });
  expect(useChatStore.getState().openTabs).toHaveLength(1);
  expect(useChatStore.getState().bySession["new:codex:/ws"]?.messages.map((message) => message.text)).toEqual(["retry on Grok"]);
  expect(useChatStore.getState().bySession["codex/old-grok-session"]?.messages.map((message) => message.text)).toEqual(["first on Grok"]);

  retryResponse.resolve({ runId: retryRequest.runId!, sessionId: null });
  await retrySending;
  expect(useChatStore.getState().active).toMatchObject({ sessionId: null, provider: "Grok" });
});

it.each([false, true].flatMap((stopPending) => [false, true].flatMap((retryAdopted) =>
  ["session event", "launch response"].map((first) => ({ stopPending, retryAdopted, first })),
)))("keeps a same-channel retry isolated after $first (stop pending: $stopPending, retry adopted: $retryAdopted)", async ({ stopPending, retryAdopted, first }) => {
  const pendingKey = "new:codex:/ws";
  const oldResponse = Promise.withResolvers<{ runId: string; sessionId: string }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(oldResponse.promise);
  const oldSending = useChatStore.getState().send("stopped turn", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(1));
  const oldRunId = vi.mocked(ipc.sendMessage).mock.calls[0][0].runId!;
  const stopAck = Promise.withResolvers<boolean>();
  if (stopPending) vi.mocked(ipc.interruptSession).mockReturnValueOnce(stopAck.promise);
  const stopping = useChatStore.getState().interrupt();
  if (!stopPending) await stopping;
  // Stop retains the transcript until a replacement actually starts.
  expect(useChatStore.getState().bySession[pendingKey].messages.map((row) => row.text)).toEqual(["stopped turn"]);
  const queue = [{ id: "queued", text: "queued turn", images: [], queuedAt: 1 }];
  useChatStore.setState((s) => ({
    bySession: { ...s.bySession, [pendingKey]: { ...s.bySession[pendingKey], queue } },
    drafts: { [pendingKey]: "next draft" },
  }));
  const retryResponse = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
  vi.mocked(ipc.sendMessage).mockReturnValueOnce(retryResponse.promise);
  const retrySending = useChatStore.getState().send("replacement turn", []);
  await vi.waitFor(() => expect(ipc.sendMessage).toHaveBeenCalledTimes(2));
  const retryRunId = vi.mocked(ipc.sendMessage).mock.calls[1][0].runId!;
  const detachedKey = "launch:" + oldRunId + ":" + pendingKey;
  expect(useChatStore.getState().bySession[detachedKey]?.messages.map((row) => row.text)).toEqual(["stopped turn"]);
  expect(useChatStore.getState().bySession[detachedKey]?.queue).toEqual([]);
  if (retryAdopted) {
    retryResponse.resolve({ runId: retryRunId, sessionId: "retry-native" });
    await retrySending;
  }
  const retryKey = retryAdopted ? "codex/retry-native" : pendingKey;
  const assertRetry = () => {
    const state = useChatStore.getState();
    expect(state.active).toMatchObject({ sessionId: retryAdopted ? "retry-native" : null, launchId: retryRunId });
    expect(state.openTabs).toHaveLength(1);
    expect(state.bySession[retryKey]?.messages.map((row) => row.text)).toEqual(["replacement turn"]);
    expect(state.bySession[retryKey]).toMatchObject({ activeRunId: retryRunId, streaming: true, interrupted: false, queue });
    expect(state.bySession[retryKey]?.settledRunIds ?? []).not.toContain(oldRunId);
    expect(state.streamingByKey[retryKey]).toBe(true);
    expect(state.drafts[retryKey]).toBe("next draft");
    if (retryAdopted) expect(state.bySession[pendingKey]).toBeUndefined();
  };
  const sessionEvent = [{ engine: "codex", runId: oldRunId, sessionId: null, seq: 1, kind: "session" as const, data: "stopped-native" }];
  if (first === "session event") {
    handleEngineEvents(sessionEvent, eventDeps());
    assertRetry();
    if (stopPending) expect(useChatStore.getState().bySession["codex/stopped-native"]?.messages.map((row) => row.text)).toEqual(["stopped turn"]);
  }
  oldResponse.resolve({ runId: oldRunId, sessionId: "stopped-native" });
  await oldSending;
  assertRetry();
  handleEngineEvents([...sessionEvent, { ...sessionEvent[0], seq: 2, kind: "done", data: {} }], eventDeps());
  assertRetry();
  stopAck.resolve(true);
  await stopping;
  assertRetry();
  expect(useChatStore.getState().bySession["codex/stopped-native"]?.messages.map((row) => row.text)).toEqual(["stopped turn"]);
  expect(useChatStore.getState().bySession[detachedKey]).toBeUndefined();
  expect(ipc.interruptSession).toHaveBeenCalledWith(oldRunId);
  expect(ipc.interruptSession).not.toHaveBeenCalledWith(retryRunId);
  if (!retryAdopted) {
    retryResponse.resolve({ runId: retryRunId, sessionId: null });
    await retrySending;
  }
});
