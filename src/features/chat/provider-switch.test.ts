import { beforeEach, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { PSEUDO_LOCAL } from "@/features/settings/providers";
import { useChatStore } from "./store";
import { resolveLaunchModel, resolveSessionProvider } from "./store/stream";

vi.mock("@/lib/ipc", () => ({ ipc: {
  setCurrentProvider: vi.fn(async () => {}),
  rememberSessionSelection: vi.fn(async () => {}),
  rememberSessionProvider: vi.fn(async () => {}),
  rememberSessionModel: vi.fn(async () => {}),
  getAppSettings: vi.fn(async () => ({ defaultModels: {} })),
  updateAppSettings: vi.fn(async () => {}),
} }));

const tab = { engine: "codex", sessionId: null, workspacePath: "/ws", provider: "old" };
beforeEach(() => {
  vi.resetAllMocks();
  useChatStore.setState({ active: tab, openTabs: [tab], providers: { codex: "old" }, actionError: null });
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

it("commits model and channel together, keeping both on a refused channel", async () => {
  useChatStore.setState({
    models: { codex: "old-model" },
    providers: { codex: "old" },
    actionError: null,
  });
  vi.mocked(ipc.setCurrentProvider).mockRejectedValueOnce("migration conflict");
  await useChatStore.getState().setModelChannel("codex", "new-model", "new");
  expect(useChatStore.getState().models.codex).toBe("old-model");
  expect(useChatStore.getState().providers.codex).toBe("old");
  expect(useChatStore.getState().active?.provider).toBe("old");
  expect(useChatStore.getState().actionError).toBe("migration conflict");

  let resolve!: () => void;
  vi.mocked(ipc.setCurrentProvider).mockImplementationOnce(
    () => new Promise<void>((done) => { resolve = done; }),
  );
  const pending = useChatStore.getState().setModelChannel(
    "codex",
    "new-model",
    "new",
  );
  // A slow channel save must not let the model change on its own.
  expect(useChatStore.getState().models.codex).toBe("old-model");
  expect(useChatStore.getState().providers.codex).toBe("old");
  resolve();
  await pending;
  expect(useChatStore.getState().models.codex).toBe("new-model");
  expect(useChatStore.getState().providers.codex).toBe("new");
  expect(useChatStore.getState().active?.provider).toBe("new");
});

it("lands a session save on the tab that started it after switching away", async () => {
  const session = { ...tab, sessionId: "s1" };
  const other = {
    engine: "codex",
    sessionId: "s2",
    workspacePath: "/other",
  };
  useChatStore.setState({
    active: session,
    openTabs: [session, other],
    bySession: {},
    models: { codex: "old-model" },
    providers: { codex: "old" },
    actionError: null,
  });
  let resolve!: () => void;
  vi.mocked(ipc.rememberSessionSelection).mockImplementationOnce(
    () => new Promise<void>((done) => { resolve = done; }),
  );
  const pending = useChatStore.getState().setModelChannel(
    "codex",
    "new-model",
    "new",
  );
  // The write resolves after the user moved to another tab.
  useChatStore.setState({ active: other });
  resolve();
  await pending;

  const state = useChatStore.getState();
  expect(state.active?.sessionId).toBe("s2");
  expect(state.bySession["codex/s1"]).toMatchObject({
    activeProvider: "new",
    requestedModel: "new-model",
  });
  const savedTab = state.openTabs.find((item) => item.sessionId === "s1");
  expect(savedTab?.model).toBe("new-model");

  // Returning restores the model and channel as one pair.
  useChatStore.setState({ active: savedTab ?? null });
  const restored = useChatStore.getState().active;
  expect(restored?.model).toBe("new-model");
  expect(
    useChatStore.getState().bySession["codex/s1"]?.activeProvider,
  ).toBe("new");
  expect(vi.mocked(ipc.rememberSessionSelection)).toHaveBeenCalledWith(
    "codex",
    "s1",
    "new-model",
    "new",
  );
});

it("surfaces a failed second write when a new-chat default model does not persist", async () => {
  useChatStore.setState({
    models: { codex: "old-model" },
    providers: { codex: "old" },
    actionError: null,
  });
  vi.mocked(ipc.setCurrentProvider).mockResolvedValue(undefined);
  vi.mocked(ipc.getAppSettings).mockResolvedValue({
    defaultModels: {},
  } as never);
  vi.mocked(ipc.updateAppSettings).mockRejectedValueOnce("disk full");

  await useChatStore.getState().setModelChannel("codex", "new-model", "new");

  // The in-memory pair stays consistent, but the rejected default model must
  // not be reported as a clean save.
  expect(useChatStore.getState().models.codex).toBe("new-model");
  expect(useChatStore.getState().providers.codex).toBe("new");
  expect(useChatStore.getState().actionError).toBe("disk full");
});

it("keeps an explicit official pick bound to its own pending workspace tab", async () => {
  const ws1 = { engine: "codex", sessionId: null, workspacePath: "/ws-1" };
  const ws2 = { engine: "codex", sessionId: null, workspacePath: "/ws-2" };
  useChatStore.setState({
    active: ws1,
    openTabs: [ws1, ws2],
    models: { codex: "gpt-5" },
    providers: { codex: PSEUDO_LOCAL },
    actionError: null,
  });

  await useChatStore.getState().setModelChannel("codex", "gpt-5", PSEUDO_LOCAL);
  useChatStore.setState({ active: ws2 });
  await useChatStore.getState().setModelChannel(
    "codex",
    "chan-b\u001fflash",
    "chan-b",
  );

  const state = useChatStore.getState();
  const saved1 = state.openTabs.find((tab) => tab.workspacePath === "/ws-1");
  const saved2 = state.openTabs.find((tab) => tab.workspacePath === "/ws-2");
  expect(saved1).toMatchObject({ model: "gpt-5", provider: PSEUDO_LOCAL });
  expect(saved2).toMatchObject({
    model: "chan-b\u001fflash",
    provider: "chan-b",
  });
  expect(state.providers.codex).toBe("chan-b");
  expect(resolveSessionProvider(saved1, undefined, state.providers.codex)).toBe(
    PSEUDO_LOCAL,
  );
  expect(resolveLaunchModel(saved1, undefined, state.models.codex)).toBe("gpt-5");
});

it("ignores a stale save receipt that returns after a newer selection", async () => {
  const tab = { engine: "codex", sessionId: "s1", workspacePath: "/ws" };
  useChatStore.setState({
    active: tab,
    openTabs: [tab],
    bySession: {
      "codex/s1": {
        activeProvider: "old",
        activeModel: "old-model",
        messages: [],
      } as never,
    },
    models: { codex: "old-model" },
    providers: { codex: "old" },
    actionError: null,
  });

  const first = Promise.withResolvers<void>();
  const second = Promise.withResolvers<void>();
  vi.mocked(ipc.rememberSessionSelection)
    .mockImplementationOnce(() => first.promise)
    .mockImplementationOnce(() => second.promise);

  const slow = useChatStore.getState().setModelChannel(
    "codex",
    "chan-b\u001fflash",
    "chan-b",
  );
  const latest = useChatStore.getState().setModelChannel(
    "codex",
    "gpt-5",
    PSEUDO_LOCAL,
  );

  // The second write waits for the first one to settle, preserving backend
  // order. The older receipt must not project B into the UI meanwhile.
  first.resolve();
  await vi.waitFor(() =>
    expect(vi.mocked(ipc.rememberSessionSelection)).toHaveBeenCalledTimes(2),
  );
  expect(
    useChatStore.getState().bySession["codex/s1"]?.activeProvider,
  ).toBe("old");

  second.resolve();
  await Promise.all([slow, latest]);
  const state = useChatStore.getState();
  expect(state.bySession["codex/s1"]).toMatchObject({
    activeProvider: PSEUDO_LOCAL,
    requestedModel: "gpt-5",
    // The running turn's display model stays untouched by a next-turn pick.
    activeModel: "old-model",
  });
  expect(state.active).toMatchObject({ model: "gpt-5" });
});

it("does not write a pending save into the tab the user switched to", async () => {
  const ws1 = { engine: "codex", sessionId: null, workspacePath: "/ws-1" };
  const ws2 = { engine: "codex", sessionId: null, workspacePath: "/ws-2" };
  useChatStore.setState({
    active: ws1,
    openTabs: [ws1, ws2],
    models: { codex: "old-model" },
    providers: { codex: "old" },
    actionError: null,
  });
  const save = Promise.withResolvers<void>();
  vi.mocked(ipc.setCurrentProvider).mockImplementationOnce(() => save.promise);

  const pending = useChatStore.getState().setModelChannel(
    "codex",
    "chan-b\u001fflash",
    "chan-b",
  );
  useChatStore.setState({ active: ws2 });
  save.resolve();
  await pending;

  const state = useChatStore.getState();
  expect(state.active).toMatchObject({
    workspacePath: "/ws-2",
  });
  expect(state.active?.provider).toBeUndefined();
  expect(state.active?.model).toBeUndefined();
  expect(state.openTabs.find((tab) => tab.workspacePath === "/ws-1")).toMatchObject({
    provider: "chan-b",
    model: "chan-b\u001fflash",
  });
});

it("keeps the last committed session selection when a later queued write fails", async () => {
  const session = { engine: "codex", sessionId: "s-fail", workspacePath: "/ws-fail" };
  useChatStore.setState({
    active: session,
    openTabs: [session],
    bySession: {
      "codex/s-fail": {
        activeProvider: "old",
        activeModel: "old-model",
        requestedModel: "old-model",
        messages: [],
      } as never,
    },
    models: { codex: "old-model" },
    providers: { codex: "old" },
    actionError: null,
  });
  const first = Promise.withResolvers<void>();
  const second = Promise.withResolvers<void>();
  vi.mocked(ipc.rememberSessionSelection)
    .mockImplementationOnce(() => first.promise)
    .mockImplementationOnce(() => second.promise);

  const older = useChatStore.getState().setModelChannel(
    "codex",
    "chan-b\u001fflash",
    "chan-b",
  );
  const newest = useChatStore.getState().setModelChannel(
    "codex",
    "gpt-5",
    PSEUDO_LOCAL,
  );
  first.resolve();
  await vi.waitFor(() =>
    expect(vi.mocked(ipc.rememberSessionSelection)).toHaveBeenCalledTimes(2),
  );
  second.reject(new Error("disk full"));
  await Promise.all([older, newest]);

  const state = useChatStore.getState();
  expect(state.actionError).toBe("disk full");
  expect(state.bySession["codex/s-fail"]).toMatchObject({
    activeProvider: "chan-b",
    requestedModel: "chan-b\u001fflash",
    activeModel: "old-model",
  });
  expect(state.openTabs[0]).toMatchObject({
    model: "chan-b\u001fflash",
  });
});

it("binds a cross-engine pick to the pending tab that initiated it", async () => {
  const ws1 = { engine: "claude", sessionId: null, workspacePath: "/cross-ws-1" };
  const ws2 = { engine: "codex", sessionId: null, workspacePath: "/cross-ws-2" };
  useChatStore.setState({
    active: ws1,
    openTabs: [ws1, ws2],
    models: { codex: "old-model" },
    providers: { codex: "chan-a" },
    actionError: null,
  });

  await useChatStore.getState().setModelChannel("codex", "gpt-5", PSEUDO_LOCAL);
  let state = useChatStore.getState();
  expect(state.active).toMatchObject({
    engine: "codex",
    workspacePath: "/cross-ws-1",
    model: "gpt-5",
    provider: PSEUDO_LOCAL,
  });
  expect(state.providers.codex).toBe(PSEUDO_LOCAL);

  useChatStore.setState({ active: ws2 });
  await useChatStore.getState().setModelChannel(
    "codex",
    "chan-b\u001fbeta",
    "chan-b",
  );
  state = useChatStore.getState();
  const saved1 = state.openTabs.find((tab) => tab.workspacePath === "/cross-ws-1");
  const saved2 = state.openTabs.find((tab) => tab.workspacePath === "/cross-ws-2");
  expect(saved1).toMatchObject({
    engine: "codex",
    model: "gpt-5",
    provider: PSEUDO_LOCAL,
  });
  expect(saved2).toMatchObject({
    engine: "codex",
    model: "chan-b\u001fbeta",
    provider: "chan-b",
  });
  expect(
    resolveSessionProvider(saved1, undefined, state.providers.codex),
  ).toBe(PSEUDO_LOCAL);
  expect(resolveLaunchModel(saved1, undefined, state.models.codex)).toBe("gpt-5");
});
