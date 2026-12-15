import { ChatSurfaceVisibleContext } from "./components/timeline-visibility";
import { act, useEffect } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { ChatCenterPane } from "./ChatCenterPane";
import { ChatConversation } from "./components/ChatConversation";
import { useScopedSession } from "./split/session-scope";
import { useSplitStore } from "./split/store";
import { makeBranch, makePane } from "./split/tree";
import { useChatStore } from "./store";
import { sessionKey, type ActiveSession } from "./store/persistence";
import { EMPTY_SESSION } from "./store/stream";

const timelineLifecycle = vi.hoisted(() => ({
  mounts: [] as string[],
  unmounts: [] as string[],
  renders: {} as Record<string, number>,
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    getAppSettings: vi.fn(async () => ({})),
    refreshAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    listPlanReviews: vi.fn(async () => []),
    listSessions: vi.fn(async () => []),
    listArchivedSessions: vi.fn(async () => []),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));
vi.mock("react-router-dom", () => ({ useNavigate: () => vi.fn() }));
vi.mock("@/features/browser/BrowserPane", () => ({ useBrowserNavSync: vi.fn() }));
vi.mock("@/features/git/DiffView", () => ({ DiffView: () => null }));
vi.mock("@/features/update/ReleaseNotesPane", () => ({ ReleaseNotesPane: () => null }));
vi.mock("@/features/mcp/McpCommandPanel", () => ({ McpCommandPanel: () => null }));
vi.mock("@/features/plugins/runtime/loader", () => ({
  notePluginRenderOk: vi.fn(),
  reportPluginCrash: vi.fn(),
}));
vi.mock("@/components/application/ai-chat/cli-menu", () => ({ CliMenu: () => null }));
vi.mock("@/components/application/ai-chat/add-menu", () => ({ AddMenu: () => null }));
vi.mock("@/components/application/ai-chat/permission-menu", () => ({
  PermissionMenu: () => null,
}));
vi.mock("@/features/chat/components/use-branch-switcher", () => ({
  useBranchSwitcher: () => ({}),
}));
vi.mock("@/features/chat/components/use-engine-models", () => ({
  useEngineModels: () => ({
    catalogs: {},
    modelsByEngine: {},
    channelsByEngine: {},
    pendingEngines: {},
    refresh: vi.fn(),
  }),
}));
vi.mock("@/features/chat/components/ConversationFooter", () => ({
  ConversationFooter: () => <div data-testid="footer" />,
}));
vi.mock("@/features/chat/components/MessageTimeline", () => ({
  MessageTimeline: ({
    session,
    workspacePath,
    visible,
  }: {
    session: { messages: { text: string }[] };
    workspacePath: string;
    visible: boolean;
  }) => {
    const scoped = useScopedSession();
    const id = scoped?.sessionId ?? "none";
    timelineLifecycle.renders[id] = (timelineLifecycle.renders[id] ?? 0) + 1;
    useEffect(() => {
      timelineLifecycle.mounts.push(id);
      return () => {
        timelineLifecycle.unmounts.push(id);
      };
    }, [id]);
    const lastText = session.messages[session.messages.length - 1]?.text ?? "";
    return (
      <div
        data-testid={`timeline-${id}`}
        data-workspace={workspacePath}
        data-scope-workspace={scoped?.workspacePath}
        data-visible={visible}
      >
        {lastText}
      </div>
    );
  },
}));

const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

const WS = "/tmp/ws";
const makeTab = (id: string): ActiveSession => ({
  engine: "claude",
  sessionId: id,
  workspacePath: WS,
});

describe("SessionTimeline keep-alive across tab switches", () => {
  let container: HTMLDivElement;
  let root: Root;
  const composerRef = { current: null };

  function render(active: ActiveSession | null, chatVisible = true) {
    act(() =>
      root.render(
        <ChatSurfaceVisibleContext.Provider value={chatVisible}>
          <ChatConversation
            active={active}
            engines={[]}
            workspaces={[]}
            startNewChat={vi.fn()}
            composerInputRef={composerRef as never}
          />
        </ChatSurfaceVisibleContext.Provider>,
      ),
    );
  }

  function renderCenter(chatVisible: boolean) {
    act(() => root.render(
      <ChatCenterPane
        active={useChatStore.getState().active} engines={[]} workspaces={[]}
        startNewChat={vi.fn()} composerInputRef={composerRef}
        openFiles={[]} activeFilePath={null} browserTabs={[]} activeBrowserId={null}
        pluginTabs={[]} activePluginTabId={null} pluginHubOpen={false} pluginHubActive={false}
        missionOpen={false} missionActive={false} notesOpen notesActive={!chatVisible}
        subagentsOpen={false} subagentsActive={false}
        diffView={null} diffStatus={undefined} closeDiff={vi.fn()}
      />,
    ));
  }

  beforeEach(() => {
    timelineLifecycle.mounts = [];
    timelineLifecycle.unmounts = [];
    timelineLifecycle.renders = {};
    useSplitStore.setState({ root: null, focusedPaneId: null });
    const tabs = ["s-1", "s-2", "s-3", "s-4", "s-5"].map(makeTab);
    useChatStore.setState({
      openTabs: tabs,
      active: tabs[0],
      bySession: Object.fromEntries(
        tabs.map((tab) => [
          sessionKey(tab.engine, tab.sessionId, tab.workspacePath),
          {
            ...EMPTY_SESSION,
            messages: [{ seq: 1, role: "user", text: `hello ${tab.sessionId}`, ts: null }],
          },
        ]),
      ),
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("never reorders or reparents kept timeline DOM nodes when switching back between tabs", () => {
    const [t1, t2, t3, t4, t5] = useChatStore.getState().openTabs;

    render(t1);
    render(t2);
    const node1 = container.querySelector('[data-testid="timeline-s-1"]')!.parentElement!;
    const node2 = container.querySelector('[data-testid="timeline-s-2"]')!.parentElement!;
    const host = node1.parentElement!;
    expect(Array.from(host.children)).toEqual([node1, node2]);
    expect(node1.style.contain).toBe("");
    expect(node2.style.contain).toBe("");

    // Spy on DOM reparenting: moving an existing node with appendChild or
    // insertBefore resets scrollTop to 0 in browsers.
    const appendSpy = vi.spyOn(host, "appendChild");
    const insertSpy = vi.spyOn(host, "insertBefore");

    // Switching back and forth between t1 and t2 must not move either DOM node.
    render(t1);
    render(t2);
    render(t1);
    expect(appendSpy).not.toHaveBeenCalled();
    expect(insertSpy).not.toHaveBeenCalled();
    expect(Array.from(host.children)).toEqual([node1, node2]);

    // Evicting the LRU tab (t2) on the 5th tab must keep surviving nodes in place.
    render(t3);
    render(t4);
    const node3 = container.querySelector('[data-testid="timeline-s-3"]')!.parentElement!;
    const node4 = container.querySelector('[data-testid="timeline-s-4"]')!.parentElement!;
    appendSpy.mockClear();
    insertSpy.mockClear();
    render(t5);
    const node5 = container.querySelector('[data-testid="timeline-s-5"]')!.parentElement!;
    expect(Array.from(host.children)).toEqual([node1, node3, node4, node5]);
    expect(appendSpy.mock.calls.map(([child]) => child)).toEqual([node5]);
    expect(insertSpy).not.toHaveBeenCalled();
  });

  it("hands a kept timeline the active tab's corrected workspace path", () => {
    // Session keys omit the workspace for real sessions, so a scan that
    // corrects the path (Windows Antigravity drive letters) keeps the key.
    render(makeTab("s-1"));
    render(makeTab("s-2"));
    const corrected = { ...makeTab("s-1"), workspacePath: "D:\\ws" };
    render(corrected);
    const timeline = container.querySelector('[data-testid="timeline-s-1"]');
    expect(timeline?.getAttribute("data-workspace")).toBe("D:\\ws");
    expect(timeline?.getAttribute("data-scope-workspace")).toBe("D:\\ws");
    expect(timelineLifecycle.unmounts).not.toContain("s-1");
  });

  it("keeps recent timelines mounted when switching back and evicts beyond cap or on tab close", () => {
    const [t1, t2, t3, t4, t5] = useChatStore.getState().openTabs;

    render(t1);
    render(t2);
    // Switching back to t1 must reuse its mounted timeline without remounting.
    render(t1);
    expect(timelineLifecycle.mounts).toEqual(["s-1", "s-2"]);
    expect(timelineLifecycle.unmounts).toEqual([]);

    // Visiting 5 distinct tabs evicts the LRU entry (s-2, since s-1 was revisited).
    render(t3);
    render(t4);
    render(t5);
    expect(timelineLifecycle.unmounts).toEqual(["s-2"]);

    // Closing t3 immediately unmounts its kept timeline.
    act(() => {
      useChatStore.setState((s) => ({
        openTabs: s.openTabs.filter((tab) => tab.sessionId !== "s-3"),
      }));
    });
    expect(timelineLifecycle.unmounts).toEqual(["s-2", "s-3"]);
  });

  it("freezes the active timeline under another center surface without remounting", () => {
    const [tab] = useChatStore.getState().openTabs;
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    render(tab);
    render(tab, false);
    const renders = timelineLifecycle.renders["s-1"];

    act(() => useChatStore.setState((s) => ({
      bySession: {
        ...s.bySession,
        [key]: {
          ...s.bySession[key],
          messages: [...s.bySession[key].messages, { seq: 2, role: "assistant", text: "finished", ts: null }],
        },
      },
    })));

    expect(timelineLifecycle.renders["s-1"]).toBe(renders);
    render(tab);
    expect(container.querySelector('[data-testid="timeline-s-1"]')?.textContent).toBe("finished");
    expect(timelineLifecycle.mounts).toEqual(["s-1"]);
    expect(timelineLifecycle.unmounts).toEqual([]);
  });

  it("freezes hidden kept timelines during background streaming and catches up on reveal", () => {
    const [t1, t2] = useChatStore.getState().openTabs;
    const k1 = sessionKey(t1.engine, t1.sessionId, t1.workspacePath);

    render(t1);
    render(t2);
    timelineLifecycle.renders["s-1"] = 0;

    // 10 background streaming flushes to hidden s-1 must cause zero re-renders.
    for (let i = 1; i <= 10; i += 1) {
      act(() => {
        useChatStore.setState((s) => ({
          bySession: {
            ...s.bySession,
            [k1]: {
              ...s.bySession[k1],
              streaming: true,
              messages: [
                ...s.bySession[k1].messages,
                { seq: i + 1, role: "assistant", text: `chunk-${i}`, ts: null },
              ],
            },
          },
        }));
      });
    }
    expect(timelineLifecycle.renders["s-1"]).toBe(0);

    // Revealing t1 catches up to the latest snapshot in a single render.
    render(t1);
    expect(timelineLifecycle.renders["s-1"]).toBe(1);
    expect(container.querySelector('[data-testid="timeline-s-1"]')?.textContent).toBe("chunk-10");
  });

  it("pauses all panes behind another center surface without pausing an unfocused visible split", () => {
    const [first, second] = useChatStore.getState().openTabs;
    const left = makePane(first);
    useSplitStore.setState({ root: makeBranch("row", left, makePane(second)), focusedPaneId: left.id });
    const key = sessionKey(second.engine, second.sessionId, second.workspacePath);
    const flush = (text: string) => act(() => useChatStore.setState((s) => ({
      bySession: {
        ...s.bySession,
        [key]: { ...s.bySession[key], streaming: true, messages: [{ seq: 1, role: "assistant", text, ts: null }] },
      },
    })));
    renderCenter(true);
    const panes = [...container.querySelectorAll<HTMLElement>('[data-testid^="timeline-"]')];
    expect(panes.map(el => el.dataset.visible)).toEqual(["true", "true"]);
    flush("visible");
    expect(panes[1].textContent).toBe("visible");
    panes[1].scrollTop = 128;

    renderCenter(false);
    const renders = { ...timelineLifecycle.renders };
    for (let i = 1; i <= 10; i++) flush("hidden-" + i);
    expect(timelineLifecycle.renders).toEqual(renders);
    expect(panes.map(el => el.dataset.visible)).toEqual(["false", "false"]);
    expect(panes[1].textContent).toBe("visible");

    renderCenter(true);
    expect(panes.map(el => el.dataset.visible)).toEqual(["true", "true"]);
    expect(panes[1].textContent).toBe("hidden-10");
    expect(panes[1].scrollTop).toBe(128);
    expect(timelineLifecycle.unmounts).toEqual([]);
  });

  it("defers the first timeline mount when a different surface is already active", () => {
    renderCenter(false);
    expect(timelineLifecycle.mounts).toEqual([]);
    renderCenter(true);
    expect(timelineLifecycle.mounts).toEqual(["s-1"]);
  });
});
