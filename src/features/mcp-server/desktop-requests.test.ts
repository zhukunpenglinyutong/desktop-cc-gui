import { beforeEach, describe, expect, it, vi } from "vitest";

const workspaces = vi.hoisted(() => ({ list: [] as unknown[] }));
const gitResolvePr = vi.fn();
const createPluginWorktree = vi.fn();
const startPluginChatRun = vi.fn();

vi.mock("@/lib/ipc", () => ({
  ipc: { gitResolvePr: (...args: unknown[]) => gitResolvePr(...args) },
  worktreeMetaOf: (workspace: { meta?: { worktree?: unknown } }) => workspace.meta?.worktree ?? null,
}));
vi.mock("@/lib/transport", () => ({ listen: () => Promise.resolve(() => {}) }));
vi.mock("@/hooks/use-tauri-event", () => ({ subscribeTauriEvent: () => () => {} }));
vi.mock("@/features/chat/store", () => ({
  useChatStore: { getState: () => ({ workspaces: workspaces.list }) },
}));
vi.mock("@/features/plugins/runtime/worktree-bridge", () => ({
  createPluginWorktree: (...args: unknown[]) => createPluginWorktree(...args),
}));
vi.mock("@/features/plugins/runtime/session-run-bridge", () => ({
  startPluginChatRun: (...args: unknown[]) => startPluginChatRun(...args),
}));

import { handle } from "./desktop-requests";

const REPO = { id: "w1", path: "/Users/me/repo", name: "repo" };

beforeEach(() => {
  workspaces.list = [REPO];
  gitResolvePr.mockReset().mockResolvedValue({
    number: 1601,
    repo: "me/repo",
    degraded: false,
    title: "Keep drafts when switching",
    additions: 312,
    deletions: 40,
    branchConflict: false,
    dirConflict: false,
  });
  createPluginWorktree.mockReset().mockImplementation((_owner, def: { branch: string }) =>
    Promise.resolve({ worktreePath: `/Users/me/repo-worktrees/${def.branch}` }),
  );
  startPluginChatRun.mockReset().mockResolvedValue({ runId: "r1", sessionId: null });
});

describe("open_pr_worktree", () => {
  it("returns the worktree already made for the PR without creating another", async () => {
    workspaces.list = [
      REPO,
      {
        id: "w2",
        path: "/Users/me/repo-worktrees/pr-1601-512",
        kind: "worktree",
        parentId: "w1",
        meta: { worktree: { branch: "pr-1601-512", prNumber: 1601 } },
      },
    ];

    const result = await handle({
      requestId: "q",
      kind: "open_pr_worktree",
      args: { repoPath: REPO.path, pr: "#1601" },
    });

    expect(result).toEqual({
      worktreePath: "/Users/me/repo-worktrees/pr-1601-512",
      branch: "pr-1601-512",
      created: false,
    });
    expect(createPluginWorktree).not.toHaveBeenCalled();
  });

  it("creates a worktree named after the PR through the host worktree path", async () => {
    const result = await handle({
      requestId: "q",
      kind: "open_pr_worktree",
      args: { repoPath: REPO.path, pr: "1601" },
    });

    const [, def] = createPluginWorktree.mock.calls[0];
    expect(def).toMatchObject({
      repoPath: REPO.path,
      parentWorkspaceId: "w1",
      prNumber: 1601,
      prTitle: "Keep drafts when switching",
      prUrl: "https://github.com/me/repo/pull/1601",
    });
    expect(def.branch).toMatch(/^pr-1601-keep-drafts-when-switching-\d{3}$/);
    expect(result).toMatchObject({ created: true, pr: { additions: 312, deletions: 40 } });
  });

  it("makes one worktree when the same PR is asked for twice at once", async () => {
    const request = { requestId: "q", kind: "open_pr_worktree", args: { repoPath: REPO.path, pr: "1601" } };

    const [first, second] = await Promise.all([handle(request), handle(request)]);

    expect(createPluginWorktree).toHaveBeenCalledTimes(1);
    expect(second).toEqual(first);
  });

  it("names the open repositories when repo_path is not one of them", async () => {
    await expect(
      handle({ requestId: "q", kind: "open_pr_worktree", args: { repoPath: "/elsewhere", pr: "1" } }),
    ).rejects.toThrow(/not open in CC GUI\. Open ones: \/Users\/me\/repo/);
  });
});

describe("run", () => {
  it("starts the session through the host chat path", async () => {
    const result = await handle({
      requestId: "q",
      kind: "run",
      args: {
        engine: "claude",
        workspacePath: REPO.path,
        prompt: "/aimax:code-review 审查这个PR",
        model: "claude-opus-5-5",
        effort: "xhigh",
        sessionId: null,
      },
    });

    expect(startPluginChatRun).toHaveBeenCalledWith("host:mcp-server", {
      engine: "claude",
      prompt: "/aimax:code-review 审查这个PR",
      workspacePath: REPO.path,
      model: "claude-opus-5-5",
      effort: "xhigh",
      sessionId: null,
    });
    expect(result).toEqual({ runId: "r1", sessionId: null });
  });

  it("refuses a workspace CC GUI does not have", async () => {
    await expect(
      handle({ requestId: "q", kind: "run", args: { engine: "claude", workspacePath: "/tmp/x", prompt: "hi" } }),
    ).rejects.toThrow(/workspace_path \/tmp\/x is not open in CC GUI/);
    expect(startPluginChatRun).not.toHaveBeenCalled();
  });
});
