import { beforeEach, describe, expect, it, vi } from "vitest";
import type { WorktreeCreateArgs, WorktreeCreateProgress } from "@/lib/ipc";

const removeMock = vi.fn();
const setChatState = vi.fn();
const removeTerminalWorkspace = vi.fn();
const unregisterWorkspace = vi.fn();
vi.mock("@/features/terminal/store", () => ({
  useTerminalStore: { getState: () => ({ removeWorkspace: removeTerminalWorkspace }) },
}));

const createMock = vi.fn();
const cancelMock = vi.fn();
vi.mock("@/lib/ipc", () => ({
  ipc: {
    gitWorktreeRemove: (...args: unknown[]) => removeMock(...args),
    gitWorktreeCreate: (...args: unknown[]) => createMock(...args),
    gitWorktreeCreateCancel: (...args: unknown[]) => cancelMock(...args),
  },
}));

const listenMock = vi.fn();
vi.mock("@/lib/transport", () => ({
  listen: (...args: unknown[]) => listenMock(...args),
}));

const refreshWorkspacesMock = vi.fn();
const startNewChatMock = vi.fn();
const setWorkspaceArchivedMock = vi.fn();
let archivedWorkspaces: string[] = [];
vi.mock("@/features/chat/store", () => ({
  useChatStore: {
    setState: setChatState,
    getState: () => ({
      removeWorkspace: unregisterWorkspace,
      refreshWorkspaces: refreshWorkspacesMock,
      startNewChat: startNewChatMock,
      setWorkspaceArchived: setWorkspaceArchivedMock,
      archivedWorkspaces,
    }),
  },
}));

const dismissCenterSurfacesMock = vi.fn();
vi.mock("@/features/chat/center-surfaces", () => ({
  dismissCenterSurfaces: dismissCenterSurfacesMock,
}));

// vi.mock 提升后静态导入拿到的是 mock 版。
import { useWorktreeStore } from "./store";

const ARGS: WorktreeCreateArgs = {
  repoPath: "/repo/app",
  parentWorkspaceId: "ws-parent",
  branch: "pr-1842-x",
  worktreePath: "/repo/app-worktrees/pr-1842-x",
  baseRef: null,
  prNumber: 1842,
  prTitle: "Add worktree support",
  prUrl: "https://github.com/o/r/pull/1842",
  existingBranch: false,
};

function progress(
  creationId: string,
  stage: WorktreeCreateProgress["stage"],
  extra: Partial<WorktreeCreateProgress> = {},
): WorktreeCreateProgress {
  return { creationId, stage, ...extra };
}

function startOne(openSessionAfter = true): string {
  useWorktreeStore.getState().start(ARGS, { parentPath: ARGS.repoPath, openSessionAfter });
  return useWorktreeStore.getState().pending.at(-1)!.creationId;
}

describe("worktree store", () => {
  beforeEach(() => {
    localStorage.clear();
    useWorktreeStore.setState({ pending: [], prefs: { location: null, openSessionAfter: true } });
    removeMock.mockReset();
    setChatState.mockReset();
    unregisterWorkspace.mockReset();
    removeTerminalWorkspace.mockReset();
    createMock.mockReset().mockResolvedValue(undefined);
    cancelMock.mockReset().mockResolvedValue(undefined);
    listenMock.mockReset().mockResolvedValue(() => {});
    refreshWorkspacesMock.mockReset().mockResolvedValue(undefined);
    startNewChatMock.mockReset();
    setWorkspaceArchivedMock.mockReset().mockResolvedValue(undefined);
    archivedWorkspaces = [];
    dismissCenterSurfacesMock.mockReset();
  });

  it("start registers a pending row and launches the backend pipeline", async () => {
    const id = startOne();
    const state = useWorktreeStore.getState();
    expect(state.pending).toHaveLength(1);
    expect(state.pending[0]).toMatchObject({
      creationId: id,
      parentWorkspaceId: "ws-parent",
      branch: "pr-1842-x",
      stage: "validate",
    });
    await vi.waitFor(() => expect(createMock).toHaveBeenCalledWith(id, ARGS));
    expect(listenMock).toHaveBeenCalledWith("worktree://create-progress", expect.any(Function));
  });

  it("running progress updates stage and detail on the matching row only", () => {
    const id = startOne();
    const other = startOne();
    useWorktreeStore.getState().applyProgress(progress(id, "fetch", { message: "origin main" }));
    const [first, second] = useWorktreeStore.getState().pending;
    expect(first).toMatchObject({ creationId: id, stage: "fetch", detail: "origin main" });
    expect(second).toMatchObject({ creationId: other, stage: "validate" });
  });

  it("progress for an unknown creationId is ignored", () => {
    startOne();
    useWorktreeStore.getState().applyProgress(progress("ghost", "add"));
    expect(useWorktreeStore.getState().pending[0].stage).toBe("validate");
  });

  it("done removes the row, refreshes workspaces, then clears surfaces and opens a chat", async () => {
    const id = startOne(true);
    useWorktreeStore.getState().applyProgress(progress(id, "done"));

    expect(useWorktreeStore.getState().pending).toHaveLength(0);
    // Clear other surfaces only when the new chat opens, keeping the file split.
    await vi.waitFor(() =>
      expect(startNewChatMock).toHaveBeenCalledWith(ARGS.worktreePath, undefined, expect.any(Function)),
    );
    expect(dismissCenterSurfacesMock).not.toHaveBeenCalled();
    startNewChatMock.mock.calls[0][2]();
    expect(dismissCenterSurfacesMock).toHaveBeenCalledExactlyOnceWith("keepSplit");
    expect(refreshWorkspacesMock).toHaveBeenCalled();
  });

  it("done without openSessionAfter refreshes but does not open a chat", async () => {
    const id = startOne(false);
    useWorktreeStore.getState().applyProgress(progress(id, "done"));

    await vi.waitFor(() => expect(refreshWorkspacesMock).toHaveBeenCalled());
    expect(startNewChatMock).not.toHaveBeenCalled();
    expect(dismissCenterSurfacesMock).not.toHaveBeenCalled();
  });

  it("done under an archived parent unarchives it so the worktree nests instead of floating top-level", async () => {
    archivedWorkspaces = ["ws-parent"];
    const id = startOne(false);
    useWorktreeStore.getState().applyProgress(progress(id, "done"));

    await vi.waitFor(() => expect(setWorkspaceArchivedMock).toHaveBeenCalledWith("ws-parent", false));
  });

  it("done under a visible parent leaves archive state alone", async () => {
    archivedWorkspaces = ["ws-other"];
    const id = startOne(false);
    useWorktreeStore.getState().applyProgress(progress(id, "done"));

    await vi.waitFor(() => expect(refreshWorkspacesMock).toHaveBeenCalled());
    expect(setWorkspaceArchivedMock).not.toHaveBeenCalled();
  });

  it("failed keeps the row with the error kind for retry", () => {
    const id = startOne();
    useWorktreeStore
      .getState()
      .applyProgress(progress(id, "failed", { errorKind: "fetch_failed", error: "boom" }));
    const row = useWorktreeStore.getState().pending[0];
    expect(row).toMatchObject({ stage: "failed", errorKind: "fetch_failed", error: "boom" });
  });

  it.each(["failed", "canceled"] as const)("does not revive a %s creation on late progress", (stage) => {
    const id = startOne();
    const store = useWorktreeStore.getState();
    store.applyProgress(progress(id, stage, { message: "settled" }));
    const terminal = useWorktreeStore.getState().pending;
    store.applyProgress(progress(id, "add"));
    expect(useWorktreeStore.getState().pending).toBe(terminal);
    store.applyProgress(progress(id, "done"));
    expect(useWorktreeStore.getState().pending).toBe(terminal);
    store.retry(id);
    const retry = useWorktreeStore.getState().pending;
    expect(retry[0].creationId).not.toBe(id);
    expect(retry[0].detail).toBeUndefined();
    store.applyProgress(progress(id, "done"));
    expect(useWorktreeStore.getState().pending).toBe(retry);
  });

  it("accepts the precise backend failure after an invoke fallback, without a second completion", async () => {
    const onResult = vi.fn();
    createMock.mockRejectedValueOnce(new Error("invoke"));
    const store = useWorktreeStore.getState();
    const id = store.start(ARGS, { parentPath: ARGS.repoPath, openSessionAfter: false, onResult });
    await vi.waitFor(() => expect(onResult).toHaveBeenCalledOnce());
    store.applyProgress(progress(id, "failed", { errorKind: "dir_exists", error: "target exists" }));
    expect(useWorktreeStore.getState().pending[0].errorKind).toBe("dir_exists");
    expect(onResult).toHaveBeenCalledOnce();
  });

  it("leaves the terminal and workspace registered when removal fails", async () => {
    removeMock.mockRejectedValueOnce("WORKTREE_CHANGED");
    const onResult = vi.fn();
    useWorktreeStore.getState().remove({
      workspaceId: "child", worktreePath: ARGS.worktreePath, repoPath: ARGS.repoPath,
      branch: ARGS.branch, deleteBranch: false, silent: true, onResult,
    });
    await vi.waitFor(() => expect(onResult).toHaveBeenCalledWith({ ok: false, error: "WORKTREE_CHANGED" }));
    expect(unregisterWorkspace).not.toHaveBeenCalled();
    expect(removeTerminalWorkspace).not.toHaveBeenCalled();
  });

  it.each([
    [{ kind: "unmerged", base: "origin/release" }, "未合入 origin/release"],
    [{ kind: "checked_out_elsewhere", path: "/other/review" }, "/other/review"],
    [{ kind: "changed" }, "已变化"],
    [{ kind: "git_error", message: "cannot lock ref" }, "cannot lock ref"],
  ] as const)("reports the specific reason after successful checkout removal (%j)", async (detail, message) => {
    const result = {
      orphanDirectory: false, branchDeleted: false,
      branchKeptReason: detail.kind === "checked_out_elsewhere" ? detail.kind : "unknown",
      branchKeptDetail: detail,
    };
    removeMock.mockResolvedValueOnce(result);
    const onResult = vi.fn();
    useWorktreeStore.getState().remove({
      workspaceId: "child", worktreePath: ARGS.worktreePath, repoPath: ARGS.repoPath,
      branch: ARGS.branch, deleteBranch: true, onResult,
    });
    await vi.waitFor(() => expect(onResult).toHaveBeenCalledWith({ ok: true, value: result }));
    expect(unregisterWorkspace).toHaveBeenCalledWith("child");
    expect(removeTerminalWorkspace).toHaveBeenCalledWith(ARGS.worktreePath);
    const notice = setChatState.mock.lastCall?.[0].actionError;
    expect(notice).toContain("Worktree 已删除");
    expect(notice).toContain(ARGS.branch);
    expect(notice).toContain(message);
  });

  it("distinguishes a configuration cleanup error from a retained branch", async () => {
    removeMock.mockResolvedValueOnce({ orphanDirectory: false, branchDeleted: true, branchConfigError: "config.lock" });
    useWorktreeStore.getState().remove({
      workspaceId: "child", worktreePath: ARGS.worktreePath, repoPath: ARGS.repoPath,
      branch: ARGS.branch, deleteBranch: true, forceDeleteBranch: true, reviewedRevision: "confirmed",
    });
    await vi.waitFor(() => expect(setChatState).toHaveBeenCalledWith({
      actionError: expect.stringContaining(`Worktree 和本地分支 ${ARGS.branch} 已删除，但未能清理分支配置。\nconfig.lock`),
    }));
  });

  it("cancel forwards to the backend cancellation registry", async () => {
    const id = startOne();
    await vi.waitFor(() => expect(createMock).toHaveBeenCalledWith(id, ARGS));
    useWorktreeStore.getState().cancel(id);
    expect(cancelMock).toHaveBeenCalledWith(id);
  });

  it("retry relaunches a failed creation with a fresh id and the same args", async () => {
    const id = startOne();
    useWorktreeStore.getState().applyProgress(progress(id, "failed", { errorKind: "unknown" }));

    useWorktreeStore.getState().retry(id);

    const state = useWorktreeStore.getState();
    expect(state.pending).toHaveLength(1);
    expect(state.pending[0].creationId).not.toBe(id);
    expect(state.pending[0].stage).toBe("validate");
    await vi.waitFor(() => expect(createMock).toHaveBeenLastCalledWith(state.pending[0].creationId, ARGS));
  });

  it("retry after a name clash renames with a fresh 3-digit suffix", async () => {
    const id = startOne();
    useWorktreeStore
      .getState()
      .applyProgress(progress(id, "failed", { errorKind: "branch_exists", error: "exists" }));

    useWorktreeStore.getState().retry(id);

    const row = useWorktreeStore.getState().pending[0];
    expect(row.branch).toMatch(/^pr-1842-x-\d{3}$/);
    expect(row.branch).not.toBe(ARGS.branch);
    // 目录跟着分支名走，否则重试还会撞 dir_exists
    await vi.waitFor(() => expect(createMock).toHaveBeenLastCalledWith(
      row.creationId,
      expect.objectContaining({
        branch: row.branch,
        worktreePath: `/repo/app-worktrees/${row.branch}`,
      }),
    ));
  });

  it("retry replaces an existing suffix instead of stacking a second one", () => {
    const args = { ...ARGS, branch: "pr-1842-x-482", worktreePath: "/repo/app-worktrees/pr-1842-x-482" };
    useWorktreeStore.getState().start(args, { parentPath: args.repoPath, openSessionAfter: true });
    const id = useWorktreeStore.getState().pending.at(-1)!.creationId;
    useWorktreeStore.getState().applyProgress(progress(id, "failed", { errorKind: "dir_exists" }));

    useWorktreeStore.getState().retry(id);

    const row = useWorktreeStore.getState().pending.at(-1)!;
    expect(row.branch).toMatch(/^pr-1842-x-\d{3}$/);
    expect(row.branch).not.toBe("pr-1842-x-482");
  });

  it("retry on a still-running creation is a no-op", async () => {
    const id = startOne();
    await vi.waitFor(() => expect(createMock).toHaveBeenCalledWith(id, ARGS));
    createMock.mockClear();
    useWorktreeStore.getState().retry(id);
    expect(createMock).not.toHaveBeenCalled();
    expect(useWorktreeStore.getState().pending[0].creationId).toBe(id);
  });

  it("an invoke rejection (event never arrives) fails the row instead of spinning forever", async () => {
    createMock.mockRejectedValueOnce(new Error("ipc down"));
    const id = startOne();
    await vi.waitFor(() => {
      expect(useWorktreeStore.getState().pending[0].stage).toBe("failed");
    });
    expect(useWorktreeStore.getState().pending[0].creationId).toBe(id);
  });

  it("dismiss removes the row without touching the backend", () => {
    const id = startOne();
    useWorktreeStore.getState().applyProgress(progress(id, "failed"));
    useWorktreeStore.getState().dismiss(id);
    expect(useWorktreeStore.getState().pending).toHaveLength(0);
  });

  it("setPrefs persists to localStorage", () => {
    useWorktreeStore.getState().setPrefs({ location: "/custom/dir", openSessionAfter: false });
    const raw = localStorage.getItem("ccgui-next.worktreePrefs:v1");
    expect(raw).toBeTruthy();
    expect(JSON.parse(raw!)).toEqual({ location: "/custom/dir", openSessionAfter: false });
  });
});

describe("worktree creation during progress subscription", () => {
  beforeEach(() => {
    vi.resetModules();
    createMock.mockReset().mockResolvedValue(undefined);
    cancelMock.mockReset().mockResolvedValue(undefined);
    listenMock.mockReset();
  });

  it("fails without starting Git when subscription fails, then retries with a fresh listener", async () => {
    const { useWorktreeStore: fresh } = await import("./store");
    const onResult = vi.fn();
    listenMock.mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce(() => {});
    const id = fresh.getState().start(ARGS, { parentPath: ARGS.repoPath, openSessionAfter: false, onResult });
    await vi.waitFor(() => expect(fresh.getState().pending[0].stage).toBe("failed"));
    expect(onResult).toHaveBeenCalledOnce();
    expect(createMock).not.toHaveBeenCalled();
    fresh.getState().retry(id);
    await vi.waitFor(() => expect(createMock).toHaveBeenCalledOnce());
    expect(listenMock).toHaveBeenCalledTimes(2);
    expect(createMock).toHaveBeenCalledWith(fresh.getState().pending[0].creationId, ARGS);
  });

  it("cancels only the requested row while the shared listener is pending", async () => {
    const { useWorktreeStore: fresh } = await import("./store");
    const listener = Promise.withResolvers<() => void>();
    listenMock.mockReturnValueOnce(listener.promise);
    const start = () => fresh.getState().start(ARGS, { parentPath: ARGS.repoPath, openSessionAfter: false });
    const cancelled = start();
    const keep = start();
    fresh.getState().cancel(cancelled);
    listener.resolve(() => {});
    await vi.waitFor(() => expect(createMock).toHaveBeenCalledWith(keep, ARGS));
    expect(createMock).toHaveBeenCalledOnce();
    expect(cancelMock).not.toHaveBeenCalled();
    expect(listenMock).toHaveBeenCalledOnce();
    expect(fresh.getState().pending[0].stage).toBe("canceled");
  });
});
