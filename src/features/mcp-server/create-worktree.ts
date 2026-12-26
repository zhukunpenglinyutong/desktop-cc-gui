import { useChatStore } from "@/features/chat/store";
import { defaultWorktreePath } from "@/features/worktree/pr-input";
import { ensureWorktreeEvents, useWorktreeStore } from "@/features/worktree/store";
import { zh } from "@/i18n/zh";
import { ipc, worktreeMetaOf, type WorktreeCreateProgress, type WorktreeErrorKind } from "@/lib/ipc";

/** MCP 客户端要求中文诊断，不随桌面窗口当前语言切换。 */
const errors: Partial<Record<WorktreeErrorKind, string>> = {
  branch_exists: "分支已存在，若要检出该分支请传 existing_branch=true 并省略 base_ref",
  branch_not_found: zh.worktree.errorBranchNotFound,
  branch_checked_out: zh.worktree.errorBranchCheckedOut,
  dir_exists: zh.worktree.errorDirExists,
  base_not_found: "base_ref 不存在或无法解析为提交",
  invalid_branch: zh.worktree.errorInvalidBranch,
  not_a_repo: zh.worktree.errorNotARepo,
  repo_open_failed: "无法打开 Git 仓库",
  fetch_failed: zh.worktree.errorFetchFailed,
  add_failed: "Git 创建 Worktree 失败，请检查分支和目录权限",
  register_failed: "Worktree 已创建，但工作区登记失败",
  sparse_checkout_empty: zh.worktree.errorSparseCheckoutEmpty,
};

/** 与对话框共用创建、登记和刷新流程。新分支的起点只认调用方的 base_ref。 */
export async function createBranchWorktree(
  repoPath: string,
  branch: string,
  existingBranch: boolean,
  baseRef: string | null,
) {
  // 侧栏缓存可能尚未加载或已经过期，按应用当前数据库里的父记录授权。
  const rows = await ipc.listWorkspaces().catch(() => {
    throw new Error("无法读取 CC GUI 工作区列表");
  });
  const repo = rows.find(
    (row) => row.path === repoPath && row.kind !== "worktree" && !Object.hasOwn(row.meta ?? {}, "wsl"),
  );
  if (!repo) throw new Error(`repo_path「${repoPath}」不在 CC GUI 的本地父工作区列表中`);

  const [status] = await ipc.gitRepositorySummaries([repoPath]).catch(() => []);
  if (!status) throw new Error(`无法读取 Git 状态，请确认「${repoPath}」是仓库根目录`);
  if (status.changed || status.untracked) {
    throw new Error(`仓库「${repoPath}」有未提交的改动或未跟踪文件，请先提交或用 git stash -u 保存`);
  }

  if (!(await ensureWorktreeEvents())) throw new Error("无法订阅 Worktree 创建进度，请重试");
  const worktreePath = defaultWorktreePath(repoPath, branch);
  const store = useWorktreeStore.getState();
  // fix/a 与 fix-a 落到同一目录，不能并发执行两次 git worktree add。
  const busy = store.pending.some(
    (row) => row.args.worktreePath === worktreePath && row.stage !== "failed" && row.stage !== "canceled",
  );
  if (busy) {
    throw new Error(`正在创建目标目录为「${worktreePath}」的 Worktree`);
  }
  const result = await new Promise<WorktreeCreateProgress>((resolve) => {
    store.start(
      {
        repoPath,
        parentWorkspaceId: repo.id,
        branch,
        baseRef,
        existingBranch,
        worktreePath,
        prNumber: null,
        prTitle: null,
        prUrl: null,
      },
      { parentPath: repoPath, openSessionAfter: false, onResult: resolve },
    );
  });
  if (result.stage === "canceled") throw new Error(`已取消创建 Worktree「${branch}」`);
  if (result.stage !== "done") {
    const reason = errors[result.errorKind ?? "unknown"] ?? zh.worktree.errorUnknown;
    const target = result.errorKind === "base_not_found" ? baseRef : branch;
    throw new Error(`${reason}（${target}，${worktreePath}）`);
  }

  // 只返回 start_session 能立即查到的实际记录，不能用预估路径或新生成的 UUID。
  const workspaces = useChatStore.getState().workspaces;
  const workspace = workspaces.find(
    (row) => row.kind === "worktree" && row.parentId === repo.id && row.path === worktreePath,
  );
  const meta = workspace && worktreeMetaOf(workspace);
  if (!workspace || meta?.branch !== branch || !workspaces.some((row) => row.id === repo.id)) {
    throw new Error(`Worktree 已创建，但刷新后未找到对应的子工作区「${worktreePath}」`);
  }
  if (!meta.baseCommit) throw new Error(`工作区「${worktreePath}」已登记，但无法读取起始提交`);
  return {
    workspace_id: workspace.id,
    workspace_path: workspace.path,
    branch: meta.branch,
    base_commit: meta.baseCommit,
  };
}
