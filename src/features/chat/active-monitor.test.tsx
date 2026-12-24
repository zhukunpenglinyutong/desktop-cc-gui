import { act, useMemo, useRef, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useBrowserStore } from "@/features/browser/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { useReleaseNotesTabStore } from "@/features/update/notes-tab";
import * as events from "@/lib/events";
import i18n from "@/lib/i18n";
import { ipc, type Message, type SessionMeta, type Workspace } from "@/lib/ipc";
import { ChatSidebarFrame } from "./ChatSidebarFrame";
import * as centerSurfaces from "./center-surfaces";
import { QuestionDock } from "./components/QuestionDock";
import { installSplitSync, paneIdForSession, useSplitStore } from "./split/store";
import { findPane, makeBranch, makePane } from "./split/tree";
import { sessionKey, useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import type { ActiveSession } from "./store/persistence";
import { EMPTY_SESSION, routeRun, runRouting, untrackRun } from "./store/stream";
import { useChatSidebar } from "./use-chat-sidebar";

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

function Sidebar() {
  const sessions = useChatStore((s) => s.sessions);
  const sessionById = useMemo(() => new Map(
    sessions.map((session) => [sessionKey(session.engine, session.sessionId, session.workspacePath), session]),
  ), [sessions]);
  const actions = useChatSidebar({
    sessionById,
    threadStreaming: [],
    threadRetrying: [],
    collapseSidebarOnMobile,
    composerInputRef: { current: null },
    setDialog: () => {},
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
    });
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useBrowserStore.setState({ tabs: [], activeId: null });
    usePluginHubStore.setState({ open: false, active: false });
    useReleaseNotesTabStore.getState().close();
    useSplitStore.getState().resetLayout();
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
      (section) => section.querySelector("button[aria-expanded]")?.textContent?.startsWith("Completed"),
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
    expect(header.textContent).toBe("Completed (1)");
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
    expect(completedHeader.textContent).toBe("Completed (1)");
    expect(completedMonitor()?.querySelectorAll("li")).toHaveLength(1);
    expect(completedRow("Other done")).toBeTruthy();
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
});
