import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import type { GitStatus, Workspace } from "@/lib/ipc";

const gitResolvePrMock = vi.fn();
const gitStatusMock = vi.fn();
const gitBranchesMock = vi.fn();
const gitWorktreeListMock = vi.fn();
vi.mock("@/lib/ipc", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/ipc")>()),
  ipc: {
    gitResolvePr: (...args: unknown[]) => gitResolvePrMock(...args),
    gitStatus: (...args: unknown[]) => gitStatusMock(...args),
    gitBranches: (...args: unknown[]) => gitBranchesMock(...args),
    gitWorktreeList: (...args: unknown[]) => gitWorktreeListMock(...args),
  },
}));

import { useGitStore } from "@/features/git/store";
import { useWorktreeStore } from "./store";
import { WorktreeCreateDialog } from "./WorktreeCreateDialog";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const PARENT = {
  id: "p1",
  path: "/repo/app",
  name: "app",
  lastOpenedAt: null,
  sortOrder: 0,
  groupId: null,
} as Workspace;

const BRANCHES = [
  { name: "main", isRemote: false },
  { name: "v1.0.9", isRemote: false },
  { name: "origin/main", isRemote: true },
];

function status(branch: string): GitStatus {
  return { branch, staged: [], unstaged: [], untracked: [] };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

let container: HTMLDivElement;
let root: Root;

// ModalShell 走 portal 渲染到 body，查询必须在 document.body 上做。
// base 下拉的触发器是「新分支」页签里唯一带 git-branch 图标的按钮。
function baseTrigger(): HTMLButtonElement {
  const trigger = [...document.body.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.querySelector(".lucide-git-branch") != null,
  );
  expect(trigger).toBeTruthy();
  return trigger!;
}

function row(text: string): HTMLButtonElement | null {
  return (
    [...document.body.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.trim() === text,
    ) ?? null
  );
}

/** 键盘开下拉：jsdom 没有 PointerEvent，react-aria 走"仅测试用"的 mouse 兜底
 *  分支，合成 mouse 事件序列时好时坏；keydown/keyup 这条路稳定。 */
async function openBaseDropdown() {
  const trigger = baseTrigger();
  await act(async () => {
    trigger.focus();
    trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  });
  await act(async () => {
    trigger.dispatchEvent(new KeyboardEvent("keyup", { key: "Enter", bubbles: true }));
  });
  expect(trigger.getAttribute("aria-expanded")).toBe("true");
}

function render() {
  act(() => {
    root.render(<WorktreeCreateDialog parent={PARENT} onClose={() => undefined} />);
  });
}

describe("WorktreeCreateDialog", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useGitStore.setState({
      statusByWorkspace: {},
      branchesByWorkspace: {},
      fetchedAtByWorkspace: {},
      notRepoByWorkspace: {},
      errorByWorkspace: {},
    });
    useWorktreeStore.setState({ pending: [], prefs: { location: null, openSessionAfter: true } });
    gitBranchesMock.mockResolvedValue(BRANCHES);
    gitWorktreeListMock.mockResolvedValue([]);
    gitStatusMock.mockResolvedValue(status("v1.0.9"));
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  it("已有分支显示主工作区和关联目录，悬停可见完整路径，占用项仍不可选", async () => {
    gitWorktreeListMock.mockResolvedValue([
      { path: PARENT.path, branch: "v1.0.9", isMain: true },
      { path: "/repo/app-mobile", branch: "main", isMain: false },
    ]);
    render();
    await act(async () => {});
    await act(async () => row(i18n.t("worktree.tabExistingBranch"))!.click());
    await openBaseDropdown();
    const blocked = [...document.body.querySelectorAll<HTMLElement>('[aria-disabled="true"]')];
    const main = blocked.find((item) => item.textContent?.includes("v1.0.9"));
    const linked = blocked.find((item) => item.textContent?.includes("main"));
    expect(main?.textContent).toContain(i18n.t("worktree.mainCheckout"));
    expect(main?.title).toContain(PARENT.path);
    expect(linked?.textContent).toContain("app-mobile");
    expect(linked?.title).toContain("/repo/app-mobile");
    expect(row("main")).toBeNull();
    expect(row("v1.0.9")).toBeNull();
  });

  it("Git 清单失败时显示原因，不能把所有分支当作空闲", async () => {
    gitWorktreeListMock.mockRejectedValue(new Error("git unavailable"));
    render();
    await act(async () => {});
    await act(async () => row(i18n.t("worktree.tabExistingBranch"))!.click());
    expect(document.body.querySelector('[role="alert"]')?.textContent).toContain("git unavailable");
    expect(document.body.querySelector("button .lucide-git-branch")).toBeNull();
    expect(row(i18n.t("worktree.createSubmit"))?.disabled).toBe(true);
  });

  it.each(["", "#17"])("PR 请求晚到时，当前输入 %j 决定预览和提交状态", async (next) => {
    const pending = deferred<unknown>();
    const result = {
      repo: "owner/project", number: 17, degraded: false,
      branchConflict: false, dirConflict: false,
    };
    gitResolvePrMock.mockReturnValueOnce(pending.promise).mockResolvedValue(result);
    render();
    await act(async () => {});
    await act(async () => row(i18n.t("worktree.tabFromPr"))!.click());
    const field = [...document.body.querySelectorAll("input")].find(
      (input) => input.placeholder === i18n.t("worktree.prInputPlaceholder"),
    )!;
    const type = (value: string) => act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(field, value);
      field.dispatchEvent(new Event("input", { bubbles: true }));
    });
    vi.useFakeTimers();
    try {
      type("17");
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(gitResolvePrMock).toHaveBeenCalledOnce();
      type(next);
      await act(async () => { pending.resolve({ ...result, title: "old result" }); });
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(document.body.textContent).not.toContain("old result");
      expect(row(i18n.t("worktree.createSubmit"))?.disabled).toBe(next === "");
    } finally {
      vi.useRealTimers();
    }
  });

  it("修改目录后不再显示旧目录的 PR 冲突提示", async () => {
    const result = {
      repo: "owner/project", number: 17, degraded: false,
      branchConflict: false, dirConflict: true,
    };
    gitResolvePrMock.mockResolvedValueOnce(result).mockResolvedValue({ ...result, dirConflict: false });
    render();
    await act(async () => {});
    await act(async () => row(i18n.t("worktree.tabFromPr"))!.click());
    const inputs = [...document.body.querySelectorAll("input")];
    const pr = inputs.find((input) => input.placeholder === i18n.t("worktree.prInputPlaceholder"))!;
    const edit = (input: HTMLInputElement, value: string) => act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(input, value);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    vi.useFakeTimers();
    try {
      edit(pr, "17");
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(document.body.textContent).toContain(i18n.t("worktree.dirConflict"));
      const dir = inputs.find((input) => input.value === gitResolvePrMock.mock.calls[0][3])!;
      edit(dir, "/repo/new-location");
      expect(document.body.textContent).not.toContain(i18n.t("worktree.dirConflict"));
      expect(row(i18n.t("worktree.createSubmit"))?.disabled).toBe(true);
      await act(async () => { await vi.advanceTimersByTimeAsync(450); });
      expect(gitResolvePrMock.mock.calls[1][3]).toBe("/repo/new-location");
      expect(row(i18n.t("worktree.createSubmit"))?.disabled).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("默认取当前分支，而不是远程 main", async () => {
    render();
    await act(async () => {});
    expect(gitStatusMock).toHaveBeenCalledWith(PARENT.path);
    expect(baseTrigger().textContent).toBe("v1.0.9");
  });

  it("当前分支是 main 时默认 origin/main（本地 main 可能落后）", async () => {
    gitStatusMock.mockResolvedValue(status("main"));
    render();
    await act(async () => {});
    expect(baseTrigger().textContent).toBe("origin/main");
  });

  it("status 晚于分支列表到达时，默认值跟着当前分支走", async () => {
    const pending = deferred<GitStatus>();
    gitStatusMock.mockReturnValue(pending.promise);
    render();
    // 分支列表先到：还没有当前分支可用，先落回兜底顺序。
    await act(async () => {});
    expect(baseTrigger().textContent).toBe("origin/main");
    await act(async () => pending.resolve(status("v1.0.9")));
    expect(baseTrigger().textContent).toBe("v1.0.9");
  });

  it("手选过 base 后，晚到的 status 不覆盖选择", async () => {
    const pending = deferred<GitStatus>();
    gitStatusMock.mockReturnValue(pending.promise);
    render();
    await act(async () => {});
    await openBaseDropdown();
    const main = row("main");
    expect(main).toBeTruthy();
    act(() => main!.click());
    expect(baseTrigger().textContent).toBe("main");
    await act(async () => pending.resolve(status("v1.0.9")));
    expect(baseTrigger().textContent).toBe("main");
    // 键盘/焦点引发的 react-aria 状态更新收尾，别漏到 act 之外。
    await act(async () => {});
  });
});
