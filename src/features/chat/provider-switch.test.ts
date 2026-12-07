import { beforeEach, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { sessionProvider } from "./store/selection";
import { EMPTY_SESSION } from "./store/stream";

vi.mock("@/lib/ipc", () => ({ ipc: {
  setCurrentProvider: vi.fn(async () => {}),
  rememberSessionProvider: vi.fn(async () => {}),
} }));

const tab = { engine: "codex", sessionId: null, workspacePath: "/ws", provider: "old" };
beforeEach(() => {
  vi.resetAllMocks();
  useChatStore.setState({
    active: tab, openTabs: [tab], providers: { codex: "old" },
    providerIds: { codex: ["old", "new", "other"] }, actionError: null,
  });
});

it("preserves the old selection when the backend refuses a channel switch", async () => {
  vi.mocked(ipc.setCurrentProvider).mockRejectedValueOnce("migration conflict");
  await useChatStore.getState().setProvider("codex", "new");
  expect(useChatStore.getState().providers.codex).toBe("old");
  expect(useChatStore.getState().active?.provider).toBe("old");
  expect(useChatStore.getState().actionError).toBe("migration conflict");
});

it("retargeting a pending tab drops its previous engine's selection even when the id exists in both", () => {
  const pending = { ...tab, engine: "claude", provider: "shared-id" };
  const sourceKey = "new:claude:/ws";
  const targetKey = "new:codex:/ws";
  useChatStore.setState({
    active: pending, activeEngine: "claude", openTabs: [pending],
    providerIds: { claude: ["shared-id"], codex: ["shared-id", "codex-default"] },
    providers: { claude: "shared-id", codex: "codex-default" },
    bySession: { [sourceKey]: { ...EMPTY_SESSION, activeProvider: "shared-id" } },
    drafts: { [sourceKey]: "Keep this draft" },
  });

  useChatStore.getState().setActiveEngine("codex");
  const state = useChatStore.getState();
  expect(state.active?.provider).toBeUndefined();
  expect(state.bySession[targetKey].activeProvider).toBeUndefined();
  expect(state.drafts[targetKey]).toBe("Keep this draft");
  expect(sessionProvider(state, state.active!)).toBe("codex-default");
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
