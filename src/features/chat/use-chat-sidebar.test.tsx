import { act, useMemo } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { copyText } from "@/lib/clipboard";
import type { AiChatRepo } from "@/components/application/ai-chat/ai-chat-sidebar";
import { ipc, type SessionMeta, type Workspace } from "@/lib/ipc";
import { useBrowserStore } from "@/features/browser/store";
import { useFilesStore } from "@/features/files/store";
import { useGitStore } from "@/features/git/store";
import { resetMissionStore, useMissionStore } from "@/features/mission/store";
import { usePluginHubStore } from "@/features/plugins/hub/store";
import { usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { useChatStore } from "./store";
import { exportSessionMarkdown } from "./export-session-markdown";
import { UNBOUND_DRAFT_KEY } from "./store/persistence";
import { EMPTY_SESSION, routeRun, runRouting, untrackRun } from "./store/stream";
import { sessionFileLocation, useChatSidebar } from "./use-chat-sidebar";
// 命名空间导入：vi.mocked 必须走属性访问，命名导入会抛错。
import * as platform from "@/lib/platform";

// Importing IPC registers settings://changed. Keep this jsdom suite off
// the real web bridge and its reconnect timer.
vi.mock("@/lib/transport", async original => ({
  ...(await original<typeof import("@/lib/transport")>()),
  listen: vi.fn(async () => () => {}),
}));
vi.mock("@/lib/clipboard", () => ({ copyText: vi.fn(async () => true) }));
vi.mock("./export-session-markdown", () => ({ exportSessionMarkdown: vi.fn() }));

vi.mock("@/lib/ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/ipc")>()),
  ipc: {
    getAppSettings: vi.fn(async () => ({})),
    updateAppSettings: vi.fn(async () => {}),
    // 无工作区时 handleAddWorkspace 会走这条链路：登记目录 + 重读列表。
    addWorkspace: vi.fn(async () => {}),
    listWorkspaces: vi.fn(async () => []),
    setWorkspacePinned: vi.fn(async () => {}),
    revealInFileManager: vi.fn(async () => {}),
    liveRuns: vi.fn(async () => []),
    // Selecting a session after an accepted refresh reads its history.
    listPlanReviews: vi.fn(async () => []),
    loadSessionPage: vi.fn(async () => ({ messages: [], nextBefore: null, subagentHistory: [] })),
  },
}));
vi.mock("@/lib/events", () => ({
  listenEngineEvents: vi.fn(async () => () => {}),
  listenSessionsChanged: vi.fn(async () => () => {}),
  listenComputerUseEscape: vi.fn(async () => () => {}),
}));
// 展开真实模块再覆盖：`isWeb` 的真身在 transport、由 platform 再导出，
// 整个 mock 掉会把它的其它导出（含 isWeb）一并抹掉——handleAddWorkspace
// 第一行就读 isWeb，读不到会抛错并被它自己的 try/catch 吞掉，测试就会
// 误判成「没调用 addWorkspace」。
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/platform")>()),
  isWeb: false,
  pickDirectories: vi.fn(async () => []),
}));
// 聚焦助手自带 rAF 重试窗口，单测里只关心语义。
vi.mock("./focus-composer", () => ({ focusComposerWhenVisible: vi.fn() }));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const WS: Workspace = {
  id: "w1",
  path: "/ws/a",
  name: "a",
  sortOrder: 0,
  groupId: null,
} as Workspace;

const SESSION: SessionMeta = {
  engine: "codex",
  sessionId: "s-1",
  workspacePath: "/ws/a",
  filePath: "/local/s-1.jsonl",
  fileSize: 1,
  fileMtimeMs: 1,
  title: "local",
  preview: "",
  createdAt: null,
  updatedAt: 1,
  messageCount: 1,
  pinned: false,
  customTitle: null,
};

let container: HTMLDivElement;
let root: Root;
let captured: AiChatRepo[];
let sidebar: ReturnType<typeof useChatSidebar>;

function Harness() {
  const streaming = useChatStore((s) => s.streamingByKey["codex/s-1"] === true);
  const retrying = useChatStore((s) => s.retryingByKey["codex/s-1"] === true);
  sidebar = useChatSidebar({
    sessionById: new Map(),
    threadStreaming: [streaming],
    threadRetrying: [retrying],
    collapseSidebarOnMobile: () => {},
    composerInputRef: { current: null },
    setDialog: () => {},
  });
  captured = sidebar.repos;
  return null;
}

describe("useChatSidebar repo mapping", () => {
  beforeEach(async () => {
    useChatStore.setState({
      workspaces: [WS],
      sessions: [SESSION],
      openTabs: [],
      threadLimit: 7,
      workspaceGroups: [],
      workspaceAliases: {},
      archivedWorkspaces: [],
      retryingByKey: {},
      streamingByKey: {},
      bySession: {},
      unseen: {},
    });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root.render(<Harness />);
    });
  });

  afterEach(async () => {
    await act(async () => {
      window.__ccguiWorkspaceUI?.registerHooks(null);
      root.unmount();
    });
    container.remove();
  });

  it("threadLimit 透传到 repo(分页折叠依赖它,删了设置就失效)", () => {
    expect(captured).toHaveLength(1);
    expect(captured[0]?.threadLimit).toBe(7);
    expect(captured[0]?.threads.map((t) => t.id)).toEqual(["codex/s-1"]);
  });

  it("隐藏只有初始化记录的会话，收到首条消息后按完整 ID 恢复，不改动索引", async () => {
    const empty = { ...SESSION, sessionId: "01a2682f-f99d", title: "", messageCount: 0 };
    const other = { ...empty, sessionId: "01a2682f-ce41", title: "  " };
    const sessions = [empty, other, SESSION];
    await act(async () => useChatStore.setState({ sessions }));
    expect(captured[0].threads.map((thread) => thread.id)).toEqual(["codex/s-1"]);
    expect(useChatStore.getState().sessions).toBe(sessions);

    await act(async () => useChatStore.setState({
      sessions: [empty, { ...other, messageCount: 1, updatedAt: 2 }],
    }));
    expect(captured[0].threads).toMatchObject([{ id: "codex/01a2682f-ce41", label: "未命名会话" }]);
    await act(async () => useChatStore.setState({
      sessions: [{ ...empty, messageCount: 1, title: "第一条消息" }, { ...other, messageCount: 1, customTitle: "手动命名" }],
    }));
    expect(captured[0].threads.map((thread) => thread.label)).toEqual(["第一条消息", "手动命名"]);
  });

  it("索引计数为零时保留远程会话、置顶项、命名分支和有预览的会话", async () => {
    const empty = { ...SESSION, messageCount: 0, title: "" };
    await act(async () => useChatStore.setState({
      sessions: [
        { ...empty, sessionId: "r", remote: true },
        { ...empty, sessionId: "pin", pinned: true },
        { ...empty, sessionId: "branch", customTitle: "开发 (fork #1)" },
        { ...empty, sessionId: "reply", preview: "已有回复" },
      ],
    }));
    expect(captured[0].threads).toMatchObject([
      { id: "codex/pin", label: "未命名会话" },
      { id: "codex/r", label: "未命名会话" },
      { id: "codex/branch", label: "开发 (fork #1)" },
      { id: "codex/reply", label: "未命名会话" },
    ]);
  });

  it("首轮发送、结束和重扫交错时，内存里已有消息的会话不消失", async () => {
    const empty = { ...SESSION, messageCount: 0, title: "" };
    const key = "codex/s-1";
    await act(async () => useChatStore.setState({
      sessions: [empty], streamingByKey: { [key]: true },
    }));
    expect(captured[0].threads).toMatchObject([{ id: key, streaming: true }]);
    await act(async () => useChatStore.setState({
      streamingByKey: {},
      bySession: { [key]: { ...EMPTY_SESSION, messages: [{ seq: 1, role: "user", text: "你好", ts: null }] } },
    }));
    expect(captured[0].threads).toMatchObject([{ id: key, streaming: false }]);
    await act(async () => useChatStore.setState({
      sessions: [SESSION], bySession: {},
    }));
    expect(captured[0].threads).toMatchObject([{ id: key, label: SESSION.title }]);
  });

  it("无标题会话随语言切换，真实标题即使恰好与 ID 前缀相同也保留", async () => {
    const original = i18n.language;
    const named = { ...SESSION, sessionId: "01a2682f-f99d", title: "01a2682f" };
    await act(async () => useChatStore.setState({ sessions: [named, { ...SESSION, title: " " }] }));
    try {
      for (const [language, fallback] of [["zh", "未命名会话"], ["en", "Untitled session"], ["ko", "제목 없는 대화"]]) {
        await act(async () => { await i18n.changeLanguage(language); });
        expect(captured[0].threads.map((thread) => thread.label)).toEqual([named.title, fallback]);
      }
    } finally {
      await act(async () => { await i18n.changeLanguage(original); });
    }
  });

  it("只在所属分组内把置顶工作区排在普通工作区前", async () => {
    await act(async () => {
      useChatStore.setState({
        workspaces: [
          { ...WS, id: "a", pinned: false, groupId: null },
          { ...WS, id: "b", pinned: true, groupId: "g" },
          { ...WS, id: "c", pinned: false, groupId: "g" },
          { ...WS, id: "d", pinned: true, groupId: null },
        ],
        workspaceGroups: [{ id: "g", name: "分组", sortOrder: 0 }],
      });
    });
    expect(sidebar.sections?.map((section) => section.repos.map((repo) => repo.id))).toEqual([
      ["d", "a"],
      ["b", "c"],
    ]);
    expect(sidebar.sections?.[0]?.repos[0]?.defaultOpen).toBe(true);
    expect(sidebar.sections?.[1]?.repos[0]?.defaultOpen).toBe(false);
  });

  it("没有自定义分组时置顶项在工作区列表顶部", async () => {
    await act(async () => {
      useChatStore.setState({
        workspaces: [{ ...WS, id: "a", pinned: false }, { ...WS, id: "b", pinned: true }],
      });
    });
    expect(sidebar.sections).toBeUndefined();
    expect(captured.map((repo) => repo.id)).toEqual(["b", "a"]);
  });

  it("置顶写入失败且刷新失败时恢复原状态并显示错误", async () => {
    vi.mocked(ipc.setWorkspacePinned).mockRejectedValueOnce(new Error("写入失败"));
    vi.mocked(ipc.listWorkspaces).mockRejectedValueOnce(new Error("刷新失败"));
    await act(async () => {
      await useChatStore.getState().setWorkspacePinned(WS.id, true);
    });
    expect(useChatStore.getState().workspaces[0]?.pinned).toBe(false);
    expect(useChatStore.getState().actionError).toBe(
      i18n.t("chat.pinWorkspaceFailed", { message: "写入失败" }),
    );
  });

  it("pending 新对话出现在对应工作区线程列表顶部", async () => {
    await act(async () => {
      useChatStore.setState({
        openTabs: [{ engine: "codex", sessionId: null, workspacePath: "/ws/a" }],
        active: { engine: "codex", sessionId: null, workspacePath: "/ws/a" },
      });
    });
    expect(captured[0]?.threads.map((thread) => thread.id)).toEqual([
      "new:codex:/ws/a",
      "codex/s-1",
    ]);
    expect(captured[0]?.threads[0]).toMatchObject({
      label: "新对话",
      isDraft: true,
      engine: "codex",
    });
  });

  it("worktree 子工作区挂到父行下，标签用分支名并带 PR 元数据", async () => {
    const WT = {
      id: "wt1",
      path: "/ws/a-worktrees/pr-1842",
      name: "pr-1842",
      lastOpenedAt: null,
      sortOrder: 1,
      groupId: null,
      kind: "worktree",
      parentId: "w1",
      meta: { worktree: { branch: "pr-1842-fix-crash", prNumber: 1842 } },
    } as Workspace;
    await act(async () => {
      useChatStore.setState({
        workspaces: [WS, WT],
        sessions: [
          SESSION,
          { ...SESSION, sessionId: "s-wt", workspacePath: WT.path },
          { ...SESSION, sessionId: "empty-wt", workspacePath: WT.path, title: "", messageCount: 0 },
        ],
      });
    });
    // 顶层只剩父行；子行连同自己的会话挂进 worktrees。
    expect(captured.map((r) => r.id)).toEqual(["w1"]);
    const child = captured[0]?.worktrees?.[0];
    expect(child).toMatchObject({
      id: "wt1",
      path: WT.path,
      label: "pr-1842-fix-crash",
      originalLabel: "pr-1842",
      worktree: { branch: "pr-1842-fix-crash", prNumber: 1842 },
    });
    expect(child?.threads.map((t) => t.id)).toEqual(["codex/s-wt"]);
  });

  it("父行不可见（已归档/被移除）时 worktree 降级为普通顶层行", async () => {
    const WT = {
      id: "wt1",
      path: "/ws/a-worktrees/pr-1842",
      name: "pr-1842",
      lastOpenedAt: null,
      sortOrder: 1,
      groupId: null,
      kind: "worktree",
      parentId: "w1",
      meta: { worktree: { branch: "pr-1842-fix-crash" } },
    } as Workspace;
    await act(async () => {
      useChatStore.setState({
        workspaces: [WS, WT],
        archivedWorkspaces: ["w1"],
      });
    });
    expect(captured.map((r) => r.id)).toEqual(["wt1"]);
    expect(captured[0]?.worktrees).toBeUndefined();
    expect(captured[0]?.label).toBe("pr-1842-fix-crash");
  });

  it("插件桥 hooks 注册后徽标响应式出现(activate/热重载不等无关重渲染)", async () => {
    expect(captured[0]?.labelSuffix).toBeUndefined();
    await act(async () => {
      window.__ccguiWorkspaceUI?.registerHooks({
        allowedEngines: () => null,
        labelSuffix: (p) => (p === "/ws/a" ? "WSL" : null),
      });
    });
    expect(captured[0]?.labelSuffix).toBe("WSL");
  });

  it("maps retrying state to the matching sidebar thread", async () => {
    await act(async () => {
      useChatStore.setState({
        streamingByKey: { "codex/s-1": true },
        retryingByKey: { "codex/s-1": true },
      });
    });

    expect(captured[0]?.threads[0]).toMatchObject({
      streaming: true,
      retrying: true,
    });
  });
});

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

/**
 * 首启（零工作区）的「新建会话」：用户点的是「新会话」，所以选完目录必须
 * 接着把会话开出来——只登记目录会让输入框继续不可用，还看不出缺哪一步。
 * 对齐 worktree 创建完成的既有范式（worktree/store.ts 的
 * refreshWorkspaces().then(startNewChat)）。
 */
describe("首启无工作区时的新建会话", () => {
  beforeEach(async () => {
    useChatStore.setState({
      activeEngine: "codex",
      workspaces: [],
      sessions: [],
      openTabs: [],
      active: null,
      unseen: {},
      actionError: null,
    });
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
    vi.mocked(platform.pickDirectories).mockResolvedValue([]);
    vi.restoreAllMocks();
  });

  it("选完目录后直接开出待发会话，而不是停在「已登记工作区」", async () => {
    const picked = "/ws/picked";
    vi.mocked(platform.pickDirectories).mockResolvedValue([picked]);
    // 断言落在 IPC 边界，而不是 spy store 的 addWorkspaces：钩子在渲染时就把
    // store 上的动作引用读进了闭包，事后再 vi.spyOn 替换属性，钩子用的仍是
    // 旧引用（spy 永远 0 次）——测「真的登记了目录」要看它最终调用的 IPC。
    vi.mocked(ipc.addWorkspace).mockClear();

    await act(async () => {
      sidebar.handleNewSession();
      // 目录选择器是异步链路：等 addWorkspaces 与随后的开会话落地。
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(platform.pickDirectories).toHaveBeenCalled();
    expect(ipc.addWorkspace).toHaveBeenCalledWith(picked);
    expect(useChatStore.getState().active).toEqual({
      engine: "codex",
      sessionId: null,
      workspacePath: picked,
    });
    expect(useChatStore.getState().openTabs).toEqual([
      { engine: "codex", sessionId: null, workspacePath: picked },
    ]);
  });

  it("一次多选多个文件夹时全部登记，会话开在首个目录", async () => {
    // 「添加工作区」支持一次选多个目录：对话框一次返回 N 个路径，逐个登记，
    // 首个登记成功的目录承接「新建会话」的待发会话。
    vi.mocked(platform.pickDirectories).mockResolvedValue(["/ws/one", "/ws/two"]);
    vi.mocked(ipc.addWorkspace).mockClear();

    await act(async () => {
      sidebar.handleNewSession();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(ipc.addWorkspace).toHaveBeenCalledWith("/ws/one");
    expect(ipc.addWorkspace).toHaveBeenCalledWith("/ws/two");
    expect(useChatStore.getState().active).toEqual({
      engine: "codex",
      sessionId: null,
      workspacePath: "/ws/one",
    });
  });

  it("某个目录登记失败不影响其余目录，会话落在首个成功的目录", async () => {
    vi.mocked(platform.pickDirectories).mockResolvedValue(["/ws/denied", "/ws/ok"]);
    vi.mocked(ipc.addWorkspace).mockRejectedValueOnce(new Error("拒绝访问"));

    await act(async () => {
      sidebar.handleNewSession();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(ipc.addWorkspace).toHaveBeenCalledWith("/ws/ok");
    expect(useChatStore.getState().active).toEqual({
      engine: "codex",
      sessionId: null,
      workspacePath: "/ws/ok",
    });
    // 失败的目录仍要留一句给用户看。
    expect(useChatStore.getState().actionError).toBeTruthy();
  });

  it("取消目录选择时不建会话（不留空标签页）", async () => {
    vi.mocked(platform.pickDirectories).mockResolvedValue([]);

    await act(async () => {
      sidebar.handleNewSession();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(useChatStore.getState().active).toBeNull();
    expect(useChatStore.getState().openTabs).toEqual([]);
  });

  it("登记失败时不建会话（不留下指向未登记目录的标签页）", async () => {
    // store.addWorkspaces 会吞掉异常只留 actionError；若「新建会话」据此仍往
    // 下走，就会开出一个指向未登记目录的待发会话——正是要消灭的「输入框灰着」
    // 形态，所以它必须把成功与否（成功路径列表）报回来。
    vi.mocked(platform.pickDirectories).mockResolvedValue(["/ws/denied"]);
    vi.mocked(ipc.addWorkspace).mockRejectedValueOnce(new Error("拒绝访问"));

    await act(async () => {
      sidebar.handleNewSession();
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(ipc.addWorkspace).toHaveBeenCalledWith("/ws/denied");
    expect(useChatStore.getState().active).toBeNull();
    expect(useChatStore.getState().openTabs).toEqual([]);
    // 失败原因仍要留给用户看（错误条由 store 负责）。
    expect(useChatStore.getState().actionError).toBeTruthy();
  });
});

/**
 * 还没有任何标签页时输入框仍可输入，字落在 drafts[""]（sessionKey 在
 * active === null 时返回空串）。这份草稿属于用户接下来的第一个会话，不能
 * 随着会话建立而变成永远读不回来的孤儿——其他键变化本来就会迁移草稿
 * （engine-events 的待发→真实 id、setActiveEngine 的引擎切换）。
 */
describe("首启草稿迁移", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    useChatStore.setState({
      activeEngine: "codex",
      workspaces: [],
      sessions: [],
      openTabs: [],
      active: null,
      unseen: {},
      drafts: {},
    });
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
    useChatStore.setState({ drafts: {} });
  });

  it("开会话时把无归属草稿搬过去，并清掉空键", () => {
    act(() => useChatStore.getState().setDraft(UNBOUND_DRAFT_KEY, "刚装好时敲的问题"));

    act(() => useChatStore.getState().startNewChat("/ws/a"));

    const drafts = useChatStore.getState().drafts;
    expect(drafts["new:codex:/ws/a"]).toBe("刚装好时敲的问题");
    expect(UNBOUND_DRAFT_KEY in drafts).toBe(false);
  });

  it("只搬一次：第二个工作区不会拿到同一份草稿", () => {
    act(() => useChatStore.getState().setDraft(UNBOUND_DRAFT_KEY, "只属于第一个会话"));

    act(() => useChatStore.getState().startNewChat("/ws/a"));
    act(() => useChatStore.getState().startNewChat("/ws/b"));

    const drafts = useChatStore.getState().drafts;
    expect(drafts["new:codex:/ws/a"]).toBe("只属于第一个会话");
    expect(drafts["new:codex:/ws/b"]).toBeUndefined();
  });

  it("目标键已有草稿时不覆盖它，无归属草稿仍留在空键上", () => {
    act(() => {
      useChatStore.getState().setDraft(UNBOUND_DRAFT_KEY, "无归属");
      useChatStore.getState().setDraft("new:codex:/ws/a", "这个会话自己的草稿");
    });

    act(() => useChatStore.getState().startNewChat("/ws/a"));

    const drafts = useChatStore.getState().drafts;
    expect(drafts["new:codex:/ws/a"]).toBe("这个会话自己的草稿");
    // 取舍 A：宁可不搬，也不静默丢弃用户已经敲下的字——草稿留在无归属键上，
    // 等下一个「还没有草稿的会话」接手（下一条用例钉住这个去向）。
    expect(drafts[UNBOUND_DRAFT_KEY]).toBe("无归属");
  });

  it("无归属草稿会被下一个还没有草稿的会话接手", () => {
    act(() => {
      useChatStore.getState().setDraft(UNBOUND_DRAFT_KEY, "无归属");
      useChatStore.getState().setDraft("new:codex:/ws/a", "这个会话自己的草稿");
    });

    act(() => useChatStore.getState().startNewChat("/ws/a")); // 已有草稿 → 不接手
    act(() => useChatStore.getState().startNewChat("/ws/b")); // 没有草稿 → 接手

    const drafts = useChatStore.getState().drafts;
    expect(drafts["new:codex:/ws/a"]).toBe("这个会话自己的草稿");
    expect(drafts["new:codex:/ws/b"]).toBe("无归属");
    expect(UNBOUND_DRAFT_KEY in drafts).toBe(false);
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
      threadStreaming: [],
      threadRetrying: [],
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

  it("exports the requested sidebar session with its original metadata", async () => {
    await act(async () => handle.handleThreadAction("codex/r-1", "exportMarkdown"));
    expect(exportSessionMarkdown).toHaveBeenCalledExactlyOnceWith(REMOTE);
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

describe("useChatSidebar memo stability on tab switches", () => {
  it("keeps repos reference stable when opening or switching non-draft session tabs", async () => {
    const reposSeen: AiChatRepo[][] = [];
    function StabilityHarness() {
      const streaming = useChatStore((s) => s.streamingByKey["codex/s-1"] === true);
      const retrying = useChatStore((s) => s.retryingByKey["codex/s-1"] === true);
      const threadStreaming = useMemo(() => [streaming], [streaming]);
      const threadRetrying = useMemo(() => [retrying], [retrying]);
      const { repos } = useChatSidebar({
        sessionById: new Map(),
        threadStreaming,
        threadRetrying,
        collapseSidebarOnMobile: () => {},
        composerInputRef: { current: null },
        setDialog: () => {},
      });
      reposSeen.push(repos);
      return null;
    }

    const host = document.createElement("div");
    document.body.appendChild(host);
    const r = createRoot(host);
    useChatStore.setState({
      workspaces: [WS],
      sessions: [SESSION],
      openTabs: [{ engine: "codex", sessionId: "s-1", workspacePath: "/ws/a" }],
      active: { engine: "codex", sessionId: "s-1", workspacePath: "/ws/a" },
    });
    try {
      await act(async () => r.render(<StabilityHarness />));
      const initial = reposSeen.at(-1);
      await act(async () => {
        useChatStore.setState({
          openTabs: [
            { engine: "codex", sessionId: "s-1", workspacePath: "/ws/a" },
            { engine: "codex", sessionId: "s-2", workspacePath: "/ws/a" },
          ],
          active: { engine: "codex", sessionId: "s-2", workspacePath: "/ws/a" },
        });
      });
      expect(reposSeen.at(-1)).toBe(initial);
    } finally {
      await act(async () => r.unmount());
      host.remove();
    }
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
      threadStreaming: [],
      threadRetrying: [],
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

  it.each(["chat", "browser"])("keeps the newer %s selection while the host checks B", async mode => {
    const check = Promise.withResolvers<string[]>();
    vi.mocked(ipc.liveRuns).mockReturnValueOnce(check.promise);
    const key = "codex/s-b";
    routeRun("checking", key);
    try {
      await act(async () => useChatStore.setState({
        bySession: { [key]: { ...EMPTY_SESSION, streaming: true } },
        streamingByKey: { [key]: true },
      }));
      await act(async () => handle.handleThreadAction(key, "refresh"));
      await act(async () => {
        if (mode === "chat") await useChatStore.getState().selectSession("codex", "s-c", WS.path);
        else useBrowserStore.setState({ activeId: "b2" });
      });
      await act(async () => check.resolve([]));
      const state = useChatStore.getState();
      expect(state.active?.sessionId).toBe(mode === "chat" ? "s-c" : "s-a");
      expect(useBrowserStore.getState().activeId).toBe(mode === "chat" ? "b1" : "b2");
      expect(state.unseen[key]).toBe(true);
      expect(state.bySession[key].streaming).toBe(false);
    } finally {
      check.resolve([]);
      runRouting.delete("checking");
      untrackRun("checking");
    }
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
});
