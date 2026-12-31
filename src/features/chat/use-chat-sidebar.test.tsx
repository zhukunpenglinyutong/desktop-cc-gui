import { WS, SESSION, Harness, captured, sidebar } from "./use-chat-sidebar-fixture";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import type { AiChatRepo } from "@/components/application/ai-chat/ai-chat-sidebar";
import { ipc, type Workspace } from "@/lib/ipc";
import { useChatStore } from "./store";
import { EMPTY_SESSION } from "./store/stream";
import { useChatSidebar } from "./use-chat-sidebar";

let container: HTMLDivElement;
let root: Root;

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

  it("保留创建时间，续聊只更新搜索和默认排序使用的时间", async () => {
    const session = { ...SESSION, createdAt: 10, updatedAt: 20 };
    await act(async () => useChatStore.setState({ sessions: [session] }));
    expect(captured[0].threads[0]).toMatchObject({ createdAt: 10, time: 20 });
    await act(async () => useChatStore.setState({ sessions: [{ ...session, updatedAt: 30 }] }));
    expect(captured[0].threads[0]).toMatchObject({ createdAt: 10, time: 30 });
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

  it("isolates visibility and activity for matching IDs across workspaces", async () => {
    const empty = { ...SESSION, title: "", messageCount: 0 };
    const remote = { ...SESSION, remote: true, workspacePath: "/remote", remotePath: "/r.jsonl", title: "Remote" };
    const key = "codex/s-1";
    await act(async () => useChatStore.setState({
      workspaces: [WS, { ...WS, id: "r", path: "/remote" }],
      sessions: [empty, remote],
      bySession: { [key]: { ...EMPTY_SESSION, historySource: remote } },
      streamingByKey: { [key]: true },
    }));
    expect(captured[0].threads).toHaveLength(0);
    expect(captured[1].threads).toMatchObject([{ label: "Remote", streaming: true }]);
    await act(async () => useChatStore.setState({
      bySession: { [key]: { ...EMPTY_SESSION, historySource: empty } },
    }));
    expect(captured[0].threads).toMatchObject([{ streaming: true }]);
    expect(captured[1].threads).toMatchObject([{ label: "Remote", streaming: false }]);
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
      meta: { worktree: { branch: "pr-1842-fix-crash", prNumber: 1842, prTitle: "Fix crash" } },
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
      worktree: { branch: "pr-1842-fix-crash", prNumber: 1842, prTitle: "Fix crash" },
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

  it("updates only affected threads, leaves old snapshots intact and clears transient flags", async () => {
    const b = { ...WS, id: "b", path: "/ws/b" };
    const sessions = [SESSION, { ...SESSION, sessionId: "same" },
      { ...SESSION, workspacePath: b.path, sessionId: "other" }];
    await act(async () => useChatStore.setState({ sessions, workspaces: [WS, b] }));
    const [old, other] = captured;
    const flags = { "codex/s-1": true } as const;
    await act(async () => useChatStore.setState({
      streamingByKey: flags, retryingByKey: flags, unseen: { "codex/s-1": true },
    }));
    const live = captured[0].threads[0];
    expect(live).toMatchObject({ streaming: true, retrying: true, unseen: true });
    expect(old.threads[0]).toMatchObject({ streaming: false, retrying: false, unseen: false });
    expect(captured[0].threads[1]).toBe(old.threads[1]);
    expect(captured[1].threads).toBe(other.threads);
    await act(async () => useChatStore.setState({ streamingByKey: {}, retryingByKey: {}, unseen: {} }));
    expect(captured[0].threads[0]).toEqual(old.threads[0]);
    expect(live.streaming).toBe(true);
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

describe("useChatSidebar memo stability on tab switches", () => {
  it("keeps repos reference stable when opening or switching non-draft session tabs", async () => {
    const reposSeen: AiChatRepo[][] = [];
    function StabilityHarness() {
      const { repos } = useChatSidebar({
        sessionById: new Map(),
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
