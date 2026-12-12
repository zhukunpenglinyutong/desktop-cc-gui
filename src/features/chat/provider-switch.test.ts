import { beforeEach, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";

vi.mock("@/lib/ipc", () => ({ ipc: {
  setCurrentProvider: vi.fn(async () => {}),
  rememberSessionProvider: vi.fn(async () => {}),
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
  vi.mocked(ipc.rememberSessionProvider).mockImplementationOnce(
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
    activeModel: "new-model",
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
