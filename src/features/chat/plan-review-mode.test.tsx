import { KEY, ACTIVE, recordOf, planMessage } from "./plan-review-test-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { conversationModeRegistry } from "@ccgui/plugin-sdk";
import i18n from "@/lib/i18n";
import { type PlanReview } from "@/lib/ipc";
import { usePlanReviewGateActive } from "./components/PlanReviewDock";
import { ChatConversation } from "./components/ChatConversation";
import { ComposerToolbar } from "@/components/application/ai-chat/composer-toolbar";
import { useChatStore } from "./store";
import { EMPTY_SESSION } from "./store/stream";
import { getConversationModeState } from "@/features/plugins/conversation/state";

// ChatConversation's composer stack, same seam the plugin conversation-mode
// test uses — the mutex case only needs the mode picker entry.
vi.mock("react-router-dom", () => ({ useNavigate: () => vi.fn() }));
vi.mock("@/features/plugins/runtime/loader", () => ({
  notePluginRenderOk: vi.fn(),
  reportPluginCrash: vi.fn(),
}));
vi.mock("@/components/application/ai-chat/cli-menu", () => ({ CliMenu: () => null }));
vi.mock("@/components/application/ai-chat/add-menu", () => ({ AddMenu: () => null }));
vi.mock("@/components/application/ai-chat/permission-menu", () => ({ PermissionMenu: () => null }));
vi.mock("@/features/chat/components/use-branch-switcher", () => ({ useBranchSwitcher: () => ({}) }));
vi.mock("@/features/chat/components/use-engine-models", () => ({
  useEngineModels: () => ({
    catalogs: {}, selectedChannels: {}, selectedModels: {}, modelResets: {}, modelsByEngine: {}, channelsByEngine: {}, pendingEngines: {}, refresh: vi.fn(),
  }),
}));
vi.mock("@/features/chat/components/MessageTimeline", () => ({
  MessageTimeline: () => <div data-testid="timeline" />,
}));
vi.mock("@/features/chat/components/ConversationFooter", () => ({
  ConversationFooter: ({ cliMenu, streaming }: { cliMenu?: unknown; streaming?: boolean }) => (
    <div data-testid="footer" data-streaming={String(Boolean(streaming))}>{cliMenu as never}</div>
  ),
}));

let container: HTMLDivElement;
let root: Root;

function GateProbe() {
  const active = usePlanReviewGateActive();
  return <span data-testid="gate">{active ? "on" : "off"}</span>;
}

function seedGate(record: PlanReview | null, streaming: boolean) {
  useChatStore.setState({
    openTabs: [ACTIVE],
    active: ACTIVE,
    bySession: {
      [KEY]: {
        ...EMPTY_SESSION,
        streaming,
        messages: record ? [planMessage(record)] : [],
      },
    },
    streamingByKey: streaming ? { [KEY]: true } : {},
  });
}

function modeGate() {
  it("the gate is active only while a plan awaits on a live run", () => {
    seedGate(recordOf(), true);
    act(() => root.render(<GateProbe />));
    expect(container.textContent).toBe("on");

    // next_turn wait: the plan turn is over, switching is allowed.
    act(() => seedGate(recordOf({ reviewKind: "next_turn" }), false));
    expect(container.textContent).toBe("off");

    // Live run without a waiting plan: no plan gate (streaming still
    // disables the picker through the existing busy path).
    act(() => seedGate(null, true));
    expect(container.textContent).toBe("off");

    // Settled plan on a live run: nothing to gate.
    act(() => seedGate(recordOf({ status: "approved" }), true));
    expect(container.textContent).toBe("off");
  });

  it("a deferred plan on a live run still offers the interrupt (stop) button", () => {
    // 暂不执行 keeps the native wait parked: the turn stays open, so the
    // composer must keep offering 停止 — losing it would leave a parked run
    // the user cannot end (the send button never interrupts). Two seams:
    // the conversation hands the live streaming flag to the footer, and the
    // toolbar turns that flag into the stop button.
    seedGate(recordOf({ status: "deferred" }), true);
    const composerRef = { current: null };
    act(() =>
      root.render(
        <ChatConversation
          active={ACTIVE}
          engines={[]}
          workspaces={[]}
          startNewChat={vi.fn()}
          composerInputRef={composerRef as never}
        />,
      ),
    );
    expect(
      container.querySelector('[data-testid="footer"]')?.getAttribute("data-streaming"),
    ).toBe("true");

    act(() => root.unmount());
    container.innerHTML = "";
    root = createRoot(container);
    act(() =>
      root.render(
        <ComposerToolbar
          streaming
          onSend={() => {}}
          onStop={() => {}}
        />,
      ),
    );
    expect(container.querySelector('button[aria-label="停止"]')).toBeTruthy();
    expect(container.querySelector('button[aria-label="发送"]')).toBeFalsy();
  });
}

describe("conversation-mode mutex", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.clearAllMocks();
    void i18n.changeLanguage("zh");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    useChatStore.setState({ active: null, openTabs: [], bySession: {}, streamingByKey: {} });
  });

  modeGate();

  it("the mode picker entry is disabled while a plan awaits on a live run", () => {
    const dispose = conversationModeRegistry.register({
      id: "plugin:relay",
      label: () => "Relay",
      component: () => null,
    });
    try {
      seedGate(recordOf(), true);
      const composerRef = { current: null };
      act(() =>
        root.render(
          <ChatConversation
            active={ACTIVE}
            engines={[]}
            workspaces={[]}
            startNewChat={vi.fn()}
            composerInputRef={composerRef as never}
          />,
        ),
      );
      const entry = [...container.querySelectorAll("button")].find(
        (b) => b.textContent === "Relay",
      ) as HTMLButtonElement;
      expect(entry).toBeTruthy();
      expect(entry.disabled).toBe(true);
    } finally {
      dispose();
      getConversationModeState().exit(
        getConversationModeState().identity(KEY, ACTIVE.workspacePath, false),
      );
    }
  });
});
