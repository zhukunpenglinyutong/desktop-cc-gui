import {
  canExportActiveSession,
  hasExportContent,
  resolveExportTargetByIdentity,
  validExportTarget,
} from "./export-target";
import { EMPTY_SESSION } from "./store/stream";
import { resolveSessionMessagesForExport } from "./export-markdown";
import { mergeExternalSessions, sessionsByKey } from "./store/session-utils";
import { act, createRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { commandRegistry, conversationModeRegistry } from "@ccgui/plugin-sdk";
import "@/lib/i18n";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { ThreadContextMenu } from "@/components/application/ai-chat/thread-context-menu";
import { useConversationMode } from "@/features/plugins/conversation/use-conversation-mode";
import { TabStripContextMenu } from "./components/TabStripContextMenu";
import { ChatPanelHeader } from "./ChatPanelHeader";
import { useLayoutCommands } from "./use-chat-page-effects";
import { useChatSidebar } from "./use-chat-sidebar";
import { useChatStore } from "./store";

vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  isWeb: false,
  invoke: vi.fn(async () => null),
  listen: vi.fn(async () => () => {}),
}));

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
    useChatStore.setState({ sessions: [
      { ...SAMPLE_SESSION, workspacePath: "/other", remote: true, remotePath: "/other/session.jsonl" },
      SAMPLE_SESSION,
    ] });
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
    setDialog.mockClear();
    act(() => {
      useChatStore.setState({ sessions: [SAMPLE_SESSION, { ...SAMPLE_SESSION, workspacePath: "/other" }] });
      handleAction?.("claude/sess-entry-1", "exportMarkdown");
    });
    expect(setDialog).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBeTruthy();
    useChatStore.setState({ actionError: null });
  });

  it("distinguishes empty local rows, unknown remote counts, live rows and ambiguous sources", () => {
    const empty = { ...SAMPLE_SESSION, messageCount: 0 };
    const remote = { ...empty, remote: true, remotePath: "/remote/s.jsonl" };
    const unpersisted = { ...SAMPLE_SESSION, filePath: "" };
    const key = `${unpersisted.engine}/${unpersisted.sessionId}`;
    expect(hasExportContent(empty, false)).toBe(false);
    expect(hasExportContent(empty, true)).toBe(true);
    expect(hasExportContent(remote, false)).toBe(true);
    expect(validExportTarget(remote, [empty, remote])).toBe(false);
    expect(validExportTarget(remote, [{ ...remote, remotePath: "/other" }])).toBe(false);
    expect(validExportTarget(remote, [remote, { ...remote, workspacePath: "/other" }])).toBe(true);
    expect(resolveExportTargetByIdentity(remote, {
      sessions: [remote],
      bySession: { [key]: { hasMessages: true, historySource: { ...remote, remotePath: "/old" } } },
    }).status).toBe("invalid");
    // Persisted local or remote sessions removed from catalog must be refused.
    expect(validExportTarget(SAMPLE_SESSION, [])).toBe(false);
    expect(validExportTarget(remote, [])).toBe(false);
    // Unpersisted local session is allowed only with a source-matched in-memory snapshot.
    expect(validExportTarget(unpersisted, { sessions: [], bySession: {} })).toBe(false);
    expect(
      validExportTarget(unpersisted, {
        sessions: [],
        bySession: {
          [key]: {
            hasMessages: true,
            historySource: { workspacePath: unpersisted.workspacePath, remote: false },
          },
        },
      }),
    ).toBe(true);
  });

  it.each([false, true])("selects the displayed workspace before exporting (reversed=%s)", async (reverse) => {
    const local = SAMPLE_SESSION;
    const remote = { ...local, workspacePath: "/remote", filePath: "", remote: true, remotePath: "/remote/x.jsonl" };
    const key = "claude/sess-entry-1";
    const active = { engine: local.engine, sessionId: local.sessionId, workspacePath: local.workspacePath };
    const messages = [{ role: "user", seq: 1, ts: null, text: "LOCAL_QUESTION" }];
    const load = vi.spyOn(ipc, "loadAllSessionMessages").mockResolvedValue(messages);
    const original = useChatStore.getState();
    const setDialog = vi.fn();
    const archiveSession = vi.fn();
    let sidebar!: ReturnType<typeof useChatSidebar>;
    function Harness() {
      const rows = useChatStore((state) => state.sessions);
      sidebar = useChatSidebar({ sessionById: sessionsByKey(rows), collapseSidebarOnMobile: () => {},
        composerInputRef: { current: null }, setDialog });
      return null;
    }
    try {
      useChatStore.setState({ active, openTabs: [active], archiveSession, sessions: [local],
        bySession: { [key]: { ...EMPTY_SESSION, messages, historySource: local } },
        workspaces: [local, remote].map(({ workspacePath: path }) => ({
          id: path, name: path, path, lastOpenedAt: null, sortOrder: null, groupId: null,
        })),
      });
      act(() => root.render(<Harness />));
      act(() => useChatStore.setState({ sessions: reverse ? [remote, local] : [local, remote] }));
      const id = sidebar.repos.find((repo) => repo.path === local.workspacePath)!.threads![0].id;
      if (!id) throw new Error("missing local thread");
      await act(async () => { sidebar.handleThreadSelect(id); });
      const state = useChatStore.getState();
      expect(state.active).toMatchObject(active);
      expect(state.bySession[key].messages).toEqual(messages);
      const result = resolveExportTargetByIdentity(active, state);
      if (result.status !== "ok") throw new Error(result.status);
      expect(canExportActiveSession(result.session, state.active)).toBe(true);
      expect(await resolveSessionMessagesForExport(result.session)).toEqual(messages);
      expect(load).toHaveBeenCalledWith(local.engine, local.sessionId, local.workspacePath, undefined, undefined, local.filePath);
      act(() => {
        sidebar.handleThreadAction(id, "archive");
        sidebar.handleThreadAction(id, "delete");
      });
      expect(archiveSession).not.toHaveBeenCalled();
      expect(setDialog).not.toHaveBeenCalled();
      expect(useChatStore.getState().actionError).toBeTruthy();
    } finally {
      act(() => useChatStore.setState(original));
    }
  });

  it("handles real local + remote catalog merges across all four entry points", () => {
    const remote: SessionMeta = {
      ...SAMPLE_SESSION,
      workspacePath: "/remote/repo",
      filePath: "",
      remote: true,
      remotePath: "/home/dev/.claude/projects/repo/sess-entry-1.jsonl",
      title: "Remote Session",
    };
    const merged = mergeExternalSessions(
      [SAMPLE_SESSION],
      [remote],
      [SAMPLE_SESSION.workspacePath, remote.workspacePath],
    );
    expect(merged).toHaveLength(2);
    useChatStore.setState({ sessions: merged, actionError: null });

    // 1 & 2. Header button & command palette (active carries workspacePath) resolve each workspace unambiguously.
    const activeLocal = { engine: "claude", sessionId: "sess-entry-1", workspacePath: SAMPLE_SESSION.workspacePath };
    const activeRemote = { engine: "claude", sessionId: "sess-entry-1", workspacePath: remote.workspacePath };
    const resolvedLocal = resolveExportTargetByIdentity(activeLocal, useChatStore.getState());
    const resolvedRemote = resolveExportTargetByIdentity(activeRemote, useChatStore.getState());
    expect(resolvedLocal).toMatchObject({ status: "ok", session: SAMPLE_SESSION });
    expect(resolvedRemote).toMatchObject({ status: "ok", session: remote });
    expect(canExportActiveSession(remote, activeRemote)).toBe(true);

    // 3. Tab strip context menu resolves the remote tab's exact workspace rather than local.
    const onExportSession = vi.fn();
    act(() => {
      root.render(
        <TabStripContextMenu
          menu={{
            x: 20,
            y: 20,
            tab: {
              key: "claude/sess-entry-1",
              label: "Remote Session",
              streaming: false,
              session: activeRemote,
            },
          }}
          tabs={[
            {
              key: "claude/sess-entry-1",
              label: "Remote Session",
              streaming: false,
              session: activeRemote,
            },
          ]}
          onExportSession={onExportSession}
          onDismiss={() => {}}
        />,
      );
    });
    const menuItem = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((el) =>
      /导出为 Markdown|Export as Markdown/.test(el.textContent ?? ""),
    );
    expect(menuItem).toBeDefined();
    act(() => {
      menuItem!.click();
    });
    expect(onExportSession).toHaveBeenCalledWith(remote);

    // 4. Sidebar action (id has no workspacePath) safely refuses cross-workspace ambiguity.
    const setDialog = vi.fn();
    let handleAction: ((id: string, action: "exportMarkdown") => void) | undefined;
    const composerInputRef = createRef<never>();
    const sessionById = new Map<string, SessionMeta>([["claude/sess-entry-1", remote]]);
    function SidebarHarness() {
      const sidebar = useChatSidebar({
        sessionById,
        collapseSidebarOnMobile: () => {},
        composerInputRef,
        setDialog,
      });
      handleAction = sidebar.handleThreadAction as typeof handleAction;
      return null;
    }
    act(() => {
      root.render(<SidebarHarness />);
    });
    act(() => {
      handleAction?.("claude/sess-entry-1", "exportMarkdown");
    });
    expect(setDialog).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBeTruthy();
    useChatStore.setState({ actionError: null });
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
        expect(canExportActiveSession(SAMPLE_SESSION, activeSession)).toBe(false);
      });
      expect(observerModeId).toBe("plugin:test:relay");
      const tab = { key: "claude/sess-entry-1", label: "Plugin", streaming: false, session: activeSession };
      const onExportSession = vi.fn();
      act(() => root.render(<><ControllerPane /><HeaderObserver />
        <TabStripContextMenu menu={{ x: 1, y: 1, tab }} tabs={[tab]} onExportSession={onExportSession} onDismiss={() => {}} />
      </>));
      const exportItem = [...document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')]
        .find((el) => /导出为 Markdown|Export as Markdown/.test(el.textContent ?? ""));
      expect(exportItem).toBeDefined();
      act(() => exportItem!.click());
      expect(onExportSession).not.toHaveBeenCalled();

      act(() => {
        controller?.onExit();
        expect(canExportActiveSession(SAMPLE_SESSION, activeSession)).toBe(true);
        expect(canExportActiveSession(SAMPLE_SESSION, { ...activeSession, workspacePath: "/other" })).toBe(false);
      });
      expect(observerModeId).toBeUndefined();

      // Checking an unseen session stays read-only and never writes localStorage.
      const setItemSpy = vi.spyOn(Storage.prototype, "setItem");
      const freshSession = { ...SAMPLE_SESSION, sessionId: "unseen-readonly-check" };
      expect(
        canExportActiveSession(freshSession, {
          engine: freshSession.engine,
          sessionId: freshSession.sessionId,
          workspacePath: freshSession.workspacePath,
        }),
      ).toBe(true);
      expect(setItemSpy).not.toHaveBeenCalled();
    } finally {
      act(() => {
        dispose();
      });
    }
  });
});
