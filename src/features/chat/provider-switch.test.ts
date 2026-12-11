import { beforeEach, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import i18n from "@/lib/i18n";
import { PSEUDO_LOCAL } from "@/features/settings/providers";
import { useChatStore } from "./store";
import { sessionProvider, sessionSelection } from "./store/selection";
import { EMPTY_SESSION } from "./store/stream";
import { optimisticMeta } from "./store/engine-events";

vi.mock("@/lib/ipc", () => ({ ipc: {
  setCurrentProvider: vi.fn(async () => {}),
  rememberSessionProvider: vi.fn(async () => {}),
  sendMessage: vi.fn(),
} }));

const tab = { engine: "codex", sessionId: null, workspacePath: "/ws", provider: "old" };
beforeEach(() => {
  vi.resetAllMocks();
  useChatStore.setState({
    active: tab, openTabs: [tab], providers: { codex: "old" }, actionError: null,
    bySession: {}, sessions: [], models: {}, streamingByKey: {}, drafts: {}, workspaces: [],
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
