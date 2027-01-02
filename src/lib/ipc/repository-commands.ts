import { invoke } from "../transport";
import type {
  WorktreeInfo, WorktreeCreateArgs, WorktreeRemoveResult, WorktreeBranchMerge, PrPreview, GitStatus, GitImageDiff, GitCommitExpectation,
  RepositorySummary, WorkspaceOwner, FileTreeColor, GitTreeLevel, GitTreeStatus, BranchInfo,
} from "./workspace";

/** A directory-only review can never authorize deleting a branch. */
type WorktreeRemovalReview =
  | (GitStatus & {
      head: string;
      headSaved: boolean;
      revision: string;
      branchMerge?: WorktreeBranchMerge;
    })
  | { revision: string; branch?: never };

export const repositoryCommands = {
  // git
  gitStatus: (path: string) => invoke<GitStatus>("git_status", { path }),
  gitRepositorySummaries: (paths: string[]) =>
    invoke<RepositorySummary[]>("git_repository_summaries", { paths }),
  /** Owner avatars for sidebar rows (GitHub `origin` remote → login). */
  gitWorkspaceOwners: (paths: string[]) =>
    invoke<WorkspaceOwner[]>("git_workspace_owners", { paths }),
  gitFileColors: (path: string, files: string[]) =>
    invoke<Record<string, FileTreeColor>>("git_file_colors", { path, files }),
  gitTreeStatus: (levels: GitTreeLevel[]) =>
    invoke<GitTreeStatus>("git_tree_status", { levels }),
  gitDiff: (path: string, file: string, staged: boolean) =>
    invoke<string>("git_diff", { path, file, staged }),
  /** Image files diff as bytes, not patch text. */
  gitDiffImages: (path: string, file: string, staged: boolean) =>
    invoke<GitImageDiff>("git_diff_images", { path, file, staged }),
  gitStage: (path: string, files: string[]) => invoke<void>("git_stage", { path, files }),
  gitUnstage: (path: string, files: string[]) =>
    invoke<void>("git_unstage", { path, files }),
  gitDiscard: (path: string, files: string[]) =>
    invoke<void>("git_discard", { path, files }),
  gitCommit: (path: string, message: string, expected?: GitCommitExpectation) =>
    invoke<string>("git_commit", { path, message, expected }),
  gitPush: (path: string) => invoke<void>("git_push", { path }),
  gitPull: (path: string) => invoke<void>("git_pull", { path }),
  gitBranches: (path: string) => invoke<BranchInfo[]>("git_branches", { path }),
  gitCheckout: (path: string, branch: string) =>
    invoke<void>("git_checkout", { path, branch }),
  gitCreateBranch: (path: string, name: string) =>
    invoke<void>("git_create_branch", { path, name }),
  gitInit: (path: string) => invoke<void>("git_init", { path }),
  // git worktree (子工作区)
  gitWorktreeList: (repoPath: string) =>
    invoke<WorktreeInfo[]>("git_worktree_list", { repoPath }),
  /** Starts a background worktree creation; progress arrives on
   *  "worktree://create-progress" events keyed by creationId. The invoke
   *  promise resolves when the pipeline settles (failure also arrives as a
   *  failed-stage event). */
  gitWorktreeCreate: (creationId: string, args: WorktreeCreateArgs) =>
    invoke<void>("git_worktree_create", { creationId, args }),
  gitWorktreeCreateCancel: (creationId: string) =>
    invoke<boolean>("git_worktree_create_cancel", { creationId }),
  gitWorktreeRemovalStatus: (repoPath: string, worktreePath: string) =>
    invoke<WorktreeRemovalReview>(
      "git_worktree_removal_status", { repoPath, worktreePath, allowDirectoryReview: true },
    ),
  gitWorktreeRemove: (
    repoPath: string,
    worktreePath: string,
    branch: string | null,
    deleteBranch: boolean,
    options: { reviewedRevision?: string; expectUnregistered: boolean; force: boolean; forceDeleteBranch?: boolean },
  ) =>
    invoke<WorktreeRemoveResult>("git_worktree_remove", {
      ...options,
      repoPath,
      worktreePath,
      branch,
      deleteBranch,
    }),
  gitBranchMerged: (repoPath: string, branch: string, base: string) =>
    invoke<boolean>("git_branch_merged", { repoPath, branch, base }),
  gitResolvePr: (
    repoPath: string,
    input: string,
    suggestedBranch: string,
    worktreePath: string,
  ) =>
    invoke<PrPreview>("git_resolve_pr", {
      repoPath,
      input,
      suggestedBranch,
      worktreePath,
    }),
  // open-app
  openWorkspaceIn: (path: string, options: { appName: string; args?: string[] }) =>
    invoke<void>("open_workspace_in", { path, app: options.appName, args: options.args ?? [] }),
  /** Launch a user-picked custom program with the workspace path as argument. */
  openCustomProgram: (executablePath: string, path: string) =>
    invoke<void>("open_custom_program", { executablePath, path }),
  /** OS icon for a program executable as a PNG data URL (null when none). */
  getProgramIcon: (executablePath: string) =>
    invoke<string | null>("get_program_icon", { executablePath }),
  revealInFileManager: (path: string) =>
    invoke<void>("reveal_in_file_manager", { path }),
  /** Local .html/.htm/.xhtml in the default web browser (desktop only: the
   *  remote web bridge would open it on the host, not for the remote user). */
  openInBrowser: (path: string) => invoke<void>("open_in_browser", { path }),
};
