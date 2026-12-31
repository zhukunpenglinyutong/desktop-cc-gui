import { act, useMemo, useRef, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useBrowserStore } from "@/features/browser/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { useReleaseNotesTabStore } from "@/features/update/notes-tab";
import i18n from "@/lib/i18n";
import type { Message, SessionMeta, Workspace } from "@/lib/ipc";
import { ChatSidebarFrame } from "./ChatSidebarFrame";
import * as centerSurfaces from "./center-surfaces";
import { QuestionDock } from "./components/QuestionDock";
import { installSplitSync, paneIdForSession, useSplitStore } from "./split/store";
import { findPane, makeBranch, makePane } from "./split/tree";
import { sessionKey, useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import type { ActiveSession } from "./store/persistence";
import { EMPTY_SESSION, runRouting } from "./store/stream";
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
      (button) => button.getAttribute("aria-label") === title,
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
    expect(monitor()?.querySelector("button[aria-expanded]")?.textContent).toBe("Active 1");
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
    expect(header.textContent).toBe("Active 2 1 pending");
    const panel = container.querySelector('#sidebar-workspaces-panel[role="region"]')!;
    expect(panel.closest('[aria-hidden="true"]')).toBeNull();
    const heading = document.getElementById(panel.getAttribute("aria-labelledby")!)!;
    expect(heading.tagName).toBe("H2");
    expect(heading.firstChild?.textContent?.trim()).toBe("Workspaces");
    expect(panel.contains(header)).toBe(true);
    const firstWorkspace = panel.querySelector("[data-workspace-id]")!;
    expect(firstWorkspace).not.toBeNull();
    expect(header.compareDocumentPosition(firstWorkspace) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect([...monitor()!.querySelectorAll("li button")]).toEqual([row("Check API"), row("New chat")]);
    expect(row("Check API").textContent).toBe("Check APIAwaiting approval");
    expect(row("Check API").title).toBe("Check API\nCodex CLI · Awaiting approval · /work/api");
    expect(row("New chat").textContent).toBe("New chat");
    expect(row("New chat").title).toBe("New chat\nClaude Code · Running · D:\\work\\tools");
    expect(monitor()!.querySelector("li img")).toBeNull();

    await act(async () => header.click());
    expect(header.getAttribute("aria-expanded")).toBe("false");
    expect(header.textContent).toBe("Active 2 1 pending");
    const list = document.getElementById(header.getAttribute("aria-controls")!);
    expect(list?.querySelector('[aria-hidden="true"][inert]')).not.toBeNull();
    await act(async () => header.click());
    expect(header.getAttribute("aria-expanded")).toBe("true");
    expect(row("Check API")).toBeTruthy();
  });

  it("expands only the active session and follows external selection without changing the row order", async () => {
    showPendingSessions();
    await render();
    const running = row("New chat");
    const approval = row("Check API");
    await act(async () => running.click());
    expect(running.getAttribute("aria-current")).toBe("page");
    expect(running.textContent).toBe("New chatRunning· tools");
    expect(running.querySelector('img[alt="Claude"]')).not.toBeNull();
    expect(approval.textContent).toBe("Check APIAwaiting approval");

    await act(async () => useChatStore.setState({ active: review }));
    expect(approval.getAttribute("aria-current")).toBe("page");
    expect(approval.textContent).toBe("Check APIAwaiting approval· api");
    expect(running.hasAttribute("aria-current")).toBe(false);
    expect(running.querySelector('[inert][aria-hidden="true"] img')).not.toBeNull();
    expect([...monitor()!.querySelectorAll("li button")]).toEqual([approval, running]);

    await act(async () => useChatStore.setState({ active: foreground }));
    expect(monitor()!.querySelector("li button[aria-current]")).toBeNull();
    expect(approval.querySelector('[inert][aria-hidden="true"]')).not.toBeNull();
    expect(approval.getAttribute("aria-description")).toBe("Codex CLI · Awaiting approval · /work/api");
  });

  it("truncates the selected title while keeping the full title in the tooltip and accessible name", async () => {
    const title = "检查 iOS 和 Android 应用的自动更新流程以及版本发布说明";
    useChatStore.setState({
      active: review,
      sessions: [{ ...review, customTitle: title }],
      streamingByKey: { "codex/review": true },
    });
    await render();

    const selected = row(title);
    expect(selected.getAttribute("aria-current")).toBe("page");
    expect(selected.querySelector(".truncate")?.textContent).toBe(title);
    expect(selected.title).toBe(`${title}\nCodex CLI · Running · /work/api`);
  });

  it("counts actionable sessions once and updates the collapsed header as requests settle", async () => {
    showPendingSessions();
    await act(async () => i18n.changeLanguage("zh"));
    await render();
    const header = monitor()!.querySelector<HTMLButtonElement>("button[aria-expanded]")!;
    await act(async () => header.click());
    const streamingByKey = { [pendingKey]: true, "codex/review": true } as const;
    await act(async () => useChatStore.setState({ streamingByKey }));
    expect(header.textContent).toBe("进行中 2 1 项待处理");
    await act(async () => useChatStore.setState({ bySession: {}, retryingByKey: { [pendingKey]: true } }));
    expect(header.textContent).toBe("进行中 2");
    expect(header.getAttribute("aria-expanded")).toBe("false");
    await act(async () => header.click());
    expect(row("Check API").textContent).toBe("Check API");
    expect(row("Check API").getAttribute("aria-description")).toContain("运行中");
    expect(row(i18n.t("chat.newChat")).getAttribute("aria-description")).toContain("重试中");
  });

  it("moves keyboard focus independently of the selected conversation", async () => {
    showPendingSessions();
    await render();
    const approval = row("Check API");
    const running = row("New chat");
    await act(async () => approval.click());
    approval.focus();
    const press = (key: string, ctrlKey = false) =>
      document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key, ctrlKey, bubbles: true, cancelable: true }));
    expect(press("ArrowDown", true)).toBe(true);
    expect(document.activeElement).toBe(approval);
    expect(press("ArrowDown")).toBe(false);
    expect(document.activeElement).toBe(running);
    press("Home");
    expect(document.activeElement).toBe(approval);
    press("End");
    expect(document.activeElement).toBe(running);
    press("ArrowUp");
    expect(document.activeElement).toBe(approval);
    expect(approval.getAttribute("aria-current")).toBe("page");
    expect(collapseSidebarOnMobile).toHaveBeenCalledTimes(1);
  });

  it("discards closing details after rapid selection reversals without losing the current row", async () => {
    showPendingSessions();
    await render();
    vi.useFakeTimers();
    try {
      for (const active of [pending, review, pending, foreground, pending]) {
        await act(async () => useChatStore.setState({ active }));
      }
      await act(async () => { vi.advanceTimersByTime(350); });
      expect(row("Check API").textContent).toBe("Check APIAwaiting approval");
      expect(row("New chat").textContent).toBe("New chatRunning· tools");
      expect(monitor()?.querySelectorAll('li button[aria-current]')).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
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
});
