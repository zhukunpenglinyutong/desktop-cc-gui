import { act, createRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { commandRegistry, conversationModeRegistry } from "@ccgui/plugin-sdk";
import "@/lib/i18n";
import type { SessionMeta } from "@/lib/ipc";
import { ThreadContextMenu } from "@/components/application/ai-chat/thread-context-menu";
import { useConversationMode } from "@/features/plugins/conversation/use-conversation-mode";
import { TabStripContextMenu } from "./components/TabStripContextMenu";
import { ChatPanelHeader } from "./ChatPanelHeader";
import { useLayoutCommands } from "./use-chat-page-effects";
import { useChatSidebar } from "./use-chat-sidebar";
import { useChatStore } from "./store";

vi.mock("@/features/open-app/HeaderOpenActions", () => ({
  HeaderOpenActions: () => null,
}));

vi.mock("@/features/launch-script/LaunchScriptActions", () => ({
  LaunchScriptActions: () => null,
}));

Object.assign(globalThis, {
  IS_REACT_ACT_ENVIRONMENT: true,
  ResizeObserver:
    globalThis.ResizeObserver ??
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
});

const SAMPLE_SESSION: SessionMeta = {
  engine: "claude",
  sessionId: "sess-entry-1",
  workspacePath: "/Users/alice/repo",
  filePath: "/Users/alice/.claude/projects/repo/sess-entry-1.jsonl",
  fileSize: 128,
  fileMtimeMs: 1_700_000_000_000,
  title: "Entry Test Session",
  preview: "hi",
  createdAt: 1_700_000_000_000,
  updatedAt: 1_700_000_000_000,
  messageCount: 2,
  pinned: false,
  customTitle: null,
};

let container: HTMLDivElement;
let root: Root;

describe("Markdown export entry points", () => {
  beforeEach(() => {
    useChatStore.setState({ sessions: [SAMPLE_SESSION] });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => {
      root.unmount();
    });
    container.remove();
    vi.restoreAllMocks();
  });

  it("shows 'Export as Markdown' in sidebar ThreadContextMenu for non-draft sessions", () => {
    const onThreadAction = vi.fn();
    act(() => {
      root.render(
        <ThreadContextMenu
          menu={{ x: 10, y: 10, threadId: "claude/sess-entry-1" }}
          onClose={() => {}}
          onThreadAction={onThreadAction}
        />,
      );
    });

    const item = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((el) =>
      /导出为 Markdown|Export as Markdown/.test(el.textContent ?? ""),
    );
    expect(item).toBeDefined();
    act(() => {
      item!.click();
    });
    expect(onThreadAction).toHaveBeenCalledWith("claude/sess-entry-1", "exportMarkdown");
  });

  it("omits 'Export as Markdown' in sidebar ThreadContextMenu for draft sessions", () => {
    act(() => {
      root.render(
        <ThreadContextMenu
          menu={{ x: 10, y: 10, threadId: "new:claude:/Users/alice/repo" }}
          onClose={() => {}}
          onThreadAction={vi.fn()}
        />,
      );
    });

    const item = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((el) =>
      /导出为 Markdown|Export as Markdown/.test(el.textContent ?? ""),
    );
    expect(item).toBeUndefined();
  });

  it("shows 'Export as Markdown' in TabStripContextMenu for listed session tabs", () => {
    const onExportSession = vi.fn();
    act(() => {
      root.render(
        <TabStripContextMenu
          menu={{
            x: 20,
            y: 20,
            tab: {
              key: "claude/sess-entry-1",
              label: "Entry Test Session",
              streaming: false,
              session: {
                engine: "claude",
                sessionId: "sess-entry-1",
                workspacePath: "/Users/alice/repo",
              },
            },
          }}
          tabs={[
            {
              key: "claude/sess-entry-1",
              label: "Entry Test Session",
              streaming: false,
              session: {
                engine: "claude",
                sessionId: "sess-entry-1",
                workspacePath: "/Users/alice/repo",
              },
            },
          ]}
          onExportSession={onExportSession}
          onDismiss={() => {}}
        />,
      );
    });

    const item = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((el) =>
      /导出为 Markdown|Export as Markdown/.test(el.textContent ?? ""),
    );
    expect(item).toBeDefined();
    act(() => {
      item!.click();
    });
    expect(onExportSession).toHaveBeenCalledWith(SAMPLE_SESSION);
  });

  it("toggles ChatPanelHeader export button visibility and disabled state cleanly", () => {
    const onExport = vi.fn();
    const panelHeaderRef = createRef<HTMLDivElement>();

    // Hidden when center surface is not chat
    act(() => {
      root.render(
        <ChatPanelHeader
          workspacePath="/Users/alice/repo"
          panelTab="files"
          onPanelTabChange={() => {}}
          panelCollapsed
          onTogglePanelCollapsed={() => {}}
          panelWidth={320}
          panelHeaderRef={panelHeaderRef}
          dragging={null}
          showExportSession={false}
          canExportSession={false}
          onExportSession={onExport}
        />,
      );
    });
    expect(container.querySelector('button[aria-label*="Markdown"]')).toBeNull();

    // Visible but disabled when no exportable session
    act(() => {
      root.render(
        <ChatPanelHeader
          workspacePath="/Users/alice/repo"
          panelTab="files"
          onPanelTabChange={() => {}}
          panelCollapsed
          onTogglePanelCollapsed={() => {}}
          panelWidth={320}
          panelHeaderRef={panelHeaderRef}
          dragging={null}
          showExportSession
          canExportSession={false}
          onExportSession={onExport}
        />,
      );
    });
    const disabledBtn = container.querySelector<HTMLButtonElement>('button[aria-label*="Markdown"]');
    expect(disabledBtn).not.toBeNull();
    expect(disabledBtn!.disabled).toBe(true);

    // Enabled when an active exportable session exists
    act(() => {
      root.render(
        <ChatPanelHeader
          workspacePath="/Users/alice/repo"
          panelTab="files"
          onPanelTabChange={() => {}}
          panelCollapsed
          onTogglePanelCollapsed={() => {}}
          panelWidth={320}
          panelHeaderRef={panelHeaderRef}
          dragging={null}
          showExportSession
          canExportSession
          onExportSession={onExport}
        />,
      );
    });
    const enabledBtn = container.querySelector<HTMLButtonElement>('button[aria-label*="Markdown"]')!;
    expect(enabledBtn.disabled).toBe(false);
    act(() => {
      enabledBtn.click();
    });
    expect(onExport).toHaveBeenCalledTimes(1);
  });

  it("registers builtin:exportSessionMarkdown in commandRegistry via useLayoutCommands", () => {
    const onExport = vi.fn();
    function Harness() {
      useLayoutCommands(() => {}, () => {}, onExport);
      return null;
    }

    act(() => {
      root.render(<Harness />);
    });

    const cmd = commandRegistry.get("builtin:exportSessionMarkdown");
    expect(cmd).toBeDefined();
    cmd!.run();
    expect(onExport).toHaveBeenCalledTimes(1);

    act(() => {
      root.unmount();
    });
    expect(commandRegistry.get("builtin:exportSessionMarkdown")).toBeUndefined();
    // Recreate root so afterEach unmount stays a clean no-op
    root = createRoot(container);
  });

  it("opens exportMarkdown dialog from useChatSidebar.handleThreadAction", () => {
    const setDialog = vi.fn();
    let handleAction: ((id: string, action: "exportMarkdown") => void) | undefined;
    const composerInputRef = createRef<never>();
    const sessionById = new Map<string, SessionMeta>([
      ["claude/sess-entry-1", SAMPLE_SESSION],
    ]);

    function Harness() {
      const sidebar = useChatSidebar({
        sessionById,
        threadStreaming: [],
        threadRetrying: [],
        collapseSidebarOnMobile: () => {},
        composerInputRef,
        setDialog,
      });
      handleAction = sidebar.handleThreadAction as typeof handleAction;
      return null;
    }

    act(() => {
      root.render(<Harness />);
    });

    act(() => {
      handleAction?.("claude/sess-entry-1", "exportMarkdown");
    });
    expect(setDialog).toHaveBeenCalledWith({
      kind: "exportMarkdown",
      session: SAMPLE_SESSION,
    });
  });

  it("syncs useConversationMode across sibling components when entering and exiting a plugin mode", () => {
    const activeSession = {
      engine: "claude",
      sessionId: "sess-entry-1",
      workspacePath: "/Users/alice/repo",
    };
    useChatStore.setState({
      active: activeSession,
      openTabs: [activeSession],
    });
    const dispose = conversationModeRegistry.register({
      id: "plugin:test:relay",
      label: () => "Relay",
      component: () => null,
    });

    let controller: ReturnType<typeof useConversationMode> | undefined;
    let observerModeId: string | undefined;

    function ControllerPane() {
      controller = useConversationMode(activeSession);
      return null;
    }
    function HeaderObserver() {
      const observed = useConversationMode(activeSession);
      observerModeId = observed.mode?.id;
      return null;
    }

    try {
      act(() => {
        root.render(
          <>
            <ControllerPane />
            <HeaderObserver />
          </>,
        );
      });
      expect(observerModeId).toBeUndefined();

      act(() => {
        controller?.onSelect("plugin:test:relay");
      });
      expect(observerModeId).toBe("plugin:test:relay");

      act(() => {
        controller?.onExit();
      });
      expect(observerModeId).toBeUndefined();
    } finally {
      act(() => {
        dispose();
      });
    }
  });
});
