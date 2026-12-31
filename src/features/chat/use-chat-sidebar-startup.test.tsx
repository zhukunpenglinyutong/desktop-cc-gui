import { Harness, sidebar, sidebarPlatform } from "./use-chat-sidebar-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { moveComposerState } from "./store/attachments";
import { UNBOUND_DRAFT_KEY } from "./store/persistence";
import * as platform from "@/lib/platform";

let container: HTMLDivElement;
let root: Root;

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

describe("空分组添加并新建会话", () => {
  const g = { id: "online", name: "线上服务器", sortOrder: 0 };
  const picked = { id: "persisted", path: "/srv/prod", name: "prod", groupId: null, lastOpenedAt: null, sortOrder: null };
  const old = { ...picked, id: "old", path: "/old" };
  beforeEach(async () => {
    vi.clearAllMocks();
    useChatStore.setState({
      active: null, activeEngine: "codex", workspaces: [old], sessions: [], openTabs: [],
      archivedWorkspaces: [], workspaceGroups: [g], actionError: null,
    });
    vi.mocked(platform.pickDirectory).mockResolvedValue(picked.path);
    vi.mocked(ipc.listWorkspaces).mockResolvedValue([old, picked]);
    vi.mocked(ipc.addWorkspace).mockResolvedValue({ ...picked, id: "provisional" });
    container = document.createElement("div");
    root = createRoot(container);
    await act(async () => root.render(<Harness />));
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    sidebarPlatform.isWeb = false;
    useChatStore.setState({ workspaceGroups: [], archivedWorkspaces: [] });
  });

  it("新建分组只更新侧栏，不在旧工作区建草稿", async () => {
    expect(sidebar.handleCreateGroup("  线上服务器  ")).toBeTruthy();
    expect(ipc.updateAppSettings).not.toHaveBeenCalled();
    await act(async () => { expect(sidebar.handleCreateGroup("  测试环境  ")).toBeNull(); });
    const created = sidebar.sections?.find(section => section.name === "测试环境");
    expect(created?.id).toBeTruthy();
    expect(created?.repos).toEqual([]);
    expect(platform.pickDirectory).not.toHaveBeenCalled();
    expect(platform.pickDirectories).not.toHaveBeenCalled();
    expect(useChatStore.getState().openTabs).toHaveLength(0);
  });

  it("新建分组保存期间打开会话，回执不抢走前台", async () => {
    const saved = Promise.withResolvers<void>();
    vi.mocked(ipc.updateAppSettings).mockReturnValueOnce(saved.promise);
    await act(async () => { sidebar.handleCreateGroup("测试环境"); });
    await act(async () => sidebar.handleNewSession());
    const active = useChatStore.getState().active;
    expect(active?.workspacePath).toBe(old.path);
    await act(async () => saved.resolve());
    expect(sidebar.sections?.some(s => s.name === "测试环境")).toBe(true);
    expect(useChatStore.getState().active).toBe(active);
  });

  it("只剩空分组和已归档目录时，全局新建直接登记目录并打开会话", async () => {
    act(() => useChatStore.setState({ archivedWorkspaces: [old.id] }));
    vi.mocked(platform.pickDirectories).mockResolvedValueOnce([picked.path]);
    await act(async () => sidebar.handleNewSession());
    expect(platform.pickDirectories).toHaveBeenCalledOnce();
    expect(ipc.setWorkspaceGroup).not.toHaveBeenCalled();
    expect(useChatStore.getState().active?.workspacePath).toBe(picked.path);
  });

  it("网页端直接使用已有目录，空组或无可用目录时不弹本地选择框", async () => {
    sidebarPlatform.isWeb = true;
    await act(async () => sidebar.handleNewSession());
    expect(useChatStore.getState().active?.workspacePath).toBe(old.path);
    await act(async () => sidebar.handleGroupAction(g.id, "newSession"));
    act(() => useChatStore.setState({ archivedWorkspaces: [old.id], active: null, openTabs: [] }));
    await act(async () => sidebar.handleNewSession());
    expect(platform.pickDirectory).not.toHaveBeenCalled();
    expect(platform.pickDirectories).not.toHaveBeenCalled();
    expect(useChatStore.getState().openTabs).toEqual([]);
  });

  it("先用重新读取的 id 归组，成功后才打开对应目录", async () => {
    const saved = Promise.withResolvers<void>();
    vi.mocked(ipc.setWorkspaceGroup).mockReturnValueOnce(saved.promise);
    await act(async () => { sidebar.handleGroupAction(g.id, "newSession"); });
    expect(ipc.setWorkspaceGroup).toHaveBeenCalledExactlyOnceWith(picked.id, g.id);
    expect(useChatStore.getState().active).toBeNull();
    await act(async () => saved.resolve());
    expect(useChatStore.getState().active?.workspacePath).toBe(picked.path);
    expect(sidebar.revealWorkspace?.id).toBe(picked.id);
    expect(sidebar.sections?.find(s => s.id === g.id)?.repos[0].id).toBe(picked.id);
  });

  it("重复点击只选择一次，转到其他会话后迟到的目录回执不登记、不抢焦点", async () => {
    const response = Promise.withResolvers<string | null>();
    vi.mocked(platform.pickDirectory).mockReturnValueOnce(response.promise);
    act(() => {
      sidebar.handleGroupAction(g.id, "newSession");
      sidebar.handleGroupAction(g.id, "newSession");
      sidebar.handleNewSessionInWorkspace(old.id);
    });
    await act(async () => response.resolve(picked.path));
    expect(platform.pickDirectory).toHaveBeenCalledTimes(1);
    expect(ipc.addWorkspace).not.toHaveBeenCalled();
    expect(useChatStore.getState().active?.workspacePath).toBe(old.path);
  });

  it.each([true, false])("首条消息取得正式会话 ID 时保留目录选择，主动切换则取消（迁移 %s）", async (adopting) => {
    const pending = { engine: "codex", sessionId: null, workspacePath: old.path };
    const native = { ...pending, sessionId: "native" };
    act(() => useChatStore.setState({ active: pending, openTabs: [pending] }));
    const response = Promise.withResolvers<string | null>();
    vi.mocked(platform.pickDirectory).mockReturnValueOnce(response.promise);
    act(() => { sidebar.handleGroupAction(g.id, "newSession"); });
    act(() => useChatStore.setState(s => ({
      active: native, openTabs: [native],
      ...(adopting ? moveComposerState(s, "new:codex:/old", "codex/native") : {}),
    })));
    await act(async () => response.resolve(picked.path));
    expect(ipc.addWorkspace).toHaveBeenCalledTimes(adopting ? 1 : 0);
    expect(useChatStore.getState().active?.workspacePath).toBe(adopting ? picked.path : old.path);
  });

  it("目录对话框取消时保留原会话，不在其他目录新建", async () => {
    const active = { engine: "codex", sessionId: "previous", workspacePath: old.path };
    act(() => useChatStore.setState({ active, openTabs: [active] }));
    vi.mocked(platform.pickDirectory).mockResolvedValueOnce(null);
    await act(async () => sidebar.handleGroupAction(g.id, "newSession"));
    expect(ipc.addWorkspace).not.toHaveBeenCalled();
    expect(useChatStore.getState().active).toBe(active);
    expect(useChatStore.getState().openTabs).toEqual([active]);
  });

  it("归组失败时不新建会话，不偷偷回退到之前的工作区", async () => {
    vi.mocked(ipc.setWorkspaceGroup).mockRejectedValueOnce(new Error("cannot move"));
    await act(async () => sidebar.handleGroupAction(g.id, "newSession"));
    expect(useChatStore.getState().actionError).toContain("cannot move");
    expect(useChatStore.getState().active).toBeNull();
    expect(sidebar.sections?.find(s => s.id === g.id)?.repos).toEqual([]);
    expect(useChatStore.getState().openTabs).toEqual([]);
  });

  it("添加已有工作区不能擅自移动其会话", async () => {
    vi.mocked(platform.pickDirectory).mockResolvedValueOnce(old.path);
    await act(async () => sidebar.handleGroupAction(g.id, "newSession"));
    expect(ipc.addWorkspace).not.toHaveBeenCalled();
    expect(ipc.setWorkspaceGroup).not.toHaveBeenCalled();
    expect(useChatStore.getState().actionError).toBeTruthy();
    expect(useChatStore.getState().active).toBeNull();
  });
});
