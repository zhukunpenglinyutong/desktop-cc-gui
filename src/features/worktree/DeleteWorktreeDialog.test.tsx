import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import type { Workspace } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { useTerminalStore } from "@/features/terminal/store";
import { useWorktreeStore } from "./store";

const gitStatusMock = vi.fn();
const gitBranchMergedMock = vi.fn();
const gitWorktreeListMock = vi.fn();
const gitWorktreeRemoveMock = vi.fn();
const removeWorkspaceMock = vi.fn(async () => {});
vi.mock("@/lib/ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/ipc")>()),
  ipc: {
    gitWorktreeRemovalStatus: (...args: unknown[]) => gitStatusMock(...args),
    gitBranchMerged: (...args: unknown[]) => gitBranchMergedMock(...args),
    gitWorktreeList: (...args: unknown[]) => gitWorktreeListMock(...args),
    gitWorktreeRemove: (...args: unknown[]) => gitWorktreeRemoveMock(...args),
  },
}));

import { DeleteWorktreeDialog } from "./DeleteWorktreeDialog";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const PARENT: Workspace = {
  id: "p1",
  path: "/repo/app",
  name: "app",
  lastOpenedAt: null,
  sortOrder: 0,
  groupId: null,
} as Workspace;

const WT: Workspace = {
  id: "wt1",
  path: "/repo/app-worktrees/pr-1842",
  name: "pr-1842",
  lastOpenedAt: null,
  sortOrder: 1,
  groupId: null,
  kind: "worktree",
  parentId: "p1",
  meta: { worktree: { branch: "pr-1842-fix", baseRef: "main" } },
} as Workspace;

const REVIEW = {
  branch: "pr-1842-fix",
  head: "aaa", headSaved: true, revision: "version", ahead: 1,
  staged: [{ path: "src/session.rs", status: "M" }],
  unstaged: [{ path: "README.md", status: "M" }],
  untracked: [],
  branchMerge: { base: "origin/review", merged: false },
};

let container: HTMLDivElement;
let root: Root;
let closed: boolean;

function render(workspace: Workspace = WT) {
  closed = false;
  act(() => {
    root.render(<DeleteWorktreeDialog workspace={workspace} onClose={() => (closed = true)} />);
  });
}

// ModalShell 走 portal 渲染到 body，查询必须在 document.body 上做。
function button(text: string): HTMLButtonElement | null {
  return [...document.body.querySelectorAll("button")].find((b) => b.textContent?.includes(text)) ?? null;
}

function bodyText(): string {
  return document.body.textContent ?? "";
}

/** 真实鼠标按压：react-aria 的复选框 label 只在鼠标按压时切换，裸 click()
 *  或 detail=0 的事件会被当成 virtual 点击放行，所以带上 detail=1。 */
async function press(el: Element) {
  await act(async () => {
    for (const type of ["pointerdown", "mousedown", "pointerup", "mouseup", "click"]) {
      el.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, detail: 1, button: 0 }));
    }
  });
}

describe("DeleteWorktreeDialog", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useChatStore.setState({
      workspaces: [PARENT, WT], openTabs: [], streamingByKey: {}, actionError: null, removeWorkspace: removeWorkspaceMock,
    });
    useTerminalStore.setState({ tabsByWorkspace: {} });
    useWorktreeStore.setState({ gitByParent: {} });
    gitStatusMock.mockResolvedValue(REVIEW);
    gitWorktreeListMock.mockResolvedValue([
      { path: WT.path, branch: "pr-1842-fix", head: "aaa", isMain: false, locked: false, prunable: false },
    ]);
    gitWorktreeRemoveMock.mockResolvedValue({ orphanDirectory: false, branchDeleted: false });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    removeWorkspaceMock.mockClear();
  });

  it.each([
    ["status", "directory"],
    ["list", "version"],
    ["detached", "detached"],
    ["missing", "version"],
  ])("预检异常时可直接删除目录并保留分支 (%s)", async (mode, reviewedRevision) => {
    const workspace = mode === "detached" ? { ...WT, meta: undefined } : WT;
    if (mode === "status") gitStatusMock.mockResolvedValue({ revision: "directory" });
    if (mode === "list") gitWorktreeListMock.mockRejectedValue(new Error("list failed"));
    if (mode === "missing") gitWorktreeListMock.mockResolvedValue([]);
    if (mode === "detached") {
      gitWorktreeListMock.mockResolvedValue([{ path: WT.path, branch: null, head: "abc", isMain: false }]);
      gitStatusMock.mockResolvedValue({ branch: "HEAD", head: "abc", headSaved: false, revision: "detached", staged: [], unstaged: [], untracked: [] });
    }
    render(workspace);
    await act(async () => {});
    expect(bodyText()).not.toContain("没有未提交或未推送的改动");
    expect(button("仅移除登记")).not.toBeNull();
    expect(document.body.querySelector('input[type="checkbox"]')).toBeNull();
    expect(bodyText()).toContain(mode === "detached" ? "分离 HEAD" : "无法确认");
    expect(button("删除 Worktree")!.disabled).toBe(false);
    expect(gitWorktreeRemoveMock).not.toHaveBeenCalled();
    await act(async () => button("删除 Worktree")!.click());
    await vi.waitFor(() => expect(gitWorktreeRemoveMock).toHaveBeenCalledExactlyOnceWith(
      PARENT.path, WT.path, null, false, { reviewedRevision, expectUnregistered: false, force: true },
    ));
    expect(closed).toBe(true);
    expect(removeWorkspaceMock).toHaveBeenCalledExactlyOnceWith(WT.id);
  });

  it("无法核实目录身份时只允许移除登记", async () => {
    gitStatusMock.mockRejectedValue(new Error("WORKTREE_CHANGED"));
    render();
    await act(async () => {});
    expect(bodyText()).toContain("已停止删除");
    expect(button("删除 Worktree")!.disabled).toBe(true);
    await act(async () => button("仅移除登记")!.click());
    await vi.waitFor(() => expect(removeWorkspaceMock).toHaveBeenCalledExactlyOnceWith(WT.id));
    expect(gitWorktreeRemoveMock).not.toHaveBeenCalled();
  });

  it("确认后目录变化时保留登记并提示重新检查", async () => {
    gitStatusMock.mockResolvedValue({ revision: "directory" });
    gitWorktreeRemoveMock.mockRejectedValueOnce("WORKTREE_CHANGED");
    render();
    await act(async () => {});
    await act(async () => button("删除 Worktree")!.click());
    await vi.waitFor(() => expect(useChatStore.getState().actionError).toContain("请重新检查"));
    expect(removeWorkspaceMock).not.toHaveBeenCalled();
  });

  it("取消直接删除不写入，Git 拒绝时保留登记并显示错误", async () => {
    gitStatusMock.mockResolvedValue({ revision: "directory" });
    render();
    await act(async () => {});
    await act(async () => button("取消")!.click());
    expect(closed).toBe(true);
    expect(gitWorktreeRemoveMock).not.toHaveBeenCalled();
    expect(removeWorkspaceMock).not.toHaveBeenCalled();

    await act(async () => root.render(null));
    gitWorktreeRemoveMock.mockRejectedValueOnce("Git refused removal");
    render();
    await act(async () => {});
    await act(async () => button("删除 Worktree")!.click());
    await vi.waitFor(() => expect(useChatStore.getState().actionError).toBe("Git refused removal"));
    expect(useWorktreeStore.getState().removingPaths.has(WT.path)).toBe(false);
    expect(removeWorkspaceMock).not.toHaveBeenCalled();
  });

  it("分离提交已有持久引用时提示引用仍保留", async () => {
    gitWorktreeListMock.mockResolvedValue([{ path: WT.path, branch: null, head: "abc", isMain: false }]);
    gitStatusMock.mockResolvedValue({
      branch: "HEAD", head: "abc", headSaved: true, revision: "saved",
      staged: [], unstaged: [], untracked: [],
    });
    render({ ...WT, meta: undefined });
    await act(async () => {});
    expect(bodyText()).toContain("分离 HEAD");
    expect(document.body.querySelector('input[type="checkbox"]')).toBeNull();
    expect(button("删除 Worktree")!.disabled).toBe(false);
  });

  it("预检展示未提交/未推送/未合入三类警告", async () => {
    render();
    await act(async () => {});
    const text = bodyText();
    expect(text).toContain("2 个文件有未提交变更");
    expect(text).toContain("1 个提交未推送");
    expect(text).toContain("未合入 origin/review");
    expect(text).not.toContain("未合入 main");
    expect(gitStatusMock).toHaveBeenCalledWith(PARENT.path, WT.path);
    expect(gitBranchMergedMock).not.toHaveBeenCalled();
  });

  it("未合入时默认保留，明确勾选强删后才授权强制删除本地分支", async () => {
    render();
    await act(async () => {});
    expect(bodyText()).toContain("强制删除本地分支 pr-1842-fix");
    expect(bodyText()).toContain("未合并的提交可能丢失");
    expect(bodyText()).toContain("不会删除远程分支");
    const input = document.body.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(input.checked).toBe(false);
    expect(button("删除 Worktree")!.textContent).toBe("删除 Worktree");
    await act(async () => input.click());
    expect(gitWorktreeRemoveMock).not.toHaveBeenCalled();
    await act(async () => button("删除 Worktree 并强制删除分支")!.click());
    await vi.waitFor(() => expect(gitWorktreeRemoveMock).toHaveBeenCalledExactlyOnceWith(
      PARENT.path, WT.path, "pr-1842-fix", true,
      { reviewedRevision: "version", expectUnregistered: false, force: false, forceDeleteBranch: true },
    ));
  });

  it("切换目标不继承强删授权，取消勾选只删除目录", async () => {
    render();
    await act(async () => {});
    const checkbox = () => document.body.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    await act(async () => checkbox().click());
    expect(checkbox().checked).toBe(true);
    render({ ...WT, id: "another-registration" });
    await act(async () => {});
    expect(checkbox().checked).toBe(false);
    await act(async () => checkbox().click());
    await act(async () => checkbox().click());
    expect(button("删除 Worktree")!.textContent).toBe("删除 Worktree");
    await act(async () => button("删除 Worktree")!.click());
    await vi.waitFor(() => expect(gitWorktreeRemoveMock).toHaveBeenCalledExactlyOnceWith(
      PARENT.path, WT.path, "pr-1842-fix", false, { reviewedRevision: "version", expectUnregistered: false, force: false },
    ));
  });

  it.each([true, false])("分支同时被其他 Worktree 占用时显示路径且只删除目录 (merged=%s)", async (merged) => {
    gitStatusMock.mockResolvedValue({ ...REVIEW, branchMerge: { base: "main", merged } });
    gitWorktreeListMock.mockResolvedValue([
      { path: "/actual/path", registeredPaths: [WT.path], branch: REVIEW.branch, head: REVIEW.head, isMain: false },
      { path: "/different/path", branch: REVIEW.branch, head: REVIEW.head, isMain: true },
    ]);
    render();
    await act(async () => {});
    expect(bodyText()).toContain("/different/path");
    expect(bodyText()).not.toContain("/actual/path");
    expect(document.body.querySelector('input[type="checkbox"]')).toBeNull();
    await act(async () => button("删除 Worktree")!.click());
    await vi.waitFor(() => expect(gitWorktreeRemoveMock).toHaveBeenCalledExactlyOnceWith(
      PARENT.path, WT.path, null, false, { reviewedRevision: "version", expectUnregistered: false, force: false },
    ));
  });

  it("全干净时只显示安全提示", async () => {
    gitStatusMock.mockResolvedValue({ ...REVIEW, branchMerge: { base: "main", merged: true }, ahead: 0, staged: [], unstaged: [] });
    render();
    await act(async () => {});
    const text = bodyText();
    expect(text).toContain("没有未提交或未推送的改动");
    // 不出现三类警告行。
    expect(text).not.toContain("有未提交变更");
    expect(text).not.toContain("个提交未推送");
    expect(text).not.toContain("分支 pr-1842-fix 未合入");
  });

  it.each([null, "new-branch"])("外部切换到 %s 后直接删除目录，保留原分支和当前分支", async (branch) => {
    gitWorktreeListMock.mockResolvedValue([{ path: WT.path, branch, head: "aaa", isMain: false }]);
    gitStatusMock.mockResolvedValue({
      branch: branch ?? "HEAD", head: "aaa", headSaved: branch !== null, revision: "new",
      staged: [], unstaged: [], untracked: [{ path: "notes.md", status: "?" }],
    });
    render();
    await act(async () => {});
    expect(document.body.querySelector('input[type="checkbox"]')).toBeNull();
    expect(bodyText()).not.toContain("pr-1842-fix 未合入");
    expect(bodyText()).toContain(branch ?? "分离 HEAD");
    expect(bodyText()).toContain("notes.md");
    expect(button("删除 Worktree")!.disabled).toBe(false);
    await act(async () => button("删除 Worktree")!.click());
    await vi.waitFor(() => expect(gitWorktreeRemoveMock).toHaveBeenCalledExactlyOnceWith(
      PARENT.path, WT.path, null, false, { reviewedRevision: "new", expectUnregistered: false, force: true },
    ));
  });

  it("无上游不显示已推送，分支切换后仍可选择仅移除登记", async () => {
    gitStatusMock.mockResolvedValue({ ...REVIEW, branchMerge: { base: "develop", merged: true }, ahead: undefined, staged: [], unstaged: [] });
    render();
    await act(async () => {});
    expect(bodyText()).toContain("无法确认推送状态");
    expect(bodyText()).not.toContain("没有未提交或未推送的改动");
    expect(button("删除 Worktree")!.disabled).toBe(false);
    render({ ...WT, meta: undefined });
    await act(async () => {});
    await act(async () => button("仅移除登记")!.click());
    await vi.waitFor(() => expect(removeWorkspaceMock).toHaveBeenCalledWith(WT.id));
    expect(gitWorktreeRemoveMock).not.toHaveBeenCalled();
  });

  it("合并状态查询失败时会保留分支", async () => {
    gitStatusMock.mockResolvedValue({ ...REVIEW, branchMerge: undefined });
    render();
    await act(async () => {});
    expect(bodyText()).toContain("无法确认合并状态");
    expect(document.body.querySelector('input[type="checkbox"]')).toBeNull();
    expect(button("删除 Worktree")!.disabled).toBe(false);
  });

  it("锁定的 Worktree 显示原因，确认后强制移除目录", async () => {
    gitWorktreeListMock.mockResolvedValue([
      { path: WT.path, branch: "pr-1842-fix", head: "aaa", isMain: false, locked: true, lockReason: "out on loan", prunable: false },
    ]);
    render();
    await act(async () => {});
    expect(bodyText()).toContain("out on loan");
    expect(document.body.querySelector('input[type="checkbox"]')).toBeNull();
    const submit = button("删除 Worktree")!;
    expect(submit.disabled).toBe(false);
    await act(async () => submit.click());
    await vi.waitFor(() => expect(gitWorktreeRemoveMock).toHaveBeenCalledExactlyOnceWith(
      PARENT.path, WT.path, null, false, { reviewedRevision: "version", expectUnregistered: false, force: true },
    ));
  });

  it("勾选删除分支后按钮文案升级，提交走后台删除并立即关闭", async () => {
    gitStatusMock.mockResolvedValue({ ...REVIEW, branchMerge: { base: "main", merged: true } });
    render();
    await act(async () => {});
    expect(button("删除 Worktree 和分支")).toBeNull();

    const checkbox = document.body.querySelector('input[type="checkbox"]') ??
      document.body.querySelector("[role=checkbox]");
    expect(checkbox).not.toBeNull();
    await act(async () => {
      (checkbox as HTMLElement).click();
    });
    const submit = button("删除 Worktree 和分支")!;
    expect(submit.disabled).toBe(false);

    await act(async () => {
      submit.click();
    });
    // 即关：后台 remove 异步完成，但对话框已关闭。
    expect(closed).toBe(true);
    await vi.waitFor(() => expect(gitWorktreeRemoveMock).toHaveBeenCalledWith(
      PARENT.path,
      WT.path,
      "pr-1842-fix",
      true,
      { reviewedRevision: "version", expectUnregistered: false, force: false },
    ));
  });

  it("点击「删除分支」下方的说明文字也能切换勾选，说明作为描述而非名称", async () => {
    gitStatusMock.mockResolvedValue({ ...REVIEW, branchMerge: { base: "develop", merged: true } });
    render();
    await act(async () => {});
    const hint = [...document.body.querySelectorAll("span")].find(
      (el) => el.textContent === "此分支已合入 develop。不会删除远程分支。",
    );
    expect(hint).toBeDefined();
    const input = document.body.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(input.getAttribute("aria-describedby")).toBe(hint!.id);
    const name = document.getElementById(input.getAttribute("aria-labelledby") ?? "");
    expect(name?.textContent).toBe("同时删除本地分支 pr-1842-fix");

    await press(hint!);
    expect(input.checked).toBe(true);
    expect(button("删除 Worktree 和分支")).not.toBeNull();

    await press(hint!);
    expect(input.checked).toBe(false);
    expect(button("删除 Worktree 和分支")).toBeNull();
  });

  it("父工作区缺失时退化为仅移除登记（不碰 git）", async () => {
    useChatStore.setState({ workspaces: [WT] });
    render();
    await act(async () => {});
    expect(bodyText()).toContain("无法定位主仓库");
    const submit = button("移除登记")!;
    await act(async () => {
      submit.click();
    });
    await vi.waitFor(() => expect(closed).toBe(true));
    expect(gitWorktreeRemoveMock).not.toHaveBeenCalled();
    expect(removeWorkspaceMock).toHaveBeenCalledWith(WT.id);
  });
});
