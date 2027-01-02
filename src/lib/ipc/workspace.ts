export interface Workspace {
  id: string;
  path: string;
  name: string;
  lastOpenedAt: number | null;
  sortOrder: number | null;
  pinned?: boolean;
  /** Sidebar group id (工作区分组); null = ungrouped. */
  groupId: string | null;
  /** "worktree" = git worktree child under its parent workspace row;
   *  undefined = ordinary workspace. */
  kind?: "worktree";
  /** Parent workspace id; only set when kind="worktree". */
  parentId?: string;
  /** Opaque per-workspace metadata written by host-capability callers
   *  (e.g. { wsl: { hostId, distro } } from the wsl plugin); absent for
   *  ordinary directories. */
  meta?: Record<string, unknown>;
}

/** meta.worktree：worktree 子工作区的自描述（分支/来源 PR），由宿主在
 *  创建时写入，侧栏徽标与删除流程读取。 */
export interface WorktreeMeta {
  branch: string;
  baseRef?: string;
  /** 创建时实际检出的提交。旧记录和 PR 工作区没有此字段。 */
  baseCommit?: string;
  prNumber?: number;
  prTitle?: string;
  prUrl?: string;
}

/** Reads meta.worktree with a shape check; null for ordinary workspaces or
 *  foreign/malformed meta (plugin-owned shapes are not our business). */
export function worktreeMetaOf(workspace: Workspace): WorktreeMeta | null {
  const raw = workspace.meta?.worktree;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const branch = (raw as Record<string, unknown>).branch;
  if (typeof branch !== "string" || branch.trim() === "") return null;
  return raw as unknown as WorktreeMeta;
}

export interface WorktreeInfo {
  path: string;
  /** Registered local aliases of this checkout. Keep their original session keys. */
  registeredPaths?: string[];
  branch: string | null;
  head: string;
  isMain: boolean;
  locked: boolean;
  lockReason?: string;
  /** git 判定目录已丢失（porcelain 的 prunable 属性）。 */
  prunable: boolean;
}

export interface WorktreeCreateArgs {
  repoPath: string;
  parentWorkspaceId: string;
  branch: string;
  worktreePath: string;
  baseRef: string | null;
  prNumber: number | null;
  prTitle: string | null;
  prUrl: string | null;
  existingBranch: boolean;
}

/** git_worktree_create 的阶段事件载荷（"worktree://create-progress"）。 */
export type WorktreeCreateStage =
  | "validate"
  | "fetch"
  | "add"
  | "register"
  | "done"
  | "failed"
  | "canceled";

export type WorktreeErrorKind =
  | "not_a_repo"
  | "repo_open_failed"
  | "invalid_branch"
  | "branch_not_found"
  | "branch_exists"
  | "branch_checked_out"
  | "dir_exists"
  | "pr_not_found"
  | "fetch_failed"
  | "base_not_found"
  | "add_failed"
  | "register_failed"
  | "sparse_checkout_empty"
  | "invalid_args"
  | "unknown";

export interface WorktreeCreateProgress {
  creationId: string;
  stage: WorktreeCreateStage;
  message?: string;
  errorKind?: WorktreeErrorKind;
  error?: string;
}

export interface WorktreeBranchMerge {
  /** The upstream or parent HEAD checked by git branch -d. */
  base: string;
  merged: boolean;
}

export interface WorktreeRemoveResult {
  orphanDirectory: boolean;
  branchDeleted: boolean;
  branchConfigError?: string;
  branchKeptReason?: "checked_out_elsewhere" | "unknown";
  /** Host-only detail. The plugin bridge continues to return branchKeptReason. */
  branchKeptDetail?:
    | { kind: "checked_out_elsewhere"; path: string }
    | { kind: "unmerged"; base: string }
    | { kind: "changed" }
    | { kind: "git_error"; message: string };
}

export interface PrPreview {
  number: number;
  /** "owner/repo" on GitHub. */
  repo: string;
  /** true = gh CLI 不可用/失败，仅 PR 号可确认。 */
  degraded: boolean;
  title?: string;
  author?: string;
  additions?: number;
  deletions?: number;
  state?: string;
  branchConflict: boolean;
  dirConflict: boolean;
}

export interface DirEntry {
  name: string;
  isDir: boolean;
  size: number;
  mtimeMs: number;
  /** Git ignores this entry (`.gitignore` / info/exclude / global excludes,
   *  and `.git` itself; tracked content never is). Only set when `listDir`
   *  was asked with `gitIgnoreRoot`; absent = not ignored / not asked. */
  ignored?: boolean;
}

export interface FileContent {
  kind: "text" | "image" | "binary";
  text: string | null;
  dataUrl: string | null;
  truncated: boolean;
  encoding?: "utf-8" | "gbk" | null;
  bom?: boolean;
  decodeError?: boolean;
  lineEnding?: "lf" | "crlf" | "cr" | null;
  /** Served by a remote reader (e.g. WSL distro, features/files/remote-files):
   *  content is complete but writes are unsupported, so the editor stays
   *  read-only — distinct from `truncated`, which means partial content. */
  readOnly?: boolean;
}
/** Result of `duplicate_item` / `paste_item`: the created destination. */
export interface FileOpResult {
  path: string;
  isDir: boolean;
}

/** Result of `paste_clipboard_items`: what the OS clipboard's file list
 *  produced, plus the reason each rejected item stayed behind. */
export interface PasteClipboardResult {
  created: FileOpResult[];
  failed: string[];
}

/** Host-read OS file clipboard, including its native generation counter.
 *  The counter is null where no native file clipboard bridge exists. */
export interface ClipboardFileSnapshot {
  paths: string[];
  changeCount: number | null;
}

export interface SearchHit {
  path: string;
  line: number;
  text: string;
}

export interface SymbolQuery {
  names: string[];
  extensions: string[];
  preferred?: string;
}

export interface SymbolSource {
  rel: string;
  text: string;
}

export interface SymbolSources {
  files: SymbolSource[];
  partial: boolean;
}

/** One render-safe snippet segment (`search_messages`): `marked` spans are
 *  the query match, everything else is plain message text. */
export interface SnippetPart {
  text: string;
  marked: boolean;
}

/** One message-content search hit: the best-matching message of a session. */
export interface MessageSearchHit {
  engine: string;
  sessionId: string;
  workspacePath: string;
  workspaceName: string | null;
  title: string;
  customTitle: string | null;
  updatedAt: number | null;
  role: string;
  snippet: SnippetPart[];
}

export interface MessageSearchPage {
  hits: MessageSearchHit[];
  hasMore: boolean;
  /** Sessions still awaiting (re)indexing at query time; >0 means the
   *  hit list can grow without the query changing. */
  pending: number;
  /** Time the query itself took, microseconds — snippet build included,
   *  bookkeeping counts excluded (see history/search.rs). The palette
   *  shows it as the search-speed line. */
  elapsedUs: number;
  /** Messages in the content index the query ran against. */
  totalMessages: number;
}
/** One entry of the workspace file index (`list_file_index`). */
export interface FileIndexEntry {
  /** Workspace-relative path, "/" separators. */
  rel: string;
  isDir: boolean;
}


/** What a `/` picker entry is. Commands (`.claude/commands/*.md`) and
 *  skills (`.claude/skills/<name>/SKILL.md`) share the picker but stay
 *  distinct: the menu keys icons/badges/section grouping off this field,
 *  and per-kind merging lets a command and a skill share a name. "app" is
 *  frontend-only: injected by the picker for ccgui's own intercepted
 *  commands (/new, /compact), never emitted by the backend catalog.
 *  "cli" is a name the engine advertised in `system/init` but that has no
 *  file under the scanned roots (built-in commands, plugin commands/skills,
 *  MCP prompts); the payload carries the name only. */
export type SlashEntryKind = "command" | "skill" | "app" | "cli";

/** A `/` picker entry (`list_slash_commands`): workspace entries shadow
 *  global ones of the same name and kind. */
export interface SlashCommandEntry {
  /** Slash-less name; commands join directory segments with `:`
   *  ("aimax:plan"), skills use the SKILL.md directory name. */
  name: string;
  description?: string | null;
  argumentHint?: string | null;
  /** "workspace" (project `.claude/`) or "global" (CLI home). */
  source: string;
  kind: SlashEntryKind;
}
export interface GitFileEntry {
  path: string;
  status: string;
  additions?: number;
  deletions?: number;
  discardable?: boolean;
}

/** The selected files and branch the user reviewed before committing. */
export interface GitCommitExpectation {
  branch: string;
  files: string[];
  toStage?: string[];
  toUnstage?: string[];
  deletions?: string[];
}

export interface GitStatus {
  branch: string;
  /** Commits ahead of / behind the upstream; absent when there is none. */
  ahead?: number;
  behind?: number;
  staged: GitFileEntry[];
  unstaged: GitFileEntry[];
  untracked: GitFileEntry[];
}

/** Both sides of an image change as data URLs; a null side means the file
 *  does not exist in that revision (added / deleted). */
export interface GitImageDiff {
  old: string | null;
  new: string | null;
}

/** Compact status for a directory that is itself a Git worktree root. */
export interface RepositorySummary {
  path: string;
  branch: string;
  changed: number;
  untracked: number;
}

/** GitHub account behind a workspace's `origin` remote; non-github.com and
 *  non-git workspaces are omitted. */
export interface WorkspaceOwner {
  path: string;
  login: string;
}

/** Per-entry git state for one loaded tree level. `repository` marks an
 *  exact repo-root directory (blue name); plain folders never carry color. */
export type FileTreeColor = "modified" | "untracked" | "repository";

export interface GitTreeLevel {
  path: string;
  files: string[];
  directories: string[];
}

export interface GitTreeStatus {
  repositories: RepositorySummary[];
  fileColors: Record<string, Record<string, FileTreeColor>>;
}

export interface BranchInfo {
  name: string;
  /** Remote-tracking branch (`origin/x`): checking it out materializes (or
   *  switches to) the local branch of the same short name. */
  isRemote: boolean;
}
/** Native host and resolved shell behind a terminal PTY. Web-access clients
 * must use this rather than their browser platform when quoting input. */
export interface TerminalHostInfo {
  platform: string;
  shellPath: string;
}
