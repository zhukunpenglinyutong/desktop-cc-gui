import { repo, node, root, rowFor, render, threadRow, rightClick, openMenu, menuItem } from "./ai-chat-sidebar-fixture";
import { act } from "react";
import { expect, it, vi } from "vitest";
import { useChatStore } from "@/features/chat/store";
import { useWorktreeStore } from "@/features/worktree/store";
import { AiChatSidebar } from "./ai-chat-sidebar";
import { ipc, type WorktreeInfo, type Workspace } from "@/lib/ipc";

function checkout(path: string, branch: string | null, overrides: Partial<WorktreeInfo> = {}): WorktreeInfo {
  return { path, branch, head: "abcdef0123456789", isMain: false, locked: false, prunable: false, ...overrides };
}

it("分离 HEAD 的 Worktree 保留登记的分支名、完整提示和会话开关", async () => {
  const branch = "pr-1607-fix-sidebar";
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/repo", "main", { isMain: true }), checkout("/repo-wt", null),
  ]);
  await render([{ ...repo("app", true), path: "/repo", worktrees: [{
    ...repo("child"), label: branch, path: "/repo-wt", worktree: { branch, prNumber: 1607 },
    threads: [{ label: "child chat", time: "" }],
  }] }]);
  const name = rowFor(branch);
  // A parent can contain worktrees without having its own conversation rows.
  expect(node.querySelector('svg[height^="-"]')).toBeNull();
  expect(name.textContent).toBe(branch);
  expect(name.getAttribute("aria-label")).toBe(branch);
  expect(name.title).toContain(branch);
  expect(name.title).toContain("/repo-wt");
  expect(name.title).toContain("abcdef0123456789");
  const arrow = name.querySelector(".lucide-chevron-right");
  if (!arrow) throw new Error("missing worktree disclosure arrow");
  expect(arrow.getAttribute("aria-hidden")).toBe("true");
  expect(arrow.classList.contains("rotate-90")).toBe(false);
  expect(name.querySelectorAll("svg")).toHaveLength(1);
  expect(rowFor("worktree.groupLabel").querySelector(".lucide-chevron-right")).not.toBeNull();
  expect(name.nextElementSibling?.querySelector(".lucide-git-commit-horizontal")).toBeTruthy();
  expect(name.getAttribute("aria-expanded")).toBe("false");
  await act(async () => { arrow.dispatchEvent(new MouseEvent("click", { bubbles: true })); });
  expect(name.getAttribute("aria-expanded")).toBe("true");
  expect(arrow.classList.contains("rotate-90")).toBe(true);
  expect(node.textContent).toContain("child chat");
  await act(async () => name.click());
  expect(name.getAttribute("aria-expanded")).toBe("false");
  expect(arrow.classList.contains("rotate-90")).toBe(false);
});

it.each([
  ["pr-1675-497", 1675, "feat(chat): 侧栏新增会话筛选"],
  ["pr-1675-482", 1675, undefined],
  ["pr-1675", 1675, undefined],
  ["pr-1675-file-preview-482", 1675, "File preview"],
  ["pr-16750-file-preview", 1675, undefined],
  ["pr-1675-file-preview", undefined, undefined],
] as const)("Worktree %s 显示完整分支名，PR 标题只进提示", async (branch, prNumber, prTitle) => {
  await render([{ ...repo("app", true), worktrees: [{
    ...repo("child"), label: branch, worktree: { branch, prNumber, prTitle },
    threads: [{ label: "对话标题", time: "" }],
  }] }]);
  const toggle = node.querySelector<HTMLButtonElement>(`button[aria-label="${branch}"]`)!;
  expect(toggle.textContent).toBe(branch);
  expect(toggle.title).toContain(branch);
  if (prTitle) expect(toggle.title).toContain(prTitle);
});

it("Worktree 保留用户别名，切换分支后显示当前分支并隐藏原分支的 PR 标题", async () => {
  const branch = "pr-1675-old";
  const worktree = { branch, prNumber: 1675, prTitle: "原分支标题" };
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/repo", "main", { isMain: true }), checkout("/alias", "other"),
    checkout("/switched", "pr-1675-new"),
  ]);
  await render([{ ...repo("app", true), path: "/repo", worktrees: [
    { ...repo("alias"), label: "pr-1675-my-alias", originalLabel: "alias", worktree, path: "/alias" },
    { ...repo("switched"), label: branch, originalLabel: "switched", worktree, path: "/switched" },
  ] }]);
  expect(rowFor("pr-1675-my-alias").title).toContain("other");
  const switched = rowFor("pr-1675-new");
  expect(switched.textContent).toBe("pr-1675-new");
  expect(switched.title).toContain("pr-1675-new");
  expect(switched.title).not.toContain(worktree.prTitle);
});

it("Worktrees 不重复展示主工作区，保留主会话，未登记的外部目录点击添加才登记", async () => {
  const parent = { ...repo("app", true), path: "/app", threads: [{ label: "main chat", time: "" }] };
  const workspaces: Workspace[] = [
    { id: "app", path: parent.path, name: "app", sortOrder: null, groupId: null, lastOpenedAt: null },
  ];
  useChatStore.setState({ workspaces });
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/app", "release/1.0.4", { isMain: true }),
    checkout("/app-mobile", "codex/mobile-app"),
    checkout("/gone", "gone", { prunable: true }),
  ]);
  const attached: Workspace = {
    ...workspaces[0], id: "mobile", path: "/app-mobile", name: "app-mobile", parentId: "app", kind: "worktree",
  };
  const add = vi.spyOn(ipc, "addWorktreeWorkspace").mockResolvedValue(attached);
  vi.spyOn(ipc, "listWorkspaces").mockResolvedValue([...workspaces, attached]);
  await render([parent]);
  expect(rowFor("worktree.groupLabel").textContent).toBe("worktree.groupLabel 1");
  expect(node.textContent).toContain("main chat");
  expect(node.textContent).not.toContain("release/1.0.4");
  expect(node.textContent).not.toContain("worktree.mainCheckout");
  expect(node.textContent).not.toContain("gone");
  expect(add).not.toHaveBeenCalled();
  const button = node.querySelector<HTMLButtonElement>('button[title*="/app-mobile"]')!;
  expect(button.textContent).toContain("codex/mobile-app");
  expect(button.querySelector(".lucide-plus")).not.toBeNull();
  expect(button.querySelector(".lucide-chevron-right")).toBeNull();
  await act(async () => button.click());
  expect(add).toHaveBeenCalledExactlyOnceWith("/app-mobile", "app", { worktree: { branch: "codex/mobile-app" } });
  expect(useChatStore.getState().workspaces).toContainEqual(attached);
});

async function openExternalMenu(entry: WorktreeInfo) {
  const parent = { ...repo("app", true), path: "/app" };
  const main = checkout(parent.path, "main", { isMain: true });
  useChatStore.setState({ workspaces: [
    { id: "app", path: parent.path, name: "app", sortOrder: null, groupId: null, lastOpenedAt: null },
  ] });
  const list = vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([main, entry]);
  const status = vi.spyOn(ipc, "gitWorktreeRemovalStatus").mockResolvedValue({
    branch: entry.branch ?? "HEAD", head: entry.head, headSaved: true, revision: "reviewed",
    branchMerge: entry.branch ? { base: "develop", merged: true } : undefined,
    staged: [], unstaged: [], untracked: [{ path: "notes.md", status: "?" }],
  });
  const remove = vi.spyOn(ipc, "gitWorktreeRemove").mockResolvedValue({ orphanDirectory: false, branchDeleted: false });
  const add = vi.spyOn(ipc, "addWorktreeWorkspace");
  const unregister = vi.spyOn(ipc, "removeWorkspace");
  await act(async () => root.render(<AiChatSidebar repos={[parent]} onCreateGroup={() => null} />));
  const row = node.querySelector<HTMLButtonElement>('button[title*="/trees/pr"]')!;
  await rightClick(row);
  const item = menuItem(openMenu(), "worktree.deleteWorktree") as HTMLButtonElement;
  return { row, item, list, main, status, remove, add, unregister };
}

function dialogButton(label: string) {
  return [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
    .find((button) => button.textContent === label)!;
}

it("待添加的分离 HEAD 可直接右键删除，确认后只移除所选目录并刷新清单", async () => {
  const entry = checkout("/trees/pr", null);
  const { row, item, list, main, status, remove, add, unregister } = await openExternalMenu(entry);
  expect(document.querySelectorAll('[role="menu"]')).toHaveLength(1);
  expect(status).not.toHaveBeenCalled();
  await act(async () => item.click());
  expect(status).toHaveBeenCalledExactlyOnceWith("/app", "/trees/pr");
  const dialog = document.querySelector('[role="dialog"]')!;
  expect(dialog.textContent).toContain("/trees/pr");
  expect(dialog.textContent).toContain("worktree.deleteUncommitted");
  expect(dialog.textContent).toContain("worktree.deleteDetachedSaved");
  expect(dialog.textContent).toContain("worktree.deleteExternalHint");
  expect(dialog.querySelector('input[type="checkbox"]')).toBeNull();
  expect(remove).not.toHaveBeenCalled();
  const pending = Promise.withResolvers<{ orphanDirectory: boolean; branchDeleted: boolean }>();
  remove.mockReturnValueOnce(pending.promise);
  await act(async () => dialogButton("worktree.deleteSubmit").click());
  await vi.waitFor(() => expect(remove).toHaveBeenCalledExactlyOnceWith("/app", "/trees/pr", null, false, { reviewedRevision: "reviewed", expectUnregistered: true, force: false }));
  expect(row.disabled).toBe(true);
  // A list started by re-opening the group before deletion can arrive last.
  const stale = Promise.withResolvers<WorktreeInfo[]>();
  const fresh = Promise.withResolvers<WorktreeInfo[]>();
  list.mockReturnValueOnce(stale.promise).mockReturnValueOnce(fresh.promise);
  await act(async () => rowFor("worktree.groupLabel").click());
  await act(async () => rowFor("worktree.groupLabel").click());
  await act(async () => pending.resolve({ orphanDirectory: false, branchDeleted: false }));
  expect(node.textContent).not.toContain("worktree.groupLabel");
  await act(async () => fresh.resolve([main, checkout("/trees/other", "remaining")]));
  await act(async () => stale.resolve([main, entry]));
  expect(node.textContent).toContain("remaining");
  expect(node.querySelector('button[title*="/trees/pr"]')).toBeNull();
  expect(node.textContent).toContain("worktree.groupLabel 1");
  expect(add).not.toHaveBeenCalled();
  expect(unregister).not.toHaveBeenCalled();
});

it("外部 Worktree 取消不改登记，删除失败可重试且默认保留本地分支", async () => {
  const { row, item, list, main, remove, add, unregister } = await openExternalMenu(checkout("/trees/pr", "feature/pr"));
  await act(async () => item.click());
  await act(async () => dialogButton("common.cancel").click());
  expect(document.querySelector('[role="dialog"]')).toBeNull();
  expect(remove).not.toHaveBeenCalled();
  await rightClick(row);
  await act(async () => menuItem(openMenu(), "worktree.deleteWorktree").click());
  remove.mockRejectedValueOnce("WORKTREE_CHANGED");
  await act(async () => dialogButton("worktree.deleteSubmit").click());
  await vi.waitFor(() => expect(useChatStore.getState().actionError).toBeTruthy());
  expect(remove).toHaveBeenCalledExactlyOnceWith("/app", "/trees/pr", "feature/pr", false, { reviewedRevision: "reviewed", expectUnregistered: true, force: false });
  expect(row.isConnected).toBe(true);
  expect(row.disabled).toBe(false);
  await rightClick(row);
  await act(async () => menuItem(openMenu(), "worktree.deleteWorktree").click());
  list.mockResolvedValue([main]);
  await act(async () => dialogButton("worktree.deleteSubmit").click());
  await vi.waitFor(() => expect(row.isConnected).toBe(false));
  expect(useChatStore.getState().actionError).toBeNull();
  expect(add).not.toHaveBeenCalled();
  expect(unregister).not.toHaveBeenCalled();
});

it("外部 Worktree 未合并时取消强删不写入，再次打开需重新勾选", async () => {
  const entry = checkout("/trees/pr", "feature/pr");
  const { item, row, status, remove } = await openExternalMenu(entry);
  status.mockResolvedValue({
    branch: "feature/pr", head: entry.head, headSaved: true, revision: "external",
    branchMerge: { base: "develop", merged: false }, staged: [], unstaged: [], untracked: [],
  });
  const checkbox = () => document.querySelector<HTMLInputElement>('[role="dialog"] input[type="checkbox"]')!;
  await act(async () => item.click());
  await act(async () => checkbox().click());
  await act(async () => dialogButton("common.cancel").click());
  expect(remove).not.toHaveBeenCalled();
  await rightClick(row);
  await act(async () => menuItem(openMenu(), "worktree.deleteWorktree").click());
  expect(checkbox().checked).toBe(false);
  await act(async () => checkbox().click());
  await act(async () => dialogButton("worktree.deleteSubmitWithForcedBranch").click());
  await vi.waitFor(() => expect(remove).toHaveBeenCalledExactlyOnceWith(
    "/app", "/trees/pr", "feature/pr", true,
    { reviewedRevision: "external", expectUnregistered: true, force: false, forceDeleteBranch: true },
  ));
});

it("外部 Worktree 已锁定时右键仍可删除，弹窗说明锁定原因", async () => {
  const { item, remove, add } = await openExternalMenu(checkout("/trees/pr", null, { locked: true, lockReason: "busy" }));
  expect(item.disabled).toBe(false);
  await act(async () => item.click());
  expect(document.querySelector('[role="dialog"]')!.textContent).toContain("worktree.deleteLockedReason");
  await act(async () => dialogButton("worktree.deleteSubmit").click());
  await vi.waitFor(() => expect(remove).toHaveBeenCalledExactlyOnceWith(
    "/app", "/trees/pr", null, false, { reviewedRevision: "reviewed", expectUnregistered: true, force: true },
  ));
  expect(add).not.toHaveBeenCalled();
});

it("其他窗口已经登记了外部目录时不能当作待添加项删除", async () => {
  const entry = checkout("/trees/pr", null);
  const { item, list, main, remove } = await openExternalMenu(entry);
  list.mockResolvedValueOnce([main, { ...entry, registeredPaths: ["/alias/pr"] }]);
  await act(async () => item.click());
  expect(dialogButton("worktree.deleteSubmit").disabled).toBe(true);
  expect(document.querySelector('[role="dialog"] [role="alert"]')).toBeTruthy();
  expect(remove).not.toHaveBeenCalled();
});

it("外部 Worktree 无法核实目录身份时不能删除或移除登记", async () => {
  const { item, status, remove, unregister } = await openExternalMenu(checkout("/trees/pr", null));
  status.mockRejectedValueOnce("offline");
  await act(async () => item.click());
  expect(dialogButton("worktree.deleteSubmit").disabled).toBe(true);
  expect(dialogButton("worktree.deleteUnregisterOnly")).toBeUndefined();
  expect(document.querySelector('[role="dialog"] [role="alert"]')!.textContent).toContain("worktree.deleteChanged");
  expect(remove).not.toHaveBeenCalled();
  expect(unregister).not.toHaveBeenCalled();
});

it.each(["unsaved", "changed", "directory"])("外部 Worktree 预检有风险时可直接删除，不登记 (%s)", async mode => {
  const entry = checkout("/trees/pr", null);
  const { item, list, main, status, remove, unregister } = await openExternalMenu(entry);
  if (mode === "directory") status.mockResolvedValueOnce({ revision: "v" });
  else {
    const head = mode === "changed" ? "other" : entry.head;
    list.mockResolvedValueOnce([main, { ...entry, head }]);
    status.mockResolvedValueOnce({ branch: "HEAD", head, headSaved: mode !== "unsaved",
      revision: "v", staged: [], unstaged: [], untracked: [] });
  }
  await act(async () => item.click());
  expect(dialogButton("worktree.deleteSubmit").disabled).toBe(false);
  expect(dialogButton("worktree.deleteUnregisterOnly")).toBeUndefined();
  expect(dialogButton("worktree.deleteUnregisterSubmit")).toBeUndefined();
  expect(document.querySelector('[role="dialog"] [role="alert"]')).toBeTruthy();
  expect(remove).not.toHaveBeenCalled();
  expect(document.querySelector('[role="dialog"]')!.textContent).toContain(
    mode === "unsaved" ? "worktree.deleteDetached" : "worktree.deleteUnknown",
  );
  list.mockResolvedValue([main]);
  await act(async () => dialogButton("worktree.deleteSubmit").click());
  await vi.waitFor(() => expect(remove).toHaveBeenCalledExactlyOnceWith(
    "/app", "/trees/pr", null, false, { reviewedRevision: "v", expectUnregistered: true, force: true },
  ));
  expect(unregister).not.toHaveBeenCalled();
});

it("按路径去重，保留已有别名和会话，不重复展示已归档或已单独登记的目录", async () => {
  const parent = {
    ...repo("app", true), path: "C:\\app",
    worktrees: [{ ...repo("wt", true), label: "alias", originalLabel: "app-wt", path: "C:\\App-WT\\", worktree: { branch: "old" },
      threads: [{ label: "my chat", time: "" }] }],
  };
  useChatStore.setState({ workspaces: [
    { path: "C:\\app-archived", id: "archived" }, { path: "C:\\app-standalone", id: "standalone" },
  ] as Workspace[], archivedWorkspaces: ["archived"] });
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("C:/app", null, { isMain: true }),
    checkout("C:/app-wt", "changed", { locked: true, lockReason: "testing" }),
    checkout("C:/app-archived", "archived-branch"),
    checkout("C:/app-standalone", "standalone-branch"),
    checkout("C:/app-detached", null),
  ]);
  await render([parent]);
  expect(rowFor("worktree.groupLabel").textContent).toContain(" 2");
  expect(node.textContent).not.toContain("worktree.mainCheckout");
  expect(rowFor("alias").title).toContain("changed");
  expect(node.textContent).toContain("my chat");
  expect(node.textContent).not.toContain("archived-branch");
  expect(node.textContent).not.toContain("standalone-branch");
  expect(node.textContent).toContain("app-detached");
  expect(node.textContent).toContain("worktree.detached");
});

it("只有主目录时不生成空分组，重新展开时能发现新增的工作树", async () => {
  const main = checkout("/repo", "main", { isMain: true });
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValueOnce([main]).mockResolvedValue([
    main, checkout("/external", "external-branch"),
  ]);
  await render([{ ...repo("app", true), path: "/repo" }]);
  expect(node.textContent).not.toContain("worktree.groupLabel");
  await act(async () => rowFor("app").click());
  await act(async () => rowFor("app").click());
  expect(node.textContent).toContain("external-branch");
});

it("多仓库清单隔离，已折叠前发起的旧查询不覆盖新结果，卸载后清理", async () => {
  let finish!: (value: WorktreeInfo[]) => void;
  const slow = new Promise<WorktreeInfo[]>((resolve) => { finish = resolve; });
  const main = checkout("/app", "main", { isMain: true });
  vi.spyOn(ipc, "gitWorktreeList").mockReturnValueOnce(slow).mockImplementation(async (path) =>
    path === "/app"
      ? [main, checkout("/app-link", "new-branch")]
      : [checkout("/other", "main", { isMain: true }), checkout("/locked", "other-branch", { locked: true })]);
  await render([{ ...repo("app", true), path: "/app" }, { ...repo("other", true), path: "/other" }]);
  await act(async () => rowFor("app").click());
  await act(async () => rowFor("app").click());
  await act(async () => finish([main, checkout("/stale", "stale-branch")]));
  expect(node.textContent).toContain("new-branch");
  expect(node.textContent).not.toContain("stale-branch");
  expect(node.textContent).toContain("other-branch");
  expect(useWorktreeStore.getState().gitByParent.other?.entries[1].locked).toBe(true);
  await render([]);
  expect(useWorktreeStore.getState().gitByParent).toEqual({});
});

it("Git 清单读取失败时保留已有会话，不误报失联，恢复后识别分支和失联登记", async () => {
  const parent = {
    ...repo("app", true), path: "/app",
    worktrees: [
      { ...repo("old", true), path: "/wt", worktree: { branch: "old" }, threads: [{ label: "chat-a", time: "" }] },
      { ...repo("removed"), path: "/removed" },
    ],
  };
  vi.spyOn(ipc, "gitWorktreeList").mockRejectedValueOnce("offline").mockResolvedValue([
    checkout("/app", "main", { isMain: true }), checkout("/wt", "live-branch"),
  ]);
  await render([parent]);
  expect(node.textContent).toContain("chat-a");
  expect(node.textContent).not.toContain("worktree.unlisted");
  await act(async () => rowFor("worktree.groupLabel").click());
  await act(async () => rowFor("worktree.groupLabel").click());
  expect(rowFor("live-branch").getAttribute("aria-expanded")).toBe("true");
  expect(node.textContent).toContain("chat-a");
  expect(node.textContent).toContain("worktree.unlisted");
});

it("添加失败保留入口，分离 HEAD 不伪造分支，重复点击只登记一次", async () => {
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/repo", "main", { isMain: true }), checkout("/detached", null),
  ]);
  let reject!: (error: Error) => void;
  const add = vi.spyOn(ipc, "addWorktreeWorkspace").mockReturnValue(new Promise((_, fail) => { reject = fail; }));
  await render([{ ...repo("app", true), path: "/repo" }]);
  const button = node.querySelector<HTMLButtonElement>('button[title*="/detached"]')!;
  await act(async () => button.click());
  expect(button.disabled).toBe(true);
  await act(async () => button.click());
  expect(add).toHaveBeenCalledExactlyOnceWith("/detached", "app", undefined);
  await act(async () => reject(new Error("offline")));
  expect(useChatStore.getState().actionError).toBe("worktree.attachFailed");
  expect(button.disabled).toBe(false);
});

it("单独打开关联工作树时不会挂载自己的兄弟目录", async () => {
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/app", "main", { isMain: true }),
    checkout("/mobile", "mobile"), checkout("/another", "another-branch"),
  ]);
  await render([{ ...repo("app-mobile", true), path: "/mobile" }]);
  expect(node.textContent).not.toContain("worktree.groupLabel");
});

it("worktree 子行 hover ＋ 在该 worktree 下新建会话", async () => {
  const onNewSessionInWorkspace = vi.fn();
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[
          {
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [],
            worktrees: [
              {
                id: "a::pr-1865",
                label: "pr-1865-fix",
                threads: [],
                worktree: { branch: "pr-1865-fix", prNumber: 1865 },
              },
            ],
          },
        ]}
        onNewSessionInWorkspace={onNewSessionInWorkspace}
      />,
    );
  });

  const childRow = node.querySelector<HTMLElement>('button[aria-label="pr-1865-fix"]');
  if (!childRow) throw new Error("no worktree child row");
  const plus = childRow.parentElement?.querySelector<HTMLElement>(
    'button[aria-label="chat.newSession"]',
  );
  if (!plus) throw new Error("no new-session button on the worktree row");

  await act(async () => plus.click());
  expect(onNewSessionInWorkspace).toHaveBeenCalledWith("a::pr-1865");
});

it("WORKTREES 分组折叠走高度动画：内容随收起动画卸载后才离开 DOM", async () => {
  // The bug: the group unmounted its rows the moment the header was clicked,
  // so the list popped away with no height animation.
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[
          {
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [],
            worktrees: [
              {
                id: "a::pr-1865",
                label: "pr-1865-fix",
                threads: [{ id: "t-1", label: "线程一", time: "1m" }],
                worktree: { branch: "pr-1865-fix", prNumber: 1865 },
              },
            ],
          },
        ]}
      />,
    );
  });

  const region = worktreeDisclosure();
  expect(region.className).toContain("transition-[height]");

  vi.useFakeTimers();
  try {
    const row = () => rowFor("worktree.groupLabel");
    const disclosure = region;
    const realRect = disclosure.getBoundingClientRect.bind(disclosure);
    let rectHeight = 120;
    vi.spyOn(disclosure, "getBoundingClientRect").mockImplementation(() => {
      const rect = realRect();
      return { ...rect, height: rectHeight, top: 0, bottom: rectHeight } as DOMRect;
    });
    const regionHeight = () => disclosure.getBoundingClientRect().height;
    const pendingBeforeClose = vi.getTimerCount();
    await act(async () => row().click());

    // Collapsed now, but the rows stay mounted so the height can clip shut.
    expect(region.className).toContain("transition-[height]");
    expect(region.getAttribute("aria-hidden")).toBe("true");
    expect(region.hasAttribute("inert")).toBe(true);
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
    await act(async () => {
      vi.advanceTimersByTime(80);
    });
    rectHeight = 70; // halfway down the real transition before reversing.
    const midCollapseHeight = regionHeight();
    expect(midCollapseHeight).toBe(70);
    expect(vi.getTimerCount()).toBeGreaterThan(pendingBeforeClose);

    await act(async () => row().click());
    expect(region.getAttribute("aria-hidden")).toBe("false");
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
    const reversalDuration = Number.parseFloat(region.style.transitionDuration);
    expect(reversalDuration).toBeGreaterThan(0);
    expect(reversalDuration).toBeLessThan(280);
    await act(async () => {
      vi.advanceTimersByTime(100);
    });
    const nextHeight = regionHeight();
    expect(nextHeight).toBeGreaterThanOrEqual(midCollapseHeight);
    await act(async () => {
      vi.advanceTimersByTime(100);
    });
    rectHeight = 120;
    expect(regionHeight()).toBeGreaterThanOrEqual(nextHeight);
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
    await act(async () => {
      vi.advanceTimersByTime(400);
    });
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();

    // Reverse a second close all the way to 0, then verify delayed unmount occurs.
    await act(async () => row().click());
    await act(async () => {
      vi.advanceTimersByTime(350);
    });
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeNull();

    await act(async () => rowFor("worktree.groupLabel").click());
    expect(region.className).toContain("transition-[height]");
    expect(region.getAttribute("aria-hidden")).toBe("false");
    expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeTruthy();
  } finally {
    vi.useRealTimers();
  }
});

it("WORKTREES 分组折叠立即尊重 reduced motion", async () => {
  const media = vi.spyOn(window, "matchMedia").mockImplementation((query) => ({
    matches: query === "(prefers-reduced-motion: reduce)",
    media: query,
    onchange: null,
    addListener: vi.fn(),
    removeListener: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    dispatchEvent: vi.fn(),
  }));
  try {
    await act(async () => {
      root.render(
        <AiChatSidebar
          repos={[{
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [],
            worktrees: [{
              id: "a::pr-1865",
              label: "pr-1865-fix",
              threads: [{ id: "t-1", label: "线程一", time: "1m" }],
              worktree: { branch: "pr-1865-fix", prNumber: 1865 },
            }],
          }]}
        />,
      );
    });
    vi.useFakeTimers();
    const groupRow = rowFor("worktree.groupLabel");
    const region = worktreeDisclosure();
    try {
      await act(async () => groupRow.click());
      expect(region.style.height).toBe("0px");
      vi.advanceTimersByTime(1000);
      expect(region.querySelector('button[aria-label="pr-1865-fix"]')).toBeNull();
      await act(async () => groupRow.click());
      expect(region.style.transitionDuration).toBe("0ms");
    } finally {
      vi.useRealTimers();
    }
  } finally {
    media.mockRestore();
  }
});
it("收起的 worktree 子行聚合显示运行中状态点，展开后让位给各线程行", async () => {
  // 子行折叠时看不到线程行自己的呼吸点，不知道里面有没有会话在跑——
  // 聚合点把这层信息提到子行上；展开后各线程行已有自己的点，聚合点退出。
  await act(async () => {
    root.render(
      <AiChatSidebar
        repos={[
          {
            id: "a",
            label: "a",
            defaultOpen: true,
            threads: [],
            worktrees: [
              {
                id: "a::wt-run",
                label: "wt-run",
                threads: [
                  { id: "t-run", label: "运行中会话", time: "", streaming: true },
                  { id: "t-done", label: "已完成会话", time: "" },
                ],
                worktree: { branch: "wt-run" },
              },
              {
                id: "a::wt-retry",
                label: "wt-retry",
                threads: [
                  { id: "t-retry", label: "退避会话", time: "", streaming: true, retrying: true },
                ],
                worktree: { branch: "wt-retry" },
              },
            ],
          },
        ]}
      />,
    );
  });

  const runRow = node.querySelector<HTMLElement>('button[aria-label="wt-run"]');
  const retryRow = node.querySelector<HTMLElement>('button[aria-label="wt-retry"]');
  if (!runRow || !retryRow) throw new Error("no worktree child rows");

  // Collapsed children carry the aggregate dot; all-retrying degrades to the
  // static variant, same as a thread row.
  const runDot = runRow.querySelector(".sidebar-thread-status");
  expect(runDot?.classList.contains("sidebar-thread-status-processing")).toBe(true);
  expect(runDot?.classList.contains("sidebar-thread-status-retrying")).toBe(false);
  const retryDot = retryRow.querySelector(".sidebar-thread-status");
  expect(retryDot?.classList.contains("sidebar-thread-status-retrying")).toBe(true);

  // Expanding hands the indicator back to the thread rows.
  await act(async () => runRow.click());
  expect(runRow.querySelector(".sidebar-thread-status")).toBeNull();
  const threadDot = threadRow("运行中会话").querySelector(".sidebar-thread-status");
  expect(threadDot?.classList.contains("sidebar-thread-status-processing")).toBe(true);
});

it("工作区头行透传名下所有会话的运行状态（worktree 子级也计入）", async () => {
  // 会话行自己的点只在展开/可见时看得到；工作区行的聚合点让收起与展开
  // 两种形态都能一眼看出这个项目还有东西在跑。
  await render([
    {
      id: "ws-run",
      label: "ws-run",
      defaultOpen: true,
      threads: [
        { id: "t-run", label: "运行中会话", time: "", streaming: true },
        { id: "t-done", label: "已完成会话", time: "" },
      ],
    },
    {
      id: "ws-wt",
      label: "ws-wt",
      threads: [],
      worktrees: [
        {
          id: "ws-wt::child",
          label: "child",
          threads: [
            { id: "t-child-retry", label: "退避会话", time: "", streaming: true, retrying: true },
          ],
          worktree: { branch: "child" },
        },
      ],
    },
    {
      id: "ws-idle",
      label: "ws-idle",
      threads: [{ id: "t-idle", label: "空闲会话", time: "" }],
    },
  ]);

  // 展开的工作区照样带聚合点，与会话行自己的点并存。
  const runDot = rowFor("ws-run").querySelector(".sidebar-thread-status");
  expect(runDot?.classList.contains("sidebar-thread-status-processing")).toBe(true);
  expect(runDot?.classList.contains("sidebar-thread-status-retrying")).toBe(false);

  // worktree 子工作区里的会话也算：全部退避重试时降为静态点。
  const wtDot = rowFor("ws-wt").querySelector(".sidebar-thread-status");
  expect(wtDot?.classList.contains("sidebar-thread-status-processing")).toBe(true);
  expect(wtDot?.classList.contains("sidebar-thread-status-retrying")).toBe(true);

  // 名下没有运行中会话的工作区不渲染点。
  expect(rowFor("ws-idle").querySelector(".sidebar-thread-status")).toBeNull();
});

/** The innermost disclosure region holding the worktree child rows. */
function worktreeDisclosure(): HTMLElement {
  const regions = [...node.querySelectorAll<HTMLElement>('div[class*="transition-[height]"]')]
    .filter((el) => el.querySelector('button[aria-label="pr-1865-fix"]'));
  const region = regions[regions.length - 1];
  if (!region) throw new Error("no worktree group disclosure");
  return region;
}

it("Git 返回真实路径时仍使用原工作区登记，不重复显示待添加操作", async () => {
  useChatStore.setState({ workspaces: [{ id: "other", path: "/alias/archived" }] as Workspace[] });
  vi.spyOn(ipc, "gitWorktreeList").mockResolvedValue([
    checkout("/real/app", "main", { isMain: true, registeredPaths: ["/alias/app"] }),
    checkout("/real/feature", "actual", { registeredPaths: ["/alias/feature"] }),
    checkout("/real/archived", "hidden", { registeredPaths: ["/alias/archived"] }),
    checkout("/real/new", "new-branch"),
  ]);
  await render([{ ...repo("app", true), path: "/alias/app", worktrees: [{
    ...repo("wt", true), label: "original", originalLabel: "feature", path: "/alias/feature",
    worktree: { branch: "old" }, threads: [{ label: "my chat", time: "" }],
  }] }]);
  expect(rowFor("worktree.groupLabel").textContent).toContain(" 2");
  expect(rowFor("original").title).toContain("actual");
  expect(node.textContent).toContain("my chat");
  expect(node.textContent).toContain("new-branch");
  expect(node.textContent).not.toContain("hidden");
  expect(node.querySelector('button[aria-label*="worktree.addExistingHint"][title*="/real/feature"]')).toBeNull();
  await act(async () => useChatStore.setState({ workspaces: [] }));
  expect(node.textContent).toContain("hidden");
});
