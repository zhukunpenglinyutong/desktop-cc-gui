import { beforeEach, describe, expect, it, vi } from "vitest";
import type { Workspace, WorktreeCreateProgress } from "@/lib/ipc";

const repo: Workspace = {
  id: "parent", path: "/projects/示例 repo", name: "示例 repo",
  lastOpenedAt: null, sortOrder: null, groupId: null,
};
const branch = "fix/issue42-xxx";
const path = "/projects/示例 repo-worktrees/fix-issue42-xxx";
const baseRef = "release/1.0.3";
const baseCommit = "0123456789abcdef0123456789abcdef01234567";
const child: Workspace = {
  ...repo, name: "fix-issue42-xxx", id: "child", kind: "worktree", parentId: repo.id, path,
  meta: { worktree: { branch, baseRef, baseCommit } },
};
const listWorkspaces = vi.fn();
const gitRepositorySummaries = vi.fn();
const gitWorktreeCreate = vi.fn();
const sendMessage = vi.fn();
const rememberSessionModel = vi.fn();
const rememberSessionEffort = vi.fn();

// 保留真实工作区刷新、会话启动和侧栏数据，只替换原生 IPC 边界。
vi.mock("@/lib/ipc", async (original) => ({
  ...(await original<typeof import("@/lib/ipc")>()),
  ipc: {
    sendMessage: (...args: unknown[]) => sendMessage(...args),
    rememberSessionModel: (...args: unknown[]) => rememberSessionModel(...args),
    rememberSessionEffort: (...args: unknown[]) => rememberSessionEffort(...args),
    listWorkspaces: () => listWorkspaces(),
    gitRepositorySummaries: (paths: string[]) => gitRepositorySummaries(paths),
    gitWorktreeCreate: (...args: unknown[]) => gitWorktreeCreate(...args),
  },
}));
vi.mock("@/lib/transport", async (original) => ({
  ...(await original<typeof import("@/lib/transport")>()),
  listen: async () => () => {},
}));
vi.mock("@/lib/events", () => ({ listenEngineEvents: async () => () => {} }));

import { useChatStore } from "@/features/chat/store";
import { useWorktreeStore } from "@/features/worktree/store";
import { handle } from "./desktop-requests";

function create(args: Record<string, unknown> = {}) {
  return handle({
    kind: "create_worktree",
    requestId: "create",
    args: { repoPath: repo.path, branch, baseRef, existingBranch: false, ...args },
  });
}

function progress(event: Omit<WorktreeCreateProgress, "creationId">) {
  const store = useWorktreeStore.getState();
  store.applyProgress({ creationId: store.pending[0].creationId, ...event });
}

beforeEach(() => {
  useWorktreeStore.setState({ pending: [] });
  useChatStore.setState({ workspaces: [repo], archivedWorkspaces: [], sessions: [] });
  listWorkspaces.mockReset().mockResolvedValue([repo]);
  gitRepositorySummaries.mockReset().mockResolvedValue([{ changed: 0, untracked: 0, branch: "main" }]);
  gitWorktreeCreate.mockReset().mockResolvedValue(undefined);
  sendMessage.mockReset().mockResolvedValue({ runId: "run", sessionId: "session" });
  rememberSessionModel.mockReset().mockResolvedValue(undefined);
  rememberSessionEffort.mockReset().mockResolvedValue(undefined);
});

describe("create_worktree", () => {
  it("waits for sidebar registration before the returned path can start a Codex session", async () => {
    const refresh = Promise.withResolvers<Workspace[]>();
    listWorkspaces.mockResolvedValueOnce([repo]).mockReturnValueOnce(refresh.promise);
    const replied = vi.fn();
    const result = create().then((value) => {
      replied();
      return value;
    });
    await vi.waitFor(() => expect(gitWorktreeCreate).toHaveBeenCalledTimes(1));
    expect(gitWorktreeCreate).toHaveBeenCalledWith(expect.any(String), {
      repoPath: repo.path, parentWorkspaceId: repo.id, branch, baseRef, existingBranch: false,
      worktreePath: path, prNumber: null, prTitle: null, prUrl: null,
    });
    progress({ stage: "done" });
    await vi.waitFor(() => expect(listWorkspaces).toHaveBeenCalledTimes(2));
    expect(replied).not.toHaveBeenCalled();
    refresh.resolve([repo, child]);
    const created = (await result) as { workspace_path: string };
    expect(created).toEqual({ workspace_id: child.id, workspace_path: path, branch, base_commit: baseCommit });
    expect(sendMessage).not.toHaveBeenCalled();

    const args = {
      engine: "codex", model: "gpt-6.3-astra", effort: "xhigh",
      workspacePath: created.workspace_path, prompt: "检查当前分支",
    };
    await expect(handle({ requestId: "start", kind: "run", args })).resolves.toEqual({
      runId: "run", sessionId: "session",
    });
    expect(sendMessage).toHaveBeenCalledWith(expect.objectContaining({ ...args, sessionId: null }));
    expect(rememberSessionModel).toHaveBeenCalledWith(args.engine, "session", args.model);
    expect(rememberSessionEffort).toHaveBeenCalledWith(args.engine, "session", args.effort);
    expect(useChatStore.getState().sessions).toContainEqual(
      expect.objectContaining({ engine: "codex", workspacePath: path, sessionId: "session" }),
    );
  });

  it("checks out the existing branch without a base or a new name", async () => {
    const existing = { ...child, meta: { worktree: { branch, baseCommit } } };
    listWorkspaces.mockResolvedValueOnce([repo]).mockResolvedValueOnce([repo, existing]);
    const result = create({ existingBranch: true, baseRef: null });
    await vi.waitFor(() => expect(gitWorktreeCreate).toHaveBeenCalledTimes(1));
    expect(gitWorktreeCreate.mock.calls[0][1]).toMatchObject({ branch, baseRef: null, existingBranch: true });
    progress({ stage: "done" });
    await expect(result).resolves.toMatchObject({ branch, base_commit: baseCommit });
  });

  it("checks the database even when the sidebar still has a stale parent", async () => {
    for (const rows of [[], [{ ...repo, kind: "worktree" }], [{ ...repo, meta: { wsl: {} } }]]) {
      listWorkspaces.mockResolvedValueOnce(rows);
      await expect(create()).rejects.toThrow(/repo_path.*工作区/);
    }
    expect(gitRepositorySummaries).not.toHaveBeenCalled();
    expect(gitWorktreeCreate).not.toHaveBeenCalled();
  });

  it("stops before mutation when workspace or Git status reads fail", async () => {
    listWorkspaces.mockRejectedValueOnce(new Error("database offline"));
    await expect(create()).rejects.toThrow(/无法读取.*工作区/);
    gitRepositorySummaries.mockResolvedValueOnce([]);
    await expect(create()).rejects.toThrow(/无法读取 Git 状态/);
    gitRepositorySummaries.mockRejectedValueOnce(new Error("unavailable"));
    await expect(create()).rejects.toThrow(/无法读取 Git 状态/);
    expect(gitWorktreeCreate).not.toHaveBeenCalled();
  });

  it.each([{ changed: 1, untracked: 0 }, { changed: 0, untracked: 1 }])(
    "refuses dirty repositories before any mutation (%o)", async (summary) => {
      gitRepositorySummaries.mockResolvedValueOnce([summary]);
      await expect(create()).rejects.toThrow(/未提交/);
      expect(gitWorktreeCreate).not.toHaveBeenCalled();
    },
  );

  it("rejects a simultaneous creation targeting the same flattened directory", async () => {
    const first = create();
    await vi.waitFor(() => expect(gitWorktreeCreate).toHaveBeenCalledTimes(1));
    await expect(create({ branch: "fix-issue42-xxx" })).rejects.toThrow(/正在创建/);
    expect(gitWorktreeCreate).toHaveBeenCalledTimes(1);
    progress({ stage: "canceled" });
    await expect(first).rejects.toThrow(/取消/);
  });

  it.each([
    ["branch_exists", /分支已存在/],
    ["branch_not_found", /分支不存在/],
    ["branch_checked_out", /已被.*检出/],
    ["dir_exists", /目录已存在/],
    ["base_not_found", /base.*不存在/],
    ["register_failed", /登记失败/],
  ] as const)("reports %s in Chinese and leaves the failure visible", async (errorKind, message) => {
    const result = create();
    await vi.waitFor(() => expect(gitWorktreeCreate).toHaveBeenCalledTimes(1));
    progress({ stage: "failed", errorKind });
    await expect(result).rejects.toThrow(message);
    expect(useWorktreeStore.getState().pending[0].stage).toBe("failed");
    expect(listWorkspaces).toHaveBeenCalledTimes(1);
  });

  it("fails a rejected IPC call even without a progress event", async () => {
    gitWorktreeCreate.mockRejectedValueOnce(new Error("connection lost"));
    await expect(create()).rejects.toThrow(/创建失败/);
    expect(useWorktreeStore.getState().pending[0].onResult).toBeUndefined();
  });

  it.each([
    { label: "missing parent", rows: [child] },
    { label: "missing child", rows: [repo] },
    { label: "wrong parent", rows: [repo, { ...child, parentId: "other" }] },
    { label: "wrong branch", rows: [repo, { ...child, meta: { worktree: { branch: "other", baseCommit } } }] },
    { label: "missing commit", rows: [repo, { ...child, meta: { worktree: { branch } } }] },
  ])("does not report success after refresh with $label", async ({ rows }) => {
    listWorkspaces.mockResolvedValueOnce([repo]).mockResolvedValueOnce(rows);
    const result = create();
    await vi.waitFor(() => expect(gitWorktreeCreate).toHaveBeenCalledTimes(1));
    progress({ stage: "done" });
    await expect(result).rejects.toThrow(/工作区/);
  });
});
