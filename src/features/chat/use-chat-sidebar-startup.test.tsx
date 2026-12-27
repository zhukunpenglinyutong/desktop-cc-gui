import { Harness, sidebar } from "./use-chat-sidebar-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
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
