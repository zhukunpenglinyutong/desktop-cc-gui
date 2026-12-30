import { act, useMemo, useRef, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { centerTabRegistry } from "@ccgui/plugin-sdk";
import { useBrowserStore } from "@/features/browser/store";
import { useFilesStore } from "@/features/files/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { useBetaFeaturesStore } from "@/features/settings/beta-features";
import { useReleaseNotesTabStore } from "@/features/update/notes-tab";
import * as events from "@/lib/events";
import i18n from "@/lib/i18n";
import { ipc, type Message, type SessionMeta, type Workspace } from "@/lib/ipc";
import { ChatSidebarFrame } from "./ChatSidebarFrame";
import * as centerSurfaces from "./center-surfaces";
import { QuestionDock } from "./components/QuestionDock";
import { installSplitSync, openSessionBeside, paneIdForSession, useSplitStore } from "./split/store";
import { findPane, makeBranch, makePane } from "./split/tree";
import { sessionKey, useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import type { ActiveSession } from "./store/persistence";
import { EMPTY_SESSION, routeRun, runRouting, settledRuns, untrackRun } from "./store/stream";
import { useChatSidebar } from "./use-chat-sidebar";
import { useChatTabs } from "./use-chat-tabs";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const foreground: ActiveSession = { engine: "codex", sessionId: "foreground", workspacePath: "/work/ui" };
const pending: ActiveSession = { engine: "claude", sessionId: null, workspacePath: "D:\\work\\tools" };
const pendingKey = sessionKey(pending.engine, pending.sessionId, pending.workspacePath);
const review: SessionMeta = {
  engine: "codex", sessionId: "review", workspacePath: "/work/api",
  filePath: "", fileMtimeMs: 0, fileSize: 0, title: "Original title", preview: "",
  createdAt: null, updatedAt: null, messageCount: 1, pinned: false, customTitle: "Check API",
};
const grant: Message = { seq: 1, role: "grant", text: "", ts: null, path: "/outside/file", grant: { status: "pending" } };
const workspaces: Workspace[] = [foreground.workspacePath, review.workspacePath, pending.workspacePath].map((path, index) => ({
  id: String(index), path, name: `Workspace ${index}`, lastOpenedAt: null, sortOrder: index, groupId: null,
}));

const collapseSidebarOnMobile = vi.fn();

const setDialogSpy = vi.fn();

function Sidebar() {
  const { sessionById } = useChatTabs({ setDialog: setDialogSpy });
  const actions = useChatSidebar({
    sessionById,
    collapseSidebarOnMobile,
    composerInputRef: { current: null },
    setDialog: setDialogSpy,
  });
  return (
    <ChatSidebarFrame
      active={actions.active}
      collapsed={false}
      width={260}
      dragging={null}
      sidebarRef={useRef<HTMLElement>(null)}
      resizerRef={useRef<HTMLDivElement>(null)}
      onResizeStart={() => {}}
      onClose={() => {}}
      repos={actions.repos}
      sections={actions.sections}
      archivedRepos={actions.archivedRepos}
      onThreadSelect={actions.handleThreadSelect}
      onThreadAction={actions.handleThreadAction}
      onCopyThreadId={actions.handleCopyThreadId}
      onAddWorkspace={actions.handleAddWorkspace}
      onRemoveWorkspace={actions.handleRemoveWorkspace}
      onWorkspaceAlias={actions.handleWorkspaceAlias}
      onSetWorkspaceArchived={actions.handleSetWorkspaceArchived}
      onSetWorkspacePinned={actions.handleSetWorkspacePinned}
      onNewWorktree={actions.handleNewWorktree}
      onDeleteWorktree={actions.handleDeleteWorktree}
      onNewSessionInWorkspace={actions.handleNewSessionInWorkspace}
      onNewSession={actions.handleNewSession}
      onReorderWorkspaces={actions.handleReorderWorkspaces}
      onDropWorkspaceToSection={actions.handleDropWorkspaceToSection}
      onCreateGroup={actions.handleCreateGroup}
    />
  );
}

describe("sidebar active monitor", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    localStorage.clear();
    await i18n.changeLanguage("en");
    collapseSidebarOnMobile.mockClear();
    useSplitStore.getState().resetLayout();
    useChatStore.setState({
      workspaces,
      sessions: [review],
      active: foreground,
      activeEngine: "codex",
      openTabs: [foreground],
      streamingByKey: {},
      retryingByKey: {},
      bySession: {},
      pendingPlanReviewsByKey: {},
      unseen: {},
      unseenErrors: {},
      archivedWorkspaces: [],
    });
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useBrowserStore.setState({ tabs: [], activeId: null });
    useFilesStore.setState({ openFiles: [], fileStates: {}, activeFilePath: null, lineLocation: null, dirtyPaths: {} });
    usePluginHubStore.setState({ open: false, active: false });
    usePluginTabsStore.setState({ tabs: [], activeId: null });
    useBetaFeaturesStore.setState({ features: {} });
    useReleaseNotesTabStore.getState().close();
    useSplitStore.getState().resetLayout();
    settledRuns.clear();
    vi.restoreAllMocks();
  });

  async function render(extra?: ReactNode) {
    await act(async () => root.render(
      <MemoryRouter>
        <Sidebar />
        {extra}
      </MemoryRouter>,
    ));
  }

  function monitor() {
    return container.querySelector("aside section[aria-labelledby]");
  }

  function row(title: string) {
    const match = Array.from(monitor()?.querySelectorAll("li button") ?? []).find(
      (button) => button.querySelector("[title]")?.getAttribute("title") === title,
    );
    if (!(match instanceof HTMLButtonElement)) throw new Error(`No monitor row for ${title}`);
    return match;
  }

  function showPendingSessions() {
    useChatStore.setState({
      openTabs: [foreground, pending],
      streamingByKey: { [pendingKey]: true },
      bySession: { "codex/review": { ...EMPTY_SESSION, messages: [grant] } },
    });
  }

  it("adds no section while idle and removes it when the final session settles", async () => {
    await render();
    expect(monitor()).toBeNull();

    await act(async () => useChatStore.setState({ streamingByKey: { [pendingKey]: true } }));
    expect(monitor()?.textContent).toContain("Active (1)");
    await act(async () => useChatStore.setState({ streamingByKey: {} }));

    expect(monitor()).toBeNull();
  });

  it("renders OMP ACP permissions as approvals and ordinary OMP questions as answers", async () => {
    useChatStore.setState({
      sessions: [
        { ...review, engine: "omp", sessionId: "omp-permission", customTitle: "OMP permission" },
        { ...review, engine: "omp", sessionId: "omp-question", customTitle: "OMP question" },
      ],
    });
    await render();

    await act(async () => handleEngineEvents([
      {
        engine: "omp", sessionId: "omp-permission", runId: "omp-permission-run", seq: 1, kind: "question",
        data: {
          requestId: "omp-acp-perm-1-7",
          toolUseId: "tool-1",
          input: {
            questions: [{ question: "Edit file?", header: "OMP", multiSelect: false, options: [{ label: "Allow" }, { label: "Reject" }] }],
            ompAcpPermission: {
              rpcId: 7, daemonId: 1,
              options: { Allow: "allow", Reject: "reject" },
              kinds: { Allow: "allow_once", Reject: "reject_once" },
            },
          },
        },
      },
      {
        engine: "omp", sessionId: "omp-question", runId: "omp-question-run", seq: 1, kind: "question",
        data: { requestId: "ask-1", input: { questions: [{ question: "Which file?", options: [{ label: "README" }] }] } },
      },
    ], {
      set: useChatStore.setState,
      get: useChatStore.getState,
      drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(),
      upsertSessionMeta: vi.fn(),
    }));

    expect(row("OMP permission").textContent).toContain("Awaiting approval");
    expect(row("OMP question").textContent).toContain("Awaiting answer");
    runRouting.delete("omp-permission-run");
    runRouting.delete("omp-question-run");
  });

  it("matches the visible question while a previous turn's approval settles late", async () => {
    const active = { engine: "claude", sessionId: review.sessionId, workspacePath: review.workspacePath };
    const stale: Message = {
      seq: 1, role: "question", text: "Edit", ts: null,
      question: {
        runId: "old", requestId: "same", status: "pending", questions: [],
        permission: { toolName: "Edit", input: {} },
      },
    };
    const current: Message = {
      seq: 2, role: "question", text: "Which file?", ts: null,
      question: {
        runId: "current", requestId: "same", status: "pending",
        questions: [{ question: "Which file?", header: "File", options: [{ label: "README" }] }],
      },
    };
    useChatStore.setState({
      active, activeEngine: active.engine, sessions: [{ ...review, ...active }], openTabs: [active],
      bySession: { "claude/review": { ...EMPTY_SESSION, messages: [stale, current] } },
    });
    await render(<QuestionDock />);
    expect(container.textContent).toContain("Which file?");
    expect(row("Check API").textContent).toContain("Awaiting answer");

    const settle = (runId: string) => act(async () => handleEngineEvents([{
      engine: active.engine, sessionId: active.sessionId, runId, seq: 3,
      kind: "question_settled", data: { requestId: "same" },
    }], {
      set: useChatStore.setState, get: useChatStore.getState,
      drainQueue: vi.fn(), markUnseenIfBackground: vi.fn(), upsertSessionMeta: vi.fn(),
    }));
    await settle("old");
    expect(container.textContent).toContain("Which file?");
    expect(row("Check API").textContent).toContain("Awaiting answer");
    await settle("current");
    expect(container.textContent).not.toContain("Which file?");
    expect(monitor()).toBeNull();
  });

  it("renders the monitor before workspaces, with a count, statuses and collapse control", async () => {
    showPendingSessions();
    await render();

    const header = monitor()?.querySelector("button[aria-expanded]") as HTMLButtonElement;
    expect(header.textContent).toBe("Active (2)");
    const tab = container.querySelector('[role="tab"][aria-selected="true"]')!;
    expect(tab.textContent).toBe("Workspaces");
    const panel = document.getElementById(tab.getAttribute("aria-controls")!)!;
    expect(panel.contains(header)).toBe(true);
    const firstWorkspace = panel.querySelector("[data-workspace-id]")!;
    expect(firstWorkspace).not.toBeNull();
    expect(header.compareDocumentPosition(firstWorkspace) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect([...monitor()!.querySelectorAll("li button")]).toEqual([row("Check API"), row("New chat")]);
    expect(row("Check API").textContent).toContain("Awaiting approval");
    expect(row("Check API").textContent).toContain("· api");
    expect(row("New chat").textContent).toContain("Running");
    expect(row("New chat").textContent).toContain("· tools");
    expect(row("New chat").querySelector('img[alt="Claude"]')).not.toBeNull();

    await act(async () => header.click());
    expect(header.getAttribute("aria-expanded")).toBe("false");
    const list = document.getElementById(header.getAttribute("aria-controls")!);
    expect(list?.querySelector('[aria-hidden="true"][inert]')).not.toBeNull();
    await act(async () => header.click());
    expect(header.getAttribute("aria-expanded")).toBe("true");
    expect(row("Check API")).toBeTruthy();
  });

  it("dismisses other center surfaces and opens a session whose tab was closed", async () => {
    showPendingSessions();
    useBrowserStore.setState({
      tabs: [{ id: "browser", url: "https://example.com", title: "Browser" }],
      activeId: "browser",
    });
    usePluginHubStore.setState({ open: true, active: true });
    useReleaseNotesTabStore.getState().openTab();
    const dismiss = vi.spyOn(centerSurfaces, "dismissCenterSurfaces");
    await render();

    await act(async () => row("Check API").click());

    expect(dismiss).toHaveBeenCalledTimes(1);
    expect(useBrowserStore.getState()).toMatchObject({ activeId: null, tabs: [{ id: "browser" }] });
    expect(usePluginHubStore.getState()).toMatchObject({ open: true, active: false });
    expect(useReleaseNotesTabStore.getState()).toMatchObject({ open: true, active: false });
    expect(useChatStore.getState().active).toMatchObject({ sessionId: "review", workspacePath: review.workspacePath });
    expect(useChatStore.getState().openTabs).toContain(useChatStore.getState().active);
    expect(row("Check API").getAttribute("aria-current")).toBe("page");
    expect(collapseSidebarOnMobile).toHaveBeenCalledTimes(1);
  });

  it("focuses an existing draft pane and opens a new selection in that pane", async () => {
    showPendingSessions();
    const left = makePane(foreground);
    const right = makePane(pending);
    useSplitStore.setState({ root: makeBranch("row", left, right), focusedPaneId: left.id });
    installSplitSync();
    useReleaseNotesTabStore.getState().openTab();
    await render();

    await act(async () => row("New chat").click());
    expect(useReleaseNotesTabStore.getState().active).toBe(false);
    expect(useChatStore.getState().active).toBe(pending);
    expect(useSplitStore.getState().focusedPaneId).toBe(right.id);
    expect(useChatStore.getState().openTabs).toEqual([foreground, pending]);

    await act(async () => row("Check API").click());
    expect(paneIdForSession(useChatStore.getState().active)).toBe(right.id);
    expect(findPane(useSplitStore.getState().root, left.id)?.session).toBe(foreground);
    expect(useSplitStore.getState().focusedPaneId).toBe(right.id);
  });

  it("reopens a closed draft tab without starting or duplicating a turn", async () => {
    const live = { ...EMPTY_SESSION, streaming: true };
    useChatStore.setState({
      bySession: { [pendingKey]: live },
      streamingByKey: { [pendingKey]: true },
    });
    await render();

    await act(async () => row("New chat").click());
    expect(useChatStore.getState().openTabs).toEqual([foreground, pending]);
    expect(useChatStore.getState().active).toEqual(pending);
    expect(useChatStore.getState().bySession[pendingKey]).toBe(live);
  });

  function completedMonitor() {
    return Array.from(container.querySelectorAll("aside section[aria-labelledby]")).find(
      (section) => section.querySelector("button[aria-expanded]")?.textContent?.startsWith("Unread updates"),
    ) ?? null;
  }

  function completedRow(title: string) {
    const match = Array.from(completedMonitor()?.querySelectorAll("li button") ?? []).find(
      (button) => button.querySelector("[title]")?.getAttribute("title") === title,
    );
    if (!(match instanceof HTMLButtonElement)) throw new Error(`No completed row for ${title}`);
    return match;
  }

  it("lists only green-dot unseen sessions with a collapsible header and hides when all are read", async () => {
    const other = { ...review, sessionId: "other", customTitle: "Other done" };
    useChatStore.setState({
      sessions: [review, other],
      openTabs: [foreground],
      active: foreground,
      unseen: { "codex/review": true },
    });
    await render();

    const header = completedMonitor()?.querySelector("button[aria-expanded]") as HTMLButtonElement;
    expect(header.textContent).toBe("Unread updates (1)");
    expect(completedRow("Check API").textContent).toContain("Unread update");
    expect(completedRow("Check API").textContent).toContain("· api");
    expect(completedRow("Check API").querySelector(".sidebar-thread-status-unseen")).not.toBeNull();
    expect(completedMonitor()?.querySelectorAll("li")).toHaveLength(1);
    expect(completedMonitor()?.textContent).not.toContain("Other done");

    await act(async () => header.click());
    expect(header.getAttribute("aria-expanded")).toBe("false");

    await act(async () => useChatStore.setState({ unseen: {} }));
    expect(completedMonitor()).toBeNull();
  });

  it("renders below Active, opens a clicked session, clears its unseen flag and drops it from the list", async () => {
    const other = { ...review, sessionId: "other", customTitle: "Other done" };
    useChatStore.setState({
      sessions: [review, other],
      openTabs: [foreground],
      active: foreground,
      unseen: { "codex/review": true, "codex/other": true },
      streamingByKey: { [pendingKey]: true },
    });
    await render();

    const activeHeader = monitor()?.querySelector("button[aria-expanded]")!;
    const completedHeader = completedMonitor()?.querySelector("button[aria-expanded]")!;
    const firstWorkspace = container.querySelector("[data-workspace-id]")!;
    expect(activeHeader.compareDocumentPosition(completedHeader) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(completedHeader.compareDocumentPosition(firstWorkspace) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    await act(async () => completedRow("Check API").click());

    expect(useChatStore.getState().active).toMatchObject({ sessionId: "review", workspacePath: review.workspacePath });
    expect(useChatStore.getState().unseen["codex/review"]).toBeUndefined();
    expect(completedHeader.textContent).toBe("Unread updates (1)");
    expect(completedMonitor()?.querySelectorAll("li")).toHaveLength(1);
    expect(completedRow("Other done")).toBeTruthy();
  });

  it("preserves unread reminder when queued follow-up launch fails, respects read/cancel/late receipts", async () => {
    let emitEvents: ((batch: events.EngineEventPayload[]) => void) | undefined;
    vi.spyOn(events, "listenEngineEvents").mockImplementation(async (handler) => {
      emitEvents = handler;
      return () => {};
    });
    vi.spyOn(events, "listenSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(events, "listenComputerUseEscape").mockResolvedValue(() => {});
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined as never);
    vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });
    vi.spyOn(ipc, "interruptSession").mockResolvedValue(true as never);

    const sendDeferreds: Array<PromiseWithResolvers<{ runId: string; sessionId: string | null }>> = [];
    vi.spyOn(ipc, "sendMessage").mockImplementation(() => {
      const d = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
      sendDeferreds.push(d);
      return d.promise;
    });

    useChatStore.setState({ initialized: false });
    await useChatStore.getState().init();

    const reviewTab: ActiveSession = { engine: "codex", sessionId: "review", workspacePath: review.workspacePath };
    useChatStore.setState({
      workspaces,
      sessions: [review],
      openTabs: [foreground, reviewTab],
      active: foreground,
      bySession: {
        "codex/review": {
          ...EMPTY_SESSION,
          streaming: true,
          queue: [{ id: "q1", text: "next queued", images: [] }],
        },
      },
      streamingByKey: { "codex/review": true },
      unseen: {},
      unseenErrors: {},
    });
    await render();

    // 1) Turn 1 finishes in background -> drainQueue launches queued turn 2.
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "review", runId: "r-turn1", seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(sendDeferreds).toHaveLength(1);
    // While turn 2 is launching, Active monitor shows it and Unread updates hides it.
    expect(monitor()?.textContent).toContain("Check API");
    expect(completedMonitor()).toBeNull();

    // Turn 2 launch rejects with no trailing terminal event -> turn 1 unread reminder returns.
    await act(async () => {
      sendDeferreds[0].reject(new Error("spawn failed"));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useChatStore.getState().unseen["codex/review"]).toBe(true);
    expect(completedRow("Check API")).toBeTruthy();

    // 2) User reads session while a new send is launching -> failed launch must NOT resurrect unread.
    let launchPromise!: Promise<void>;
    await act(async () => {
      launchPromise = useChatStore.getState().send("retry", [], undefined, reviewTab);
      await Promise.resolve();
    });
    expect(sendDeferreds).toHaveLength(2);
    await act(async () => {
      await useChatStore.getState().selectSession("codex", "review", review.workspacePath);
    });
    expect(useChatStore.getState().unseen["codex/review"]).toBeUndefined();
    await act(async () => {
      sendDeferreds[1].reject(new Error("still failing"));
      await launchPromise;
    });
    expect(useChatStore.getState().unseen["codex/review"]).toBeUndefined();
    expect(completedMonitor()).toBeNull();

    // 3) Cancelled or superseded send resolving late must NOT clear a newer turn's unread reply.
    await act(async () => {
      useChatStore.setState({ active: foreground, unseen: { "codex/review": true } });
    });
    let cancelledSend!: Promise<void>;
    await act(async () => {
      cancelledSend = useChatStore.getState().send("stale send", [], undefined, reviewTab);
      await Promise.resolve();
    });
    expect(sendDeferreds).toHaveLength(3);
    await act(async () => {
      await useChatStore.getState().interrupt(reviewTab);
    });
    // A newer turn completes in background and marks unread before stale receipt arrives.
    await act(async () => {
      useChatStore.setState({ unseen: { "codex/review": true } });
      sendDeferreds[2].resolve({ runId: "stale-run", sessionId: "review" });
      await cancelledSend;
    });
    expect(useChatStore.getState().unseen["codex/review"]).toBe(true);
    runRouting.delete("stale-run");
    untrackRun("stale-run");
  });

  it("marks split panes unseen when document is hidden or covered, preserves unread on background split, clears on return", async () => {
    let emitEvents: ((batch: events.EngineEventPayload[]) => void) | undefined;
    vi.spyOn(events, "listenEngineEvents").mockImplementation(async (handler) => {
      emitEvents = handler;
      return () => {};
    });
    vi.spyOn(events, "listenSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(events, "listenComputerUseEscape").mockResolvedValue(() => {});
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined as never);
    vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });

    useChatStore.setState({ initialized: false });
    await useChatStore.getState().init();

    const reviewTab: ActiveSession = { engine: "codex", sessionId: "review", workspacePath: review.workspacePath };
    const fgMeta: SessionMeta = { ...review, sessionId: "foreground", workspacePath: foreground.workspacePath, customTitle: "Foreground chat" };
    const left = makePane(reviewTab);
    const right = makePane(foreground);
    useSplitStore.setState({ root: makeBranch("row", left, right), focusedPaneId: right.id });
    useChatStore.setState({
      workspaces,
      sessions: [review, fgMeta],
      openTabs: [reviewTab, foreground],
      active: foreground,
      unseen: {},
      unseenErrors: {},
    });
    await render();

    // 1) document.hidden === true -> non-focused left pane finishes -> marked unseen.
    const hiddenSpy = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "review", runId: "r-hidden", seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(useChatStore.getState().unseen["codex/review"]).toBe(true);
    expect(completedRow("Check API")).toBeTruthy();

    // Returning page to visible clears visible split panes' unseen flags.
    hiddenSpy.mockReturnValue(false);
    await act(async () => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(useChatStore.getState().unseen["codex/review"]).toBeUndefined();
    hiddenSpy.mockRestore();

    // 2) File editor covers both split panes -> BOTH focused and unfocused panes get unseen.
    await act(async () => {
      useFilesStore.setState({ openFiles: ["/a.ts"], activeFilePath: "/a.ts" });
    });
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "review", runId: "r-cov-1", seq: 1, kind: "done", data: { usage: null } },
      { engine: "codex", sessionId: "foreground", runId: "r-cov-2", seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(useChatStore.getState().unseen["codex/review"]).toBe(true);
    expect(useChatStore.getState().unseen["codex/foreground"]).toBe(true);

    // Returning from file editor clears both visible split panes.
    await act(async () => {
      useFilesStore.setState({ activeFilePath: null });
    });
    expect(useChatStore.getState().unseen["codex/review"]).toBeUndefined();
    expect(useChatStore.getState().unseen["codex/foreground"]).toBeUndefined();

    // 3) PluginHub active + right-click split right -> chat still covered, unseen NOT cleared until return.
    await act(async () => {
      usePluginHubStore.setState({ open: true, active: true });
      useChatStore.setState({ unseen: { "codex/review": true } });
    });
    await act(async () => openSessionBeside(reviewTab, "right"));
    expect(useChatStore.getState().unseen["codex/review"]).toBe(true);
    await act(async () => usePluginHubStore.getState().deactivate());
    expect(useChatStore.getState().unseen["codex/review"]).toBeUndefined();

    // 4) Disabled beta browser and uninstalled plugin tab do NOT count as covering chat.
    await act(async () => {
      useBetaFeaturesStore.setState({ features: { newBrowser: false } });
      useBrowserStore.setState({ tabs: [{ id: "b1", url: "https://a", title: "B" }], activeId: "b1" });
      usePluginTabsStore.setState({ tabs: ["gone-plugin"], activeId: "gone-plugin" });
    });
    expect(centerSurfaces.isChatSurfaceInView()).toBe(true);
    const disposePlugin = centerTabRegistry.register({ id: "live-plugin", title: () => "Live", render: () => null });
    await act(async () => {
      usePluginTabsStore.setState({ tabs: ["live-plugin"], activeId: "live-plugin" });
    });
    expect(centerSurfaces.isChatSurfaceInView()).toBe(false);
    disposePlugin();
  });

  it("opens exact workspace on colliding engine/sessionId click, distinguishes failures, handles draft adoption & removed workspace", async () => {
    let emitEvents: ((batch: events.EngineEventPayload[]) => void) | undefined;
    vi.spyOn(events, "listenEngineEvents").mockImplementation(async (handler) => {
      emitEvents = handler;
      return () => {};
    });
    vi.spyOn(events, "listenSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(events, "listenComputerUseEscape").mockResolvedValue(() => {});
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined as never);
    vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });

    let sentRunId = "";
    const sendDeferred = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.spyOn(ipc, "sendMessage").mockImplementation((params) => {
      sentRunId = params.runId!;
      // Emit first-turn done BEFORE sendMessage returns native sessionId.
      queueMicrotask(() => {
        emitEvents!([
          { engine: "claude", sessionId: null, runId: params.runId!, seq: 1, kind: "done", data: { usage: null } },
        ]);
      });
      return sendDeferred.promise;
    });

    useChatStore.setState({ initialized: false });
    await useChatStore.getState().init();

    // 1) Colliding engine/sessionId across /work/api (active) and /work/ui (archived, later in list).
    const apiDup: SessionMeta = { ...review, sessionId: "dup", workspacePath: "/work/api", customTitle: "API dup" };
    const uiDup: SessionMeta = { ...review, sessionId: "dup", workspacePath: "/work/ui", customTitle: "UI dup" };
    const errMeta: SessionMeta = { ...review, sessionId: "err-1", workspacePath: "/work/api", customTitle: "Failed task" };
    useChatStore.setState({
      workspaces,
      archivedWorkspaces: ["0"], // /work/ui is archived
      sessions: [apiDup, uiDup, errMeta],
      openTabs: [foreground, pending],
      active: foreground,
      unseen: { "codex/dup": true },
      unseenErrors: {},
    });
    await render();

    // Background error event shows red dot + Execution failed.
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "err-1", runId: "r-err", seq: 1, kind: "error", data: "crashed" },
    ]));
    expect(completedRow("Failed task").textContent).toContain("Execution failed");
    expect(completedRow("Failed task").querySelector(".sidebar-thread-status-error")).not.toBeNull();

    // Clicking colliding row opens /work/api (the displayed workspace), not archived /work/ui.
    const dupBtn = completedRow("API dup");
    dupBtn.focus();
    await act(async () => dupBtn.click());
    expect(useChatStore.getState().active).toMatchObject({ engine: "codex", sessionId: "dup", workspacePath: "/work/api" });

    // Keyboard-focused final row removal moves focus off document.body.
    const errBtn = completedRow("Failed task");
    errBtn.focus();
    await act(async () => errBtn.click());
    expect(completedMonitor()).toBeNull();
    expect(document.activeElement).not.toBe(document.body);

    // 2) First-turn done arrives before sendMessage resolves with native sessionId.
    let firstSend!: Promise<void>;
    await act(async () => {
      useChatStore.setState({ active: foreground, openTabs: [foreground, pending] });
      firstSend = useChatStore.getState().send("hello", [], undefined, pending);
      await Promise.resolve();
      await Promise.resolve();
    });
    // Never writes a draft key into unseen.
    expect(Object.keys(useChatStore.getState().unseen).some((k) => k.startsWith("new:"))).toBe(false);
    await act(async () => {
      sendDeferred.resolve({ runId: sentRunId, sessionId: "adopted-1" });
      await firstSend;
    });
    expect(useChatStore.getState().unseen["claude/adopted-1"]).toBe(true);
    expect(completedMonitor()?.textContent).toContain("hello");

    // 3) Late done for a removed workspace does not reappear in Unread updates.
    await act(async () => {
      useChatStore.setState({
        workspaces: [workspaces[0]], // remove /work/api and D:\work\tools
        archivedWorkspaces: [],
        unseen: {},
        unseenErrors: {},
      });
      emitEvents!([
        { engine: "codex", sessionId: "err-1", runId: "r-late-removed", seq: 1, kind: "done", data: { usage: null } },
      ]);
    });
    expect(completedMonitor()).toBeNull();
  });

  it("skips unseen for visible split panes and draft keys, clears unseen on split focus or new send", async () => {
    let emitEvents: ((batch: events.EngineEventPayload[]) => void) | undefined;
    vi.spyOn(events, "listenEngineEvents").mockImplementation(async (handler) => {
      emitEvents = handler;
      return () => {};
    });
    vi.spyOn(events, "listenSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(events, "listenComputerUseEscape").mockResolvedValue(() => {});
    vi.spyOn(ipc, "sendMessage").mockResolvedValue({ runId: "send-run", sessionId: "other" });
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined as never);
    vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });

    useChatStore.setState({ initialized: false });
    await useChatStore.getState().init();

    const reviewTab: ActiveSession = { engine: "codex", sessionId: "review", workspacePath: review.workspacePath };
    const otherMeta: SessionMeta = { ...review, sessionId: "other", customTitle: "Other done" };
    const otherTab: ActiveSession = { engine: "codex", sessionId: "other", workspacePath: review.workspacePath };
    const left = makePane(reviewTab);
    const right = makePane(foreground);
    useSplitStore.setState({ root: makeBranch("row", left, right), focusedPaneId: right.id });
    useChatStore.setState({
      workspaces,
      sessions: [review, otherMeta],
      openTabs: [reviewTab, foreground, otherTab, pending],
      active: foreground,
      archivedWorkspaces: [],
      unseen: {},
    });
    await render();

    // 1) Non-focused split pane (`codex/review`) finishes while chat surface is in view -> NOT marked unseen.
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "review", runId: "r-split", seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(useChatStore.getState().unseen["codex/review"]).toBeUndefined();
    expect(completedMonitor()).toBeNull();

    // 2) Draft failure before native sessionId (`new:claude:...`) -> NOT marked unseen (no sticky orphan key).
    routeRun("r-draft", pendingKey);
    try {
      await act(async () => {
        useChatStore.setState({ bySession: { [pendingKey]: { ...EMPTY_SESSION, streaming: true } } });
        emitEvents!([
          { engine: "claude", sessionId: null, runId: "r-draft", seq: 1, kind: "error", data: "boom" },
        ]);
      });
      expect(Object.keys(useChatStore.getState().unseen).some((k) => k.startsWith("new:"))).toBe(false);
    } finally {
      runRouting.delete("r-draft");
      untrackRun("r-draft");
    }

    // 3) Off-screen background tab (`codex/other`) finishes -> marked unseen & shown in Completed.
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "other", runId: "r-bg", seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(useChatStore.getState().unseen["codex/other"]).toBe(true);
    expect(completedRow("Other done")).toBeTruthy();

    // 4) Split pane holding an unseen session clears unseen on focusPane even if active already matches.
    await act(async () => {
      useChatStore.setState({ active: reviewTab, unseen: { "codex/review": true, "codex/other": true } });
    });
    expect(useChatStore.getState().unseen["codex/review"]).toBe(true);
    await act(async () => useSplitStore.getState().focusPane(left.id));
    expect(useChatStore.getState().unseen["codex/review"]).toBeUndefined();

    // 5) Starting a new send on an unseen session clears its stale unseen flag immediately.
    await act(async () => {
      await useChatStore.getState().send("follow up", [], undefined, otherTab);
    });
    expect(useChatStore.getState().unseen["codex/other"]).toBeUndefined();
    runRouting.delete("send-run");
    untrackRun("send-run");
  });

  it("preserves sibling remote workspace drafts/attachments/unseen on removeWorkspace and blocks late done if listWorkspaces fails", async () => {
    let emitEvents: ((batch: events.EngineEventPayload[]) => void) | undefined;
    vi.spyOn(events, "listenEngineEvents").mockImplementation(async (handler) => {
      emitEvents = handler;
      return () => {};
    });
    vi.spyOn(events, "listenSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(events, "listenComputerUseEscape").mockResolvedValue(() => {});
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined as never);

    const wsA: Workspace = { id: "ws-a", path: "/remote/a", name: "remote-a", lastOpenedAt: null, sortOrder: 0, groupId: null };
    const wsB: Workspace = { id: "ws-b", path: "/remote/b", name: "remote-b", lastOpenedAt: null, sortOrder: 1, groupId: null };
    const sessA: SessionMeta = {
      ...review, sessionId: "shared-1", workspacePath: wsA.path, customTitle: "Remote A",
      remote: true, remotePath: "/srv/a/shared-1.jsonl",
    };
    const sessB: SessionMeta = {
      ...review, sessionId: "shared-1", workspacePath: wsB.path, customTitle: "Remote B",
      remote: true, remotePath: "/srv/b/shared-1.jsonl",
    };
    const key = "codex/shared-1";

    // Case 1: B tab closed, catalog refreshes to [B] BEFORE removeWorkspace resolves.
    const removeDeferred = Promise.withResolvers<void>();
    const removeSpy = vi.spyOn(ipc, "removeWorkspace").mockReturnValueOnce(removeDeferred.promise);
    vi.spyOn(ipc, "listWorkspaces").mockResolvedValueOnce([wsB]);
    useChatStore.setState({
      initialized: true,
      workspaces: [wsA, wsB],
      sessions: [sessA, sessB],
      openTabs: [foreground],
      active: foreground,
      drafts: { [key]: "draft in B" },
      composerAttachments: { [key]: { images: ["/tmp/b.png"], error: null } },
      unseen: { [key]: true },
      unseenErrors: {},
    });
    const removePromise = useChatStore.getState().removeWorkspace(wsA.id);
    // Catalog refreshes to only B while removeWorkspace is in flight.
    useChatStore.setState({ sessions: [sessB] });
    removeDeferred.resolve();
    await removePromise;
    expect(useChatStore.getState().drafts[key]).toBe("draft in B");
    expect(useChatStore.getState().composerAttachments[key]?.images).toEqual(["/tmp/b.png"]);
    expect(useChatStore.getState().unseen[key]).toBe(true);

    // Case 2: B tab open, catalog refreshes AFTER removeWorkspace resolves.
    removeSpy.mockResolvedValueOnce(undefined);
    vi.spyOn(ipc, "listWorkspaces").mockResolvedValueOnce([wsB]);
    useChatStore.setState({
      workspaces: [wsA, wsB],
      sessions: [sessA, sessB],
      openTabs: [foreground, { engine: "codex", sessionId: "shared-1", workspacePath: wsB.path }],
      drafts: { [key]: "draft in open B" },
      composerAttachments: { [key]: { images: ["/tmp/b2.png"], error: null } },
      unseen: { [key]: true },
    });
    await useChatStore.getState().removeWorkspace(wsA.id);
    expect(useChatStore.getState().drafts[key]).toBe("draft in open B");
    expect(useChatStore.getState().composerAttachments[key]?.images).toEqual(["/tmp/b2.png"]);
    expect(useChatStore.getState().unseen[key]).toBe(true);

    // Case 3: removeWorkspace succeeds, listWorkspaces fails, then late done arrives for removed workspace.
    useChatStore.setState({ initialized: false });
    await useChatStore.getState().init();
    const onlyA: SessionMeta = { ...review, sessionId: "only-a", workspacePath: wsA.path, customTitle: "Only A" };
    removeSpy.mockResolvedValueOnce(undefined);
    vi.spyOn(ipc, "listWorkspaces").mockRejectedValueOnce(new Error("db busy"));
    useChatStore.setState({
      workspaces: [wsA, wsB],
      sessions: [onlyA],
      openTabs: [foreground],
      active: foreground,
      unseen: {},
      unseenErrors: {},
    });
    await render();
    await act(async () => {
      await useChatStore.getState().removeWorkspace(wsA.id);
    });
    expect(useChatStore.getState().workspaces.map((w) => w.id)).toEqual([wsB.id]);
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "only-a", runId: "r-late-a", seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(completedMonitor()).toBeNull();
  });

  it("attributes unread monitor and sidebar clicks to the exact workspace via useChatTabs in both list orders", async () => {
    let emitEvents: ((batch: events.EngineEventPayload[]) => void) | undefined;
    vi.spyOn(events, "listenEngineEvents").mockImplementation(async (handler) => {
      emitEvents = handler;
      return () => {};
    });
    vi.spyOn(events, "listenSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(events, "listenComputerUseEscape").mockResolvedValue(() => {});
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined as never);
    const remoteLoadSpy = vi.spyOn(ipc, "loadRemoteSessionPage").mockResolvedValue({
      messages: [], nextBefore: null, subagentHistory: [],
    });
    vi.spyOn(ipc, "sendMessage").mockImplementation(async (params) => ({
      runId: params.runId!, sessionId: params.sessionId ?? "same-remote",
    }));

    useChatStore.setState({ initialized: false });
    await useChatStore.getState().init();

    const wsA: Workspace = { id: "ws-a", path: "/remote/a", name: "remote-a", lastOpenedAt: null, sortOrder: 0, groupId: null };
    const wsB: Workspace = { id: "ws-b", path: "/remote/b", name: "remote-b", lastOpenedAt: null, sortOrder: 1, groupId: null };
    const sessA: SessionMeta = {
      ...review, sessionId: "same-remote", workspacePath: wsA.path, customTitle: "Project A",
      remote: true, remotePath: "/srv/a/same-remote.jsonl",
    };
    const sessB: SessionMeta = {
      ...review, sessionId: "same-remote", workspacePath: wsB.path, customTitle: "Project B",
      remote: true, remotePath: "/srv/b/same-remote.jsonl",
    };
    const tabB: ActiveSession = { engine: "codex", sessionId: "same-remote", workspacePath: wsB.path };
    const tabA: ActiveSession = { engine: "codex", sessionId: "same-remote", workspacePath: wsA.path };

    // Order [A, B]: send in B, switch away, B finishes in background -> monitor shows B and click opens B.
    useChatStore.setState({
      workspaces: [wsA, wsB, workspaces[0]],
      archivedWorkspaces: [],
      sessions: [sessA, sessB],
      openTabs: [foreground, tabB],
      active: foreground,
      bySession: {},
      unseen: {},
      unseenErrors: {},
    });
    await render();
    await act(async () => {
      await useChatStore.getState().send("ping B", [], undefined, tabB);
    });
    const runB = [...runRouting.keys()][0];
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "same-remote", runId: runB, seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(completedRow("Project B").textContent).toContain("· b");
    expect(completedMonitor()?.textContent).not.toContain("Project A");
    await act(async () => completedRow("Project B").click());
    expect(useChatStore.getState().active).toMatchObject({ workspacePath: wsB.path });

    // Reversed order [B, A]: send in A, switch away, A finishes -> monitor shows A and click opens A.
    await act(async () => {
      useChatStore.setState({
        sessions: [sessB, sessA],
        openTabs: [foreground, tabA],
        active: foreground,
        bySession: {},
        unseen: {},
        unseenErrors: {},
      });
    });
    await act(async () => {
      await useChatStore.getState().send("ping A", [], undefined, tabA);
    });
    const runA = [...runRouting.keys()][0];
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "same-remote", runId: runA, seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(completedRow("Project A").textContent).toContain("· a");
    await act(async () => completedRow("Project A").click());
    expect(useChatStore.getState().active).toMatchObject({ workspacePath: wsA.path });

    // Archive workspace A, click visible B in regular sidebar list -> loads B's remote history.
    remoteLoadSpy.mockClear();
    await act(async () => {
      useChatStore.setState({
        archivedWorkspaces: [wsA.id],
        sessions: [sessA, sessB],
        openTabs: [foreground],
        active: foreground,
        bySession: {},
        unseen: {},
      });
    });
    const sidebarB = [...container.querySelectorAll("button")].find((el) =>
      el.textContent?.includes("Project B") && !completedMonitor()?.contains(el),
    );
    expect(sidebarB).toBeTruthy();
    await act(async () => (sidebarB as HTMLButtonElement).click());
    expect(remoteLoadSpy).toHaveBeenCalledWith(wsB.path, "codex", "same-remote", sessB.remotePath, 100, undefined);
  });

  it("preserves unread errors across surface switches and flags split panes under fullscreen overlays", async () => {
    let emitEvents: ((batch: events.EngineEventPayload[]) => void) | undefined;
    vi.spyOn(events, "listenEngineEvents").mockImplementation(async (handler) => {
      emitEvents = handler;
      return () => {};
    });
    vi.spyOn(events, "listenSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(events, "listenComputerUseEscape").mockResolvedValue(() => {});
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined as never);
    vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });

    useChatStore.setState({ initialized: false });
    await useChatStore.getState().init();

    const metaA: SessionMeta = { ...review, sessionId: "sess-a", customTitle: "Session A" };
    const metaB: SessionMeta = { ...review, sessionId: "sess-b", customTitle: "Session B" };
    const tabA: ActiveSession = { engine: "codex", sessionId: "sess-a", workspacePath: review.workspacePath };
    const tabB: ActiveSession = { engine: "codex", sessionId: "sess-b", workspacePath: review.workspacePath };

    // 1) Viewing file over solo A: A errors, B finishes, user clicks only B -> A's red dot survives.
    useChatStore.setState({
      workspaces,
      sessions: [metaA, metaB],
      openTabs: [tabA, tabB],
      active: tabA,
      unseen: {},
      unseenErrors: {},
    });
    await render();
    await act(async () => {
      useFilesStore.setState({ openFiles: ["/a.ts"], activeFilePath: "/a.ts" });
    });
    await act(async () => emitEvents!([
      { engine: "codex", sessionId: "sess-a", runId: "r-a-err", seq: 1, kind: "error", data: "boom" },
      { engine: "codex", sessionId: "sess-b", runId: "r-b-ok", seq: 1, kind: "done", data: { usage: null } },
    ]));
    expect(useChatStore.getState().unseen["codex/sess-a"]).toBe(true);
    expect(useChatStore.getState().unseenErrors?.["codex/sess-a"]).toBe(true);
    expect(useChatStore.getState().unseen["codex/sess-b"]).toBe(true);
    await act(async () => completedRow("Session B").click());
    expect(useChatStore.getState().unseen["codex/sess-b"]).toBeUndefined();
    expect(useChatStore.getState().unseen["codex/sess-a"]).toBe(true);
    expect(useChatStore.getState().unseenErrors?.["codex/sess-a"]).toBe(true);

    // 2) File editor -> PluginHub direct switch does not clear split panes' unread.
    const left = makePane(tabA);
    const right = makePane(tabB);
    useSplitStore.setState({ root: makeBranch("row", left, right), focusedPaneId: right.id });
    await act(async () => {
      useFilesStore.setState({ openFiles: ["/a.ts"], activeFilePath: "/a.ts" });
      useChatStore.setState({
        active: tabB,
        unseen: { "codex/sess-a": true, "codex/sess-b": true },
        unseenErrors: { "codex/sess-a": true },
      });
    });
    await act(async () => {
      useFilesStore.getState().clearActiveFile();
      usePluginHubStore.getState().activate();
    });
    expect(useChatStore.getState().unseen["codex/sess-a"]).toBe(true);
    expect(useChatStore.getState().unseen["codex/sess-b"]).toBe(true);
    // Returning to visible split clears both panes.
    await act(async () => usePluginHubStore.getState().deactivate());
    expect(useChatStore.getState().unseen["codex/sess-a"]).toBeUndefined();
    expect(useChatStore.getState().unseen["codex/sess-b"]).toBeUndefined();

    // 3) Fullscreen overlay (settings / plugin page) covers split -> unfocused left pane error gets red dot.
    const releaseOverlay = centerSurfaces.registerFullscreenChatOverlay();
    try {
      expect(centerSurfaces.isChatSurfaceInView()).toBe(false);
      await act(async () => emitEvents!([
        { engine: "codex", sessionId: "sess-a", runId: "r-overlay-err", seq: 1, kind: "error", data: "overlay fail" },
      ]));
      expect(useChatStore.getState().unseen["codex/sess-a"]).toBe(true);
      expect(useChatStore.getState().unseenErrors?.["codex/sess-a"]).toBe(true);
      expect(completedRow("Session A").textContent).toContain("Execution failed");
    } finally {
      await act(async () => releaseOverlay());
    }
    expect(useChatStore.getState().unseen["codex/sess-a"]).toBeUndefined();
  });

  it("does not re-flag a draft turn already viewed before late sessionId acknowledgement", async () => {
    let emitEvents: ((batch: events.EngineEventPayload[]) => void) | undefined;
    vi.spyOn(events, "listenEngineEvents").mockImplementation(async (handler) => {
      emitEvents = handler;
      return () => {};
    });
    vi.spyOn(events, "listenSessionsChanged").mockResolvedValue(() => {});
    vi.spyOn(events, "listenComputerUseEscape").mockResolvedValue(() => {});
    vi.spyOn(ipc, "rescanSessions").mockResolvedValue(undefined as never);
    vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({ messages: [], nextBefore: null, subagentHistory: [] });

    let sentRunId = "";
    const sendDeferred = Promise.withResolvers<{ runId: string; sessionId: string | null }>();
    vi.spyOn(ipc, "sendMessage").mockImplementation((params) => {
      sentRunId = params.runId!;
      queueMicrotask(() => {
        emitEvents!([
          { engine: "claude", sessionId: null, runId: params.runId!, seq: 1, kind: "done", data: { usage: null } },
        ]);
      });
      return sendDeferred.promise;
    });

    useChatStore.setState({ initialized: false });
    await useChatStore.getState().init();
    useChatStore.setState({ workspaces, sessions: [], openTabs: [foreground, pending], active: foreground, unseen: {}, unseenErrors: {} });

    // Send from background draft -> done arrives first (stores pendingUnseen).
    let sendPromise!: Promise<boolean>;
    await act(async () => {
      sendPromise = useChatStore.getState().send("draft prompt", [], undefined, pending);
      await Promise.resolve();
      await Promise.resolve();
    });
    // User switches to the draft tab, reads it, then switches back to foreground.
    await act(async () => {
      useChatStore.getState().focusTab(pending.engine, null, pending.workspacePath);
      useChatStore.getState().focusTab(foreground.engine, foreground.sessionId, foreground.workspacePath);
    });
    // Now the late acknowledgement arrives with native sessionId -> must NOT re-flag unread.
    await act(async () => {
      sendDeferred.resolve({ runId: sentRunId, sessionId: "viewed-draft-1" });
      await sendPromise;
    });
    expect(useChatStore.getState().unseen["claude/viewed-draft-1"]).toBeUndefined();
  });

  it("retries failed first-page history load while preserving and deduplicating live messages, and clears flag on reload", async () => {
    const loadSpy = vi.spyOn(ipc, "loadSessionPage");
    const firstLoad = Promise.withResolvers<{ messages: Message[]; nextBefore: number | null; subagentHistory: Message[] }>();
    loadSpy.mockReturnValueOnce(firstLoad.promise);

    const key = "codex/review";
    useChatStore.setState({
      workspaces,
      sessions: [review],
      openTabs: [foreground],
      active: foreground,
      bySession: {},
    });

    // Start first-page history load; while in flight, a live message arrives.
    const select1 = useChatStore.getState().selectSession("codex", "review", review.workspacePath);
    const liveMsg: Message = { seq: 1, role: "assistant", text: "live reply", ts: null };
    useChatStore.setState((s) => ({
      bySession: { ...s.bySession, [key]: { ...s.bySession[key], messages: [liveMsg] } },
    }));
    firstLoad.reject(new Error("disk timeout"));
    await select1;
    expect(useChatStore.getState().bySession[key].historyLoadFailed).toBe(true);

    // Retry via selectSession: must issue a new load, keep & deduplicate live message, and clear flag.
    loadSpy.mockResolvedValueOnce({
      messages: [
        { seq: 1, role: "user", text: "earlier", ts: null },
        { seq: 2, role: "assistant", text: "live reply", ts: null },
      ],
      nextBefore: null,
      subagentHistory: [],
    });
    await useChatStore.getState().selectSession("codex", "review", review.workspacePath);
    expect(loadSpy).toHaveBeenCalledTimes(2);
    expect(useChatStore.getState().bySession[key].historyLoadFailed).toBe(false);
    expect(useChatStore.getState().bySession[key].messages.map((m) => m.text)).toEqual(["earlier", "live reply"]);

    // Manual reloadSession also clears historyLoadFailed.
    useChatStore.setState((s) => ({
      bySession: { ...s.bySession, [key]: { ...s.bySession[key], historyLoadFailed: true } },
    }));
    loadSpy.mockResolvedValueOnce({
      messages: [{ seq: 1, role: "user", text: "reloaded", ts: null }],
      nextBefore: null,
      subagentHistory: [],
    });
    await useChatStore.getState().reloadSession(review);
    expect(useChatStore.getState().bySession[key].historyLoadFailed).toBe(false);
  });
});
