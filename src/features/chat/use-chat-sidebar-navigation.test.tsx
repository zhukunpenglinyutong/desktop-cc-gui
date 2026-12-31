import { WS, SESSION, Harness, sidebar } from "./use-chat-sidebar-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { copyText } from "@/lib/clipboard";
import { pickDirectory } from "@/lib/platform";
import { ipc, type SessionMeta } from "@/lib/ipc";
import { useBrowserStore } from "@/features/browser/store";
import { useFilesStore } from "@/features/files/store";
import { useGitStore } from "@/features/git/store";
import { resetMissionStore, useMissionStore } from "@/features/mission/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { focusComposerWhenVisible } from "./focus-composer";
import { useChatStore } from "./store";
import { EMPTY_SESSION, routeRun, runRouting, untrackRun } from "./store/stream";
import { sessionFileLocation, useChatSidebar } from "./use-chat-sidebar";

let container: HTMLDivElement;
let root: Root;

/**
 * 中心面互斥：会话入口必须把中心区从其他面（插件中心页、插件页签、浏览器、
 * 任务工作台、文件、差异）切回对话，否则会话新建/选中了，画面却停在原处。
 */
describe("会话入口切回对话中心面", () => {
  beforeEach(async () => {
    useChatStore.setState({
      activeEngine: "codex",
      workspaces: [WS],
      sessions: [SESSION],
      openTabs: [],
      active: null,
      unseen: {},
    });
    useBrowserStore.setState({
      tabs: [{ id: "b1", url: "https://example.com", title: "example" }],
      activeId: "b1",
    });
    useFilesStore.setState({ activeFilePath: "/ws/a/x.ts" });
    useGitStore.setState({
      diffView: { workspacePath: "/ws/a", target: { file: "x.ts", staged: false } },
    });
    resetMissionStore();
    useMissionStore.setState({ open: true, active: true });
    usePluginHubStore.setState({ open: true, active: true, view: "market" });
    usePluginTabsStore.setState({ tabs: ["plugin:demo:main"], activeId: "plugin:demo:main" });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root.render(<Harness />);
    });
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    useBrowserStore.setState({ tabs: [], activeId: null });
    useFilesStore.setState({ activeFilePath: null });
    useGitStore.setState({ diffView: null });
    resetMissionStore();
    usePluginHubStore.setState({ open: false, active: false, view: "market" });
    usePluginTabsStore.setState({ tabs: [], activeId: null });
  });

  function expectOnlyChatLeft() {
    expect(usePluginHubStore.getState().active).toBe(false);
    expect(usePluginTabsStore.getState().activeId).toBeNull();
    expect(useBrowserStore.getState().activeId).toBeNull();
    expect(useMissionStore.getState().active).toBe(false);
    expect(useFilesStore.getState().activeFilePath).toBeNull();
    expect(useGitStore.getState().diffView).toBeNull();
  }

  it("新建会话（侧栏/+、快捷键走同一入口）切回对话", async () => {
    await act(async () => {
      sidebar.handleNewSession();
    });
    expectOnlyChatLeft();
    expect(useChatStore.getState().active).toEqual({
      engine: "codex",
      sessionId: null,
      workspacePath: "/ws/a",
    });
  });

  it("工作区行的 + 也切回对话", async () => {
    await act(async () => {
      sidebar.handleNewSessionInWorkspace("w1");
    });
    expectOnlyChatLeft();
    expect(useChatStore.getState().active).toMatchObject({ sessionId: null, workspacePath: "/ws/a" });
  });

  it("点击会话线程切回对话（草稿态走 focusTab）", async () => {
    await act(async () => {
      sidebar.handleThreadSelect("new:codex:/ws/a");
    });
    expectOnlyChatLeft();
  });

  it("新建浏览器页签时其他中心面让位（页签高亮与画面一致）", async () => {
    await act(async () => {
      sidebar.handleNewBrowser();
    });
    expect(usePluginHubStore.getState().active).toBe(false);
    expect(usePluginTabsStore.getState().activeId).toBeNull();
    expect(useMissionStore.getState().active).toBe(false);
    expect(useFilesStore.getState().activeFilePath).toBeNull();
    expect(useGitStore.getState().diffView).toBeNull();
    expect(useBrowserStore.getState().activeId).not.toBeNull();
  });
});

describe("会话右键：终端续接与文件定位", () => {
  const CLAUDE: SessionMeta = { ...SESSION, engine: "claude", sessionId: "12345678-abcd-4000-9000-123456789abc" };
  const UNSAFE: SessionMeta = { ...CLAUDE, sessionId: CLAUDE.sessionId + "\n" };
  const CODEX_UUID: SessionMeta = { ...SESSION, sessionId: "019a0000-0000-7000-8000-000000000001" };
  const OPENCODE: SessionMeta = { ...SESSION, engine: "opencode", sessionId: "ses_1", filePath: "/data/opencode.db\u001fses_1" };
  const REMOTE: SessionMeta = { ...SESSION, sessionId: "r-1", remote: true, remotePath: "/home/u/.codex/r-1.jsonl" };
  let handle: ReturnType<typeof useChatSidebar>;

  function MapHarness() {
    const sessions = [SESSION, OPENCODE, REMOTE, CLAUDE, UNSAFE, CODEX_UUID];
    handle = useChatSidebar({
      sessionById: new Map(sessions.map((session) => [`${session.engine}/${session.sessionId}`, session])),
      collapseSidebarOnMobile: () => {},
      composerInputRef: { current: null },
      setDialog: () => {},
    });
    return null;
  }

  beforeEach(async () => {
    vi.mocked(ipc.revealInFileManager).mockReset().mockResolvedValue(undefined);
    useChatStore.setState({ workspaces: [WS], sessions: [], openTabs: [], actionError: null });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => root.render(<MapHarness />));
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  it("复制原生 UUID 的续接命令并反馈失败，拒绝其他引擎和非法 ID", async () => {
    vi.mocked(copyText).mockClear().mockResolvedValueOnce(false);
    await act(async () => handle.handleThreadAction(`codex/${CODEX_UUID.sessionId}`, "copyClaudeResume"));
    await act(async () => handle.handleThreadAction(`claude/${UNSAFE.sessionId}`, "copyClaudeResume"));
    expect(copyText).not.toHaveBeenCalled();

    await act(async () => handle.handleThreadAction(`claude/${CLAUDE.sessionId}`, "copyClaudeResume"));
    expect(copyText).toHaveBeenCalledExactlyOnceWith(`claude --resume ${CLAUDE.sessionId}`);
    expect(useChatStore.getState().actionError).toBe(i18n.t("chat.copyClaudeResumeFailed"));

    await act(async () => useChatStore.setState({ actionError: null }));
    await act(async () => handle.handleThreadAction(`claude/${CLAUDE.sessionId}`, "copyClaudeResume"));
    expect(copyText).toHaveBeenCalledTimes(2);
    expect(useChatStore.getState().actionError).toBeNull();
  });

  it("本地给原文件路径，OpenCode 数据库会话给真实 db 文件，远端给环境内路径", () => {
    expect(sessionFileLocation(SESSION)).toBe("/local/s-1.jsonl");
    expect(sessionFileLocation(OPENCODE)).toBe("/data/opencode.db");
    expect(sessionFileLocation(REMOTE)).toBe("/home/u/.codex/r-1.jsonl");
  });

  it("打开文件路径在文件管理器中定位真实文件，失败时提示而不是静默", async () => {
    await act(async () => handle.handleThreadAction("opencode/ses_1", "reveal"));
    expect(ipc.revealInFileManager).toHaveBeenCalledWith("/data/opencode.db");

    vi.mocked(ipc.revealInFileManager).mockRejectedValueOnce(new Error("gone"));
    await act(async () => handle.handleThreadAction("codex/s-1", "reveal"));
    expect(useChatStore.getState().actionError).toContain("gone");
  });

  it("远端会话不调用本机文件管理器，直接说明原因", async () => {
    await act(async () => handle.handleThreadAction("codex/r-1", "reveal"));
    expect(ipc.revealInFileManager).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBeTruthy();
  });
});

describe("sidebar refresh keeps the current view until the refresh is accepted", () => {
  const A: SessionMeta = { ...SESSION, sessionId: "s-a", title: "A" };
  const B: SessionMeta = { ...SESSION, sessionId: "s-b", title: "B" };
  const tabA = { engine: "codex", sessionId: "s-a", workspacePath: "/ws/a" };
  const original = useChatStore.getState().reloadSession;
  let handle: ReturnType<typeof useChatSidebar>;

  function RefreshHarness() {
    handle = useChatSidebar({
      sessionById: new Map([A, B].map((session) => [`${session.engine}/${session.sessionId}`, session])),
      collapseSidebarOnMobile: () => {},
      composerInputRef: { current: null },
      setDialog: () => {},
    });
    return null;
  }

  beforeEach(async () => {
    useChatStore.setState({
      activeEngine: "codex",
      workspaces: [WS],
      sessions: [A, B],
      openTabs: [tabA],
      active: tabA,
      unseen: { "codex/s-b": true },
      actionError: null,
    });
    useBrowserStore.setState({
      tabs: [{ id: "b1", url: "https://example.com", title: "example" }],
      activeId: "b1",
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => root.render(<RefreshHarness />));
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState({ reloadSession: original });
    useBrowserStore.setState({ tabs: [], activeId: null });
  });

  it("stays on A, keeps B unread and keeps the open surface when the refresh is refused", async () => {
    const reloadSession = vi.fn(async () => {
      useChatStore.setState({ actionError: i18n.t("chat.sessionRefreshRunning") });
    });
    await act(async () => useChatStore.setState({ reloadSession }));
    await act(async () => handle.handleThreadAction("codex/s-b", "refresh"));

    expect(reloadSession).toHaveBeenCalledWith(B, expect.objectContaining({ onAccepted: expect.any(Function) }));
    const state = useChatStore.getState();
    expect(state.active).toEqual(tabA);
    expect(state.unseen["codex/s-b"]).toBe(true);
    expect(useBrowserStore.getState().activeId).toBe("b1");
  });

  it.each(["chat", "browser", "directory"])("keeps the newer %s selection while the host checks B", async mode => {
    const check = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(check.promise);
    const key = "codex/s-b";
    const directory = Promise.withResolvers<string | null>();
    routeRun("checking", key);
    try {
      await act(async () => useChatStore.setState({
        bySession: { [key]: { ...EMPTY_SESSION, streaming: true } },
        streamingByKey: { [key]: true },
      }));
      await act(async () => handle.handleThreadAction(key, "refresh"));
      if (mode === "directory") {
        vi.mocked(pickDirectory).mockReturnValueOnce(directory.promise);
        act(() => useChatStore.setState({ workspaceGroups: [{ id: "empty", name: "Empty", sortOrder: 0 }] }));
      }
      await act(async () => {
        if (mode === "chat") await useChatStore.getState().selectSession("codex", "s-c", WS.path);
        else if (mode === "directory") handle.handleGroupAction("empty", "newSession");
        else useBrowserStore.setState({ activeId: "b2" });
      });
      await act(async () => check.resolve([]));
      const state = useChatStore.getState();
      expect(state.active?.sessionId).toBe(mode === "chat" ? "s-c" : "s-a");
      expect(useBrowserStore.getState().activeId).toBe(mode === "browser" ? "b2" : "b1");
      expect(state.unseen[key]).toBe(true);
      expect(state.bySession[key].streaming).toBe(false);
    } finally {
      check.resolve([]);
      if (mode === "directory") {
        await act(async () => directory.resolve(null));
        act(() => useChatStore.setState({ workspaceGroups: [] }));
      }
      runRouting.delete("checking");
      untrackRun("checking");
    }
  });

  it("keeps the same pending chat in front when a previous refresh finishes", async () => {
    const draft = { ...tabA, sessionId: null };
    const accepted = Promise.withResolvers<void>();
    act(() => {
      useBrowserStore.setState({ activeId: null });
      useChatStore.setState({
        workspaces: [WS, { ...WS, id: "other", path: "/other" }],
        active: draft, openTabs: [draft],
        reloadSession: async (_session, options) => {
          await accepted.promise;
          options?.onAccepted?.();
        },
      });
    });
    act(() => handle.handleThreadAction("codex/s-b", "refresh"));
    await act(async () => handle.handleNewSession());
    await act(async () => accepted.resolve());
    expect(useChatStore.getState().active).toBe(draft);
    expect(useChatStore.getState().unseen["codex/s-b"]).toBe(true);
  });

  it("selects B and leaves the other surface once the refresh is accepted", async () => {
    await act(async () => useChatStore.setState({
      reloadSession: vi.fn(async (_session: SessionMeta, options?: { onAccepted?: () => void }) => {
        options?.onAccepted?.();
      }),
    }));

    await act(async () => handle.handleThreadAction("codex/s-b", "refresh"));

    const state = useChatStore.getState();
    expect(state.active).toMatchObject({ engine: "codex", sessionId: "s-b" });
    expect(state.unseen["codex/s-b"]).toBeFalsy();
    expect(useBrowserStore.getState().activeId).toBeNull();
  });

  it.each(["superseded", "unmounted"])("ignores an accepted refresh after the request is %s", async mode => {
    const accepted: (() => void)[] = [];
    await act(async () => useChatStore.setState({
      reloadSession: vi.fn(async (_session: SessionMeta, options?: { onAccepted?: () => void }) => {
        if (options?.onAccepted) accepted.push(options.onAccepted);
      }),
    }));
    await act(async () => handle.handleThreadAction("codex/s-b", "refresh"));
    if (mode === "superseded") {
      await act(async () => handle.handleThreadAction("codex/s-a", "refresh"));
    } else {
      await act(async () => root.render(null));
    }

    expect(accepted).toHaveLength(mode === "superseded" ? 2 : 1);
    await act(async () => accepted[0]());
    expect(useChatStore.getState().active).toEqual(tabA);
    expect(useChatStore.getState().unseen["codex/s-b"]).toBe(true);
    expect(useBrowserStore.getState().activeId).toBe("b1");
  });
});

describe("新建会话直接使用可用工作区", () => {
  const group = { id: "g", name: "线上服务器", sortOrder: 0 };
  const ops = { ...WS, id: "ops", path: "/srv/ops", name: "运维", groupId: group.id };
  beforeEach(async () => {
    useChatStore.setState({
      activeEngine: "codex", active: null, sessions: [], openTabs: [],
      workspaces: [WS, ops], workspaceGroups: [group], archivedWorkspaces: [],
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => root.render(<Harness />));
  });
  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState({ workspaceGroups: [], archivedWorkspaces: [], workspaceDefaultEngines: {}, unavailableNewChat: null });
    useFilesStore.setState({ activeFilePath: null });
  });

  it("有分组和多个工作区时沿用当前目录，切回对话并保留原会话草稿", async () => {
    const active = { engine: "codex", sessionId: "ops-session", workspacePath: ops.path };
    act(() => {
      useChatStore.setState({ active, openTabs: [active], drafts: { "codex/ops-session": "原会话草稿" } });
      useFilesStore.setState({ activeFilePath: "/srv/ops/index.ts" });
    });
    vi.mocked(focusComposerWhenVisible).mockClear();
    await act(async () => sidebar.handleNewSession());
    const draft = { ...active, sessionId: null };
    expect(useChatStore.getState().active).toEqual(draft);
    expect(useChatStore.getState().openTabs).toEqual([active, draft]);
    expect(useChatStore.getState().drafts["codex/ops-session"]).toBe("原会话草稿");
    expect(sidebar.revealWorkspace?.id).toBe(ops.id);
    expect(useFilesStore.getState().activeFilePath).toBeNull();
    expect(focusComposerWhenVisible).toHaveBeenCalledOnce();
    await act(async () => sidebar.handleNewSession());
    expect(useChatStore.getState().openTabs).toEqual([active, draft]);
    act(() => sidebar.handleNewSessionInWorkspace(WS.id));
    expect(useChatStore.getState().active?.workspacePath).toBe(WS.path);
  });

  it("右键分组时只在组内沿用当前目录，归档后使用首个可见项目", () => {
    const other = { ...WS, id: "second", path: "/srv/second", groupId: group.id };
    act(() => useChatStore.setState({ workspaces: [WS, ops, other] }));
    act(() => sidebar.handleNewSessionInWorkspace(WS.id));
    act(() => sidebar.handleGroupAction(group.id, "newSession"));
    expect(useChatStore.getState().active?.workspacePath).toBe(ops.path);
    act(() => sidebar.handleNewSessionInWorkspace(other.id));
    act(() => sidebar.handleGroupAction(group.id, "newSession"));
    expect(useChatStore.getState().active?.workspacePath).toBe(other.path);
    act(() => useChatStore.setState({ archivedWorkspaces: [other.id] }));
    act(() => sidebar.handleGroupAction(group.id, "newSession"));
    act(() => sidebar.handleNewSessionInWorkspace(other.id));
    expect(useChatStore.getState().active?.workspacePath).toBe(ops.path);
  });

  it.each(["全局", "分组"])("%s新建会话沿用当前 worktree，不回到父工作区", async mode => {
    const child = { ...WS, id: "child", path: "/srv/child", parentId: ops.id };
    const active = { engine: "codex", sessionId: "branch-chat", workspacePath: child.path };
    act(() => useChatStore.setState({ workspaces: [WS, ops, child], active, openTabs: [active] }));
    await act(async () => mode === "全局" ? sidebar.handleNewSession() : sidebar.handleGroupAction(group.id, "newSession"));
    expect(useChatStore.getState().active).toEqual({ ...active, sessionId: null });
    expect(sidebar.revealWorkspace?.id).toBe(child.id);
  });

  it("没有当前会话时取侧栏首项，当前目录归档后跳过它", async () => {
    act(() => useChatStore.setState({ workspaceGroups: [], workspaces: [WS, { ...ops, pinned: true, groupId: null }] }));
    await act(async () => sidebar.handleNewSession());
    expect(useChatStore.getState().active?.workspacePath).toBe(ops.path);
    act(() => useChatStore.setState({ archivedWorkspaces: [ops.id] }));
    await act(async () => sidebar.handleNewSession());
    expect(useChatStore.getState().active?.workspacePath).toBe(WS.path);
  });

  it("已删除的分组不能在其他工作区新建会话", () => {
    act(() => sidebar.handleNewSessionInWorkspace(WS.id));
    const previous = useChatStore.getState().active;
    act(() => useChatStore.setState({ workspaceGroups: [] }));
    act(() => sidebar.handleGroupAction(group.id, "newSession"));
    expect(useChatStore.getState().active).toBe(previous);
    expect(useChatStore.getState().openTabs).toHaveLength(1);
  });

  it("存在空分组也直接打开唯一的工作区", async () => {
    act(() => useChatStore.setState({ workspaces: [WS] }));
    await act(async () => sidebar.handleNewSession());
    expect(useChatStore.getState().active?.workspacePath).toBe(WS.path);
  });

  it("默认引擎不可用时保留当前文件，取消引擎选择也不建草稿", async () => {
    act(() => {
      useChatStore.setState({ workspaces: [ops, WS], workspaceDefaultEngines: { [WS.id]: "no-engine" } });
      useFilesStore.setState({ activeFilePath: "/ws/a/index.ts" });
    });
    vi.mocked(focusComposerWhenVisible).mockClear();
    await act(async () => sidebar.handleNewSession());
    expect(useChatStore.getState().unavailableNewChat?.workspacePath).toBe(WS.path);
    act(() => useChatStore.getState().dismissUnavailableNewChat());
    expect(useFilesStore.getState().activeFilePath).toBe("/ws/a/index.ts");
    expect(useChatStore.getState().active).toBeNull();
    expect(useChatStore.getState().openTabs).toEqual([]);
    expect(focusComposerWhenVisible).not.toHaveBeenCalled();
  });
});
