export type WorkspaceGroupAction = "newSession" | "add" | "move" | "rename" | "delete";
export type WorkspaceGroupHandler = (groupId: string, action: WorkspaceGroupAction) => void;

export type ThreadAction = "pin" | "rename" | "copyPath" | "copyClaudeResume" | "reveal" | "edit" | "exportMarkdown" | "refresh" | "archive" | "delete";

export interface AiChatThread {
  id?: string;
  label: string;
  /** CLI engine id — brand mark rendered left of the label. */
  engine?: string;
  /** Last update. Format only visible rows. Static callers can supply a label. */
  time: number | string | null;
  /** Some historical and remote sessions have no recorded creation time. */
  createdAt?: number | null;
  isSelected?: boolean;
  pinned?: boolean;
  /** A turn is streaming in this session — breathing blue dot unless retrying. */
  streaming?: boolean;
  /** Provider backoff is active; keep the running dot visible but static. */
  retrying?: boolean;
  unseen?: boolean;
  /** Pending tab: no native file exists yet, so only split/delete apply. */
  isDraft?: boolean;
}

export interface AiChatRepo {
  id?: string;
  pinned?: boolean;
  /** Workspace path — the git store's status cache is keyed by it (worktree
   *  child rows read dirty counts through this). */
  path?: string;
  label: string;
  /** Original workspace folder name when `label` is a user-set alias
   *  (surfaced as the row tooltip). */
  originalLabel?: string;
  /** Recent chats listed when the repo is expanded. */
  threads: AiChatThread[];
  /** Max threads listed before collapsing behind a "show more" row. */
  threadLimit?: number;
  /** Plugin-provided badge text (e.g. "WSL") rendered as a chip after the
   *  label; styling comes from the plugin's injected CSS. */
  labelSuffix?: string;
  /** Expanded on first render (folder-open icon + visible threads). */
  defaultOpen?: boolean;
  /** Worktree child workspaces attached under this repo, each carrying its
   *  own threads; rendered as a WORKTREES group inside the expanded area. */
  worktrees?: AiChatRepo[];
  /** Set on a repo that IS a worktree child row. */
  worktree?: AiChatWorktreeMeta;
}

/** Worktree child metadata on a repo row (set when this repo IS a worktree
 *  child): branch label + PR badge data, from workspace meta. */
export interface AiChatWorktreeMeta {
  branch: string;
  prNumber?: number;
  prTitle?: string;
}

/** A workspace group section (工作区二级分类): named groups render with a
 *  collapsible header; the single `id: null` section is ungrouped repos
 *  rendered flat, exactly as before groups existed. */
export interface AiChatRepoSection {
  id: string | null;
  name: string;
  repos: AiChatRepo[];
}
