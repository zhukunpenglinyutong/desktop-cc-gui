import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc } from "@/lib/ipc";
import { ChatConversation } from "./components/ChatConversation";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_SESSION } from "./store/stream";

vi.mock("@/lib/transport", async importOriginal => ({
  ...await importOriginal<typeof import("@/lib/transport")>(),
  listen: vi.fn(async () => () => {}),
}));
vi.mock("react-router-dom", () => ({ useNavigate: () => vi.fn() }));
vi.mock("@/features/plugins/runtime/loader", () => ({ notePluginRenderOk: vi.fn(), reportPluginCrash: vi.fn() }));
vi.mock("./components/use-branch-switcher", () => ({ useBranchSwitcher: () => ({}) }));
vi.mock("./components/use-engine-models", () => ({
  useEngineModels: () => ({ catalogs: {}, modelsByEngine: {}, channelsByEngine: {}, pendingEngines: {} }),
}));
vi.mock("./components/MessageTimeline", () => ({ MessageTimeline: () => null }));
vi.mock("@/components/application/ai-chat/cli-menu", () => ({
  CliMenu: ({ value, onChange }: { value: string; onChange: (engine: string) => void }) =>
    <button data-engine={value} onClick={() => onChange("codex")}>Codex</button>,
}));
vi.mock("./components/ConversationFooter", () => ({
  ConversationFooter: ({ cliMenu, permissionMenu, onSubmit }: {
    cliMenu: ReactNode; permissionMenu: ReactNode; onSubmit: (text: string) => void;
  }) => <>
    {cliMenu}{permissionMenu}
    <button data-send onClick={() => onSubmit("current")}>Send</button>
    <button data-new onClick={() => onSubmit("/new")}>New</button>
  </>,
}));

it("shows the engine and permissions used for sending while another CLI is selected for /new", async () => {
  const tab = { engine: "claude", sessionId: "existing", workspacePath: "/workspace" };
  const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
  const send = vi.spyOn(ipc, "sendMessage").mockResolvedValue({ runId: "current", sessionId: tab.sessionId });
  const container = document.createElement("div");
  const root = createRoot(container);
  const environment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
  const previous = environment.IS_REACT_ACT_ENVIRONMENT;
  environment.IS_REACT_ACT_ENVIRONMENT = true;
  const initial = useChatStore.getState();
  useChatStore.setState({
    active: tab, activeEngine: "claude", openTabs: [tab], permission: "bypass",
    bySession: { [key]: EMPTY_SESSION }, models: {}, efforts: {}, providers: {},
    refreshSessionUsage: vi.fn(async () => {}),
  });
  function Conversation() {
    const active = useChatStore(state => state.active);
    return <ChatConversation active={active} engines={[]} workspaces={[]}
      startNewChat={vi.fn()} composerInputRef={{ current: null }} />;
  }
  try {
    await act(async () => root.render(<Conversation />));
    await act(async () => container.querySelector<HTMLButtonElement>("[data-engine]")!.click());
    expect(container.querySelector("[data-engine]")?.getAttribute("data-engine")).toBe("claude");
    const label = i18n.t("chat.permissionLabel", { label: i18n.t("chat.permissionBypass") });
    expect(Array.from(container.querySelectorAll("button")).some(button => button.ariaLabel === label)).toBe(true);
    await act(async () => container.querySelector<HTMLButtonElement>("[data-send]")!.click());
    expect(send).toHaveBeenCalledWith(expect.objectContaining({ engine: "claude", permission: "bypass" }));
    await act(async () => container.querySelector<HTMLButtonElement>("[data-new]")!.click());
    expect(useChatStore.getState().active).toMatchObject({ engine: "codex", sessionId: null });
    expect(useChatStore.getState().pendingRuntimeSwitch?.sourceSessionId).toBe(tab.sessionId);
  } finally {
    act(() => root.unmount());
    useChatStore.setState(initial);
    send.mockRestore();
    environment.IS_REACT_ACT_ENVIRONMENT = previous;
  }
});
