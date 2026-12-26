// Transport picks Tauri IPC natively and the web-access WS bridge in browsers.
import { invoke, isWeb, listen } from "./transport";
import type { NativePerformanceDiagnostics } from "./performance-types";
import { withGrantRetry } from "./grant";

// Async Tauri commands can start out of call order. Preserve the caller's
// order for writes that could overwrite a newer choice and permission reads
// that must observe a pending write. Independent resources run in parallel.
const persistenceTails = new Map<string, Promise<unknown>>();

function invokePersisted<T>(
  key: string,
  command: string,
  args?: Record<string, unknown>,
): Promise<T> {
  const previous = persistenceTails.get(key) ?? Promise.resolve();
  const result = previous.then(
    () => invoke<T>(command, args),
    () => invoke<T>(command, args),
  );
  // A failed request rejects its own caller, not every later write. Remove
  // the tail once idle so session/plugin keys do not accumulate indefinitely.
  const settled = result.then(
    () => undefined,
    () => undefined,
  );
  persistenceTails.set(key, settled);
  void settled.then(() => {
    if (persistenceTails.get(key) === settled) persistenceTails.delete(key);
  });
  return result;
}

export interface PiTrustTarget {
  root: string;
  directoryId: string;
}

function desktopPermission<T = boolean>(key: string, command: string, args?: Record<string, unknown>): Promise<T> {
  if (isWeb) return Promise.reject(new Error("Execution permissions are desktop-only"));
  return invokePersisted<T>(key, command, args);
}

// ==================== Shared types (mirror Rust serde camelCase) ====================

export interface SessionMeta {
  engine: string;
  sessionId: string;
  workspacePath: string;
  filePath: string;
  fileSize: number;
  fileMtimeMs: number;
  title: string;
  preview: string;
  createdAt: number | null;
  updatedAt: number | null;
  messageCount: number;
  pinned: boolean;
  customTitle: string | null;
  /** Model this app last sent for the session ("provider/model"), absent when
   * it never sent one — see ipc.rememberSessionModel. */
  model?: string | null;
  /** Reasoning effort this app last sent for the session, absent when it never
   *  recorded one — see ipc.rememberSessionEffort. */
  effort?: string | null;
  /** No local transcript (plugin session source, e.g. a WSL distro CLI):
   *  history replay routes through load_remote_session_page instead. */
  remote?: boolean;
  /** Absolute path of the transcript inside the distro (remote rows only). */
  remotePath?: string;
  /** In-app channel this session last ran. Spawn injects that channel's env;
   * native CLI files stay official. Absent until a send remembers one. */
  provider?: string | null;
}

export type TodoStatus = "pending" | "active" | "complete" | "blocked" | "dropped";

export interface TodoItem {
  id?: string | null;
  content: string;
  status: TodoStatus;
  phase?: string | null;
  reason?: string | null;
  detail?: string | null;
}

/** One entry of a todo payload. A patch entry may leave `status` out: the
 *  update did not set one (a TaskUpdate that only renames), so the item
 *  keeps its current status. */
export type TodoPayloadItem = Omit<TodoItem, "status"> & { status?: TodoStatus };

/** Todo-list payload on todo-class tool rows: replace = full snapshot,
 * otherwise a patch matched by id, then content (status "dropped" removes). */
export interface TodosPayload {
  items: TodoPayloadItem[];
  replace: boolean;
}

/** One AskUserQuestion question as the CLI emits it (control protocol). */
export interface QuestionSpec {
  question: string;
  /** Stable protocol field key; older cards use the displayed question. */
  answerKey?: string;
  /** Omitted on legacy cards, where every question requires an answer. */
  required?: boolean;
  header: string;
  multiSelect?: boolean;
  allowOther?: boolean;
  options: { label: string; description?: string; preview?: string }[];
}

export const AGENT_STATUS_ROLE = "__agent_status__";

export interface Message {
  seq: number;
  /** On a confirmed compaction summary, the command's seq in this transcript. */
  compactCommandSeq?: number;
  role: string; // "user" | "assistant" | "tool" | "thinking" | internal tags
  text: string;
  /** Target file of a tool call (read/edit/write/...); renders as a file chip. */
  path?: string | null;
  /** Full tool-call arguments; shown in the expandable tool-call panel. */
  args?: unknown;
  /** Tool execution result/output; shown in the tool panel. */
  result?: unknown;
  /** Engine call id, shared by live events and transcript rows when available.
   *  An observer may receive only the result of an already running call. */
  toolCallId?: string;
  todos?: TodosPayload;
  ts: string | null;
  /** The send's local identity until this user row is loaded from native history. */
  liveTurnId?: string;
  usage?: unknown;
  model?: string | null;
  /** Reasoning effort level ("low" | "medium" | "high" | "xhigh" | "max" | "ultra") */
  effort?: string | null;
  /** Requested vs served model/effort recorded when the turn settled (see
   *  the response check in the tail indicator). Runtime-only: the CLI
   *  transcript does not carry it, so a reloaded session shows no badge. */
  responseCheck?: {
    requested: {
      model: string | null;
      effort: string | null;
      comparisonModel?: string | null;
    };
    served: { model: string | null; effort: string | null };
    reportsServed?: boolean;
  } | null;
  /** Turn duration in milliseconds (measured from prompt send to turn completion) */
  durationMs?: number | null;
  /** True while the row belongs to the in-flight stream and may still grow. */
  live?: boolean;
  /** Runtime-only grouping for output received without a local prompt.
   *  Retained when history loading renumbers a live row. */
  observedTurn?: number;
  /** Stable callback identity if a live question or grant moved after history was loaded. */
  actionSeq?: number;
  /** Permission-denial card state (role "grant"): the CLI denied a tool call
   * targeting `path`; pending until the user answers the card. `dir` is the
   * directory a grant would cover (grant_scope preview). `toolUseId` is the
   * denied call, which matches a denial's mid-turn and result-line copies.
   * Grant rows are ephemeral UI — they are not part of the CLI's session
   * history. */
  grant?: {
    status: "pending" | "granted" | "declined";
    dir?: string | null;
    toolUseId?: string | null;
  };
  /** AskUserQuestion card state (role "question"): the CLI parked the ask on
   * the control protocol; `pending` until the user picks or skips. `runId`
   * routes the answer to the process, `requestId` to the ask itself. These
   * rows are ephemeral UI — not part of the CLI's session history. */
  question?: {
    requestId: string;
    runId: string;
    toolUseId?: string | null;
    questions: QuestionSpec[];
    /** Approval choices presented through the regular question controls. */
    kind?: "permission";
    /** A native approval. A turn-scoped grant applies until the current turn ends. */
    permission?: { toolName: string; input?: Record<string, unknown>; scope?: "turn" };
    status: "pending" | "answered" | "dismissed" | "cancelled";
    answers?: Record<string, string | string[]>;
  };
  /** Image attachments: data URLs render directly, absolute paths load via readFile. */
  images?: string[];
}

export interface SessionPage {
  messages: Message[];
  nextBefore: number | null;
  /** Delegation metadata before this page, restored from the session file. */
  subagentHistory: Message[];
  /** Newest usage before this page, present only when no row on the page
   *  carries one (the byte budget can cut a page to a single large row). */
  latestUsage?: unknown;
}

/** Complete native source, or an editable native-record view for database CLIs. */
export interface SessionFileDocument {
  path: string;
  name: string;
  text: string;
  version: string;
}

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

export interface WorktreeRemoveResult {
  orphanDirectory: boolean;
  branchDeleted: boolean;
  branchKeptReason?: "checked_out_elsewhere" | "unknown";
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

export interface EngineInfo {
  id: string;
  available: boolean;
  /** False when the user disabled this CLI in settings — hidden from the
   * picker and history lists; running sessions are unaffected. */
  enabled: boolean;
  supportsImages: boolean;
  supportsEffort?: boolean;
  /** Whether the engine can mount the app's computer-use driver (an MCP
   *  server it accepts at launch). The composer's `/ccgui-cua` refuses on
   *  engines that answer false instead of sending a text-only turn. */
  supportsComputerUse?: boolean;
  /** Whether the engine can mount the per-bot memory tool. False means the
   *  session still gets MEMORY/USER injected, but the prompt omits the
   *  记忆使用说明 (it would instruct a tool that does not exist). */
  supportsMemory?: boolean;
  /** Permission modes the engine honors at spawn ("auto" | "manual" |
   * "plan" | "bypass"); the composer picker greys out the rest. */
  permissions: string[];
  /** 引擎能否兑现逐次调用的工具白名单（任务工作台只读节点）；
   *  不支持的引擎会被工作台阻止运行只读节点。 */
  supportsToolConstraints?: boolean;
  /** 计划审批能力；旧后端/旧记录缺省视为不可用之外的既有行为。 */
  plan?: PlanApprovalInfo;
}
/** 计划预览与人工审批能力（后端 Engine.plan_approval）：
 *  typed = 审批主干已接通；legacy = 引擎原生计划入口（不经主干）；
 *  unavailable = 显式计划请求将被受控拒绝，UI 不得提供可点的计划入口。 */
export type PlanApprovalInfo =
  | {
      kind: "typed";
      reviewKind: PlanReviewKind;
      evidence: string;
      limitations: string;
    }
  | { kind: "legacy" }
  | { kind: "unavailable"; reason: string };

/** 两种原生生命周期：native_request = 原生请求真实暂停等待回答；
 *  next_turn = 计划轮次结束后客户端仲裁，批准 = 原子创建一次执行 turn。 */
export type PlanReviewKind = "native_request" | "next_turn";

export type PlanReviewStatus =
  | "draft"
  | "awaiting_review"
  | "submitting"
  | "approved"
  | "changes_requested"
  | "deferred"
  | "cancelled"
  | "expired"
  | "superseded";

export type PlanExecutionStatus =
  | "not_started"
  | "starting"
  | "running"
  | "completed"
  | "failed"
  | "unknown";

/** 计划审批记录（审批事实源在后端；前端 localStorage 不是权威）。 */
export interface PlanReview {
  planId: string;
  engine: string;
  sessionId: string;
  workspacePath: string;
  runId: string | null;
  revision: number;
  title: string;
  /** 用户看到并复制的最终 Markdown，与原生最终正文逐字一致。 */
  content: string;
  contentHash: string;
  /** false = 草稿/来源不确定：批准按钮必须保持不可用。 */
  complete: boolean;
  reviewKind: PlanReviewKind;
  nativePlanId: string | null;
  /** 批准将沿用的执行权限快照；批准不得改变它。 */
  execPermission: string;
  status: PlanReviewStatus;
  execution: PlanExecutionStatus;
  decision?: unknown;
  decisionIntentAt: number | null;
  appliedAt: number | null;
  createdAt: number;
  updatedAt: number;
  supersededBy: number | null;
}

/** 决策只提交 planId + expectedRevision + decision + 可选反馈；
 *  原生 RPC 方法、路径与审批 token 永不离开后端。 */
export type PlanReviewDecision = "approve" | "request_changes" | "defer";

export type PlanRespondOutcome =
  | { outcome: "applied"; review: PlanReview }
  | { outcome: "conflict"; review: PlanReview };
export interface ComputerUsePermissionStatus {
  accessibility: boolean;
  screenRecording: boolean;
  /** False on platforms with no OS-level grant flow (Windows/Linux): the UI
   *  shows "no permission needed" instead of un-granted rows. */
  osPermissionsRequired: boolean;
}

/** One entry of an engine's model catalog (`--list-models` probe). */
export interface EngineModel {
  /** Selector passed to `--model` ("provider/model"). */
  id: string;
  /** Display name when the catalog carries one. */
  name?: string | null;
  /** Secondary line under the name (e.g. "Custom Opus model"). */
  description?: string | null;
  provider: string;
  /** Context window tokens when the catalog reports one. */
  contextWindow?: number | null;
}

/** An engine's model catalog plus how much trust the list deserves. */
export interface EngineCatalog {
  models: EngineModel[];
  /**
   * True when `models` is exactly what the CLI's model flag resolves
   * (config/registry/binary-derived): a stored pick outside it cannot
   * run and should reset to the leading entry. False for relay-probed
   * lists (claude), which may be partial.
   */
  authoritative: boolean;
  /**
   * True for a remote workspace (WSL distro) catalog: the local provider
   * channel and custom models are NOT runnable there, so the picker must
   * not merge them — only `models` is selectable.
   */
  remote?: boolean;
}

/** Retry cause as the host classified the CLI's own wording
 *  (src-tauri/src/engine/activity.rs `classify_retry`). */
export type RetryCategory =
  | "network"
  | "rate_limit"
  | "overloaded"
  | "server"
  | "auth"
  | "client"
  | "unknown";

export interface RunToolActivity {
  id?: string;
  name: string;
  sinceMs: number;
  detail?: string;
}

export interface RunRetryActivity {
  atMs: number;
  attempt: number;
  max: number;
  status?: number;
  category: RetryCategory;
  message: string;
}

export interface RunActivitySnapshot {
  runId: string;
  engine: string;
  pid?: number;
  startedAtMs: number;
  lastOutputAtMs?: number;
  lastEventAtMs?: number;
  lastEvent?: string;
  responseSinceMs?: number;
  responseHasOutput: boolean;
  block?: "thinking" | "text" | "tool_input" | "other";
  blockSinceMs?: number;
  tools: RunToolActivity[];
  retries: RunRetryActivity[];
  retrying: boolean;
  compactingSinceMs?: number;
  awaitingUser: boolean;
  backgroundTasks: number;
  lastWarn?: string;
  lastWarnAtMs?: number;
  nowMs: number;
}

export interface SessionReference {
  engine: string;
  sessionId: string;
  title: string;
  filePath: string;
  exported: boolean;
}

export interface TurnAnchor {
  userTextSha256: string;
  seqHint?: number;
  tailOccurrence?: number;
  sourceRevision?: string;
  rewindBefore?: { userTextSha256: string; transcriptTimestamp?: string; tailOccurrence?: number };
  transcriptTimestamp?: string;
  liveTurnId?: string;
}

export interface TurnFilesPreview {
  available: boolean;
  files: string[];
  conflicts: string[];
  incomplete: boolean;
  otherRunning: boolean;
}

export interface SendResult {
  adjustedImages?: number;
  runId: string;
  sessionId: string | null;
}

/** 会话分叉：`fork_session` 的返回。命令返回时分叉会话**已经落盘**（前缀转录本
 *  写好 + `sessions` 行登记完成），前端直接按 `targetSessionId` 打开即可。 */
export interface ForkPlan {
  sourceSessionId: string;
  sourceEngine: string;
  /** 为分支分配的新会话 id（UUIDv4）。 */
  targetSessionId: string;
  /** 分叉点是否在来源末尾（完整轮次边界）。 */
  atTip: boolean;
  /** 分支保留的源记录条数（`usize::MAX` = 保留整个文件）。 */
  keepRecords?: number;
  sourceTitle: string;
  /** 来源会话所属工作区。分支的 `sessions` 行是**按这个**写的，所以页签也必须
   *  用它打开：否则两者不一致时，分支首轮会以别的工作区为 cwd 启动，
   *  而引擎按 cwd 解析转录本，`--resume` 可能找不到分支文件。
   *  可选是为了兼容旧后端（缺省时回退到调用方工作区）。 */
  workspacePath?: string;
  /** 已降级、但分支仍算成功的项：`model` / `effort` / `provider`。
   *  缺省或空数组表示全部继承成功。后端返回的是**稳定代码**，文案由前端 i18n 拼。 */
  degraded?: string[];
}

export interface ProviderSection {
  providers: Record<string, unknown>;
  current: string | null;
  /** Provider parked when the engine was disabled via the enable switch. */
  disabledFrom?: string | null;
}
export interface CcSwitchStatus {
  installed: boolean;
  changed: boolean;
  providers: number;
  hash: string;
  modifiedMs: number;
}

export interface CcSwitchImportResult {
  added: number;
  updated: number;
  skipped: number;
  removed: number;
}
/** Result of `fetch_provider_models`: model ids plus the candidate URL that
 *  answered (a derivation of the channel's base URL). */
export interface ProviderModelList {
  models: string[];
  endpoint: string;
}

export interface WorkspaceGroup {
  id: string;
  name: string;
  sortOrder?: number | null;
  /** Legacy "clone copies" folder, preserved on import round-trips. */
  copiesFolder?: string | null;
}

export interface CliConfig {
  claude: ProviderSection;
  kimi: ProviderSection;
  grok: ProviderSection;
  codex: ProviderSection;
  pi: ProviderSection;
  omp: ProviderSection;
  dsh: ProviderSection;
  agy: ProviderSection;
  opencode: ProviderSection;
  qoder: ProviderSection;
  "qoder-cn": ProviderSection;
  minimax: ProviderSection;
  codebuddy: ProviderSection;
}

export interface AppSettings {
  theme: string;
  /** Windows 标题栏样式："native" | "mac"（仿 mac 自绘标题栏）。仅 Windows 生效，
   *  改动需重启应用；macOS 恒为系统原生红绿灯。 */
  titlebar: string;
  /** Sidebar workspace groups (工作区二级分类), ordered by sortOrder then name.
   *  The assignment lives on each workspace (`Workspace.groupId`). */
  workspaceGroups: WorkspaceGroup[];
  /** Workspace id -> sidebar display alias; absent = show the folder name. */
  workspaceAliases: Record<string, string>;
  workspaceDefaultEngines?: Record<string, string>;
  /** Ids of workspaces hidden into the sidebar's collapsible 已归档 section. */
  archivedWorkspaces: string[];
  language: string;
  claudeBin: string | null;
  kimiBin: string | null;
  grokBin: string | null;
  codexBin: string | null;
  piBin: string | null;
  ompBin: string | null;
  dshBin: string | null;
  agyBin: string | null;
  opencodeBin: string | null;
  qoderBin: string | null;
  qoderCnBin: string | null;
  minimaxBin: string | null;
  codebuddyBin: string | null;
  defaultModels: Record<string, string>;
  /** Per-engine user-added custom model ids (设置 → CLI → 自定义模型). */
  customModels: Record<string, string[]>;
  defaultEfforts: Record<string, string>;
  ompOpenaiServiceTier?: "default" | "priority" | null;
  /** Codex Fast override; null preserves ~/.codex/config.toml. */
  codexServiceTier?: "default" | "priority" | null;
  /** Codex config/session home (`CODEX_HOME`); null uses ~/.codex. */
  codexHome?: string | null;
  /** Max sessions listed per workspace in the sidebar (default 5). */
  sidebarThreadLimit: number;
  /** UI font: empty/system = bundled default, custom = uploaded fontFile,
   *  otherwise a CSS font-family list of locally available fonts. */
  fontFamily: string;
  /** Absolute path of the uploaded UI font file (设置 → 外观). */
  fontFile: string;
  /** Base UI font size in px; layout spacing stays unchanged. */
  uiFontSize: number;
  contentFontSize: number;
  codeFontSize: number;
  /** standard / medium / bold: relative to each text style. */
  uiFontWeight: string;
  /** Code font for chat, editors, diffs and terminal; same value semantics as fontFamily. */
  codeFontFamily: string;
  /** Absolute path of the uploaded code font file. */
  codeFontFile: string;
  /** Composer send gesture: "enter" (Enter sends) or "cmdEnter" (⌘/Ctrl+Enter sends). */
  composerSendShortcut: string;
  /** Keyboard shortcuts (快捷键), format "cmd+ctrl+alt+shift+key" lowercase;
   *  null = unbound. Defaults live in src/features/shortcuts/actions.ts;
   *  interruptShortcut null = platform default (mac ctrl+c, win ctrl+shift+c). */
  newSessionShortcut?: string | null;
  interruptShortcut?: string | null;
  commandPaletteShortcut?: string | null;
  sidebarSearchShortcut?: string | null;
  chatSearchShortcut?: string | null;
  closeTabShortcut?: string | null;
  toggleTerminalShortcut?: string | null;
  toggleSidebarShortcut?: string | null;
  toggleSidePanelShortcut?: string | null;
  saveFileShortcut?: string | null;
  openSettingsShortcut?: string | null;
  increaseUiScaleShortcut?: string | null;
  decreaseUiScaleShortcut?: string | null;
  resetUiScaleShortcut?: string | null;
  /** Thinking-process row behavior once its thinking settles: true/absent =
   *  auto-fold (default), false = stay expanded until the user folds it. */
  thinkingAutoCollapse?: boolean | null;
  thinkingDefaultCollapsed?: boolean | null;
  /** 始终显示回复明细 (设置 → 通用 → 行为): false/absent = reveal on hover
   *  (default), true = keep per-reply metadata visible under completed replies. */
  alwaysShowReplyDetails?: boolean | null;
  /** System notifications master switch (设置 → 通用 → 行为 → 系统通知): true/absent = enabled (default). */
  notificationsEnabled?: boolean | null;
  notificationSoundEnabled?: boolean | null;
  /** Notify when conversation turn completes: true/absent = enabled (default). */
  notifyOnCompletion?: boolean | null;
  /** Notify on interactive questions/permission/plan review: true/absent = enabled (default). */
  notifyOnQuestion?: boolean | null;
  /** Notify when conversation turn is interrupted: true/absent = enabled (default). */
  notifyOnInterrupted?: boolean | null;
  /** Notify when conversation encounters an error: true/absent = enabled (default). */
  notifyOnError?: boolean | null;
  /** Only notify when app window/session is unfocused/background: true/absent = true (default). */
  notifyWhenUnfocusedOnly?: boolean | null;
  /** 宽幕布 (设置 → 通用 → 外观): true = the chat content column fills its
   *  pane instead of the centered column (750px / 48rem by default). */
  chatWideLayout?: boolean | null;
  /** File tree entries Git ignores (设置 → 通用 → 行为): absent/false = listed
   *  and drawn faded, true = hidden from the tree. */
  fileTreeHideIgnored?: boolean | null;
  /** Beta entry points (设置 → 其他 → 内测功能): feature id -> enabled.
   *  Missing/false = the entry stays hidden (default off). */
  betaFeatures?: Record<string, boolean> | null;
  /** Terminal shell override; null/empty = auto-detect. */
  terminalShellPath: string | null;
  /** DSH host address (default "127.0.0.1"). */
  dshHost?: string | null;
  /** DSH host port (default 3080). */
  dshPort?: number | null;

  /** Auto-adopt-or-spawn the DSH host on app start (default true). */
  dshAutoStart?: boolean | null;
  /** Global network proxy switch; spawned children inherit the proxy env. */
  systemProxyEnabled: boolean;
  /** Proxy URL (http/https/socks5); null = unset. */
  systemProxyUrl: string | null;
  /** Always-on-top desktop pet switch; off by default. */
  petEnabled?: boolean;
  /** Selected pet package id. */
  petId?: string;
  /** Display scale of the desktop pet. */
  petScale?: number;
  /** Last desktop-pet position in logical desktop pixels. */
  petPosition?: { x: number; y: number } | null;
  /** Require a pairing key before the bridge serves a browser. */
  webAuthEnabled?: boolean | null;
  /** 8-character pairing key, minted when the switch is turned on. */
  webAuthKey?: string | null;
  /** Relay worker base URL (设置 → 远程访问 → 外网访问); null = unset. */
  webRelayUrl?: string | null;
  /** Shared relay key; also the phone URL's path segment. */
  webRelayKey?: string | null;
  /** 无人值守 (设置 → 远程访问 → 外网访问): dial the relay at launch and keep
   *  redialing. Off/absent = the relay switch is session-only. */
  webRelayUnattended?: boolean | null;
  /** LAN web access auto-start on app launch (设置 → 远程访问 → 内网访问: 随应用自动开启). */
  webAccessAutoStart?: boolean | null;
  /** LAN web access fixed port (null/0 = auto). */
  webAccessPort?: number | null;
  /** LAN web access fixed auth token (null = auto generate & persist). */
  webAccessToken?: string | null;
  /** 设置 → 关于 → 使用统计 (null = on). Written only by
   *  `analyticsEnabledSet`; a full-object update leaving it unset keeps it. */
  analyticsEnabled?: boolean | null;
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
/** Avatar of a bot: a generated "paper" look, an emoji glyph, or an uploaded
 *  image file name inside the bot's directory.
 *
 *  The generated look stores only what a user picks — one of nine fold
 *  silhouettes, one of sixteen expressions, and an HSL colour. The BoardUI
 *  avatar engine fills the rest of its config from its own defaults, so the
 *  stored shape stays small and survives engine upgrades. */
export interface BotAvatar {
  type: "generated" | "emoji" | "image";
  /** emoji glyph (type=emoji) or image file name inside the bot dir. */
  value?: string;
  /** Paper silhouette: slender | pocket | petal | flower | star | heart |
   *  cloud | diamond | shield. */
  foldShape?: string;
  /** Expression of the emotion wheel, e.g. neutral | happy | curious. */
  eyes?: string;
  hue?: number;
  saturation?: number;
  /** Custom lightness; presets leave it unset. */
  lightness?: number;
  /** @deprecated first-pass fields, folded into the ones above on read. */
  shape?: string;
  color?: string;
  face?: string;
}

/** Per-bot capability switches. `skills: ["*"]` means "every skill". */
export interface BotCapabilities {
  skills: string[];
  tools: string[];
  mcpServers: string[];
}

/** Where a bot's work runs. `direct` uses the app's own model config; the
 *  CLI kinds drive a subprocess and need a `cwd`. */
export interface BotRuntimeConfig {
  kind: "direct" | "claude-code" | "codex";
  model?: string | null;
  cwd?: string | null;
  extraArgs: string[];
  permissionMode: "ask" | "auto-safe" | "full";
}

/** Memory behaviour of one bot. `memoryCharLimit` bounds the bot's own
 *  MEMORY; the global USER profile has its own limit. */
export interface BotMemoryConfig {
  enabled: boolean;
  writeApproval: boolean;
  memoryCharLimit: number;
  reviewEnabled: boolean;
  reviewEveryNTurns: number;
}

/** A bot (`bot_list`): identity + SOUL + AGENTS + capabilities + runtime +
 *  memory, stored as `~/.ccgui-next/bots/<id>/{bot.json,SOUL.md,AGENTS.md}`.
 *  v1 agents (name + emoji + prompt) migrate into this shape with the prompt
 *  as `soul`. */
export interface BotConfig {
  id: string;
  /** `@`-mention handle; unique across bots. */
  slug: string;
  name: string;
  title?: string | null;
  description?: string | null;
  avatar: BotAvatar;
  /** 人格: how it talks (v1's agent prompt lands here). */
  soul: string;
  /** 工作规则: what it does and how. */
  instructions: string;
  capabilities: BotCapabilities;
  runtime: BotRuntimeConfig;
  memory: BotMemoryConfig;
  source: "custom" | "builtin";
  builtinId?: string | null;
  pinned: boolean;
  hidden: boolean;
  schemaVersion: number;
  createdAt: number;
  updatedAt: number;
}

/** 一条持久记忆（memory/mcp.rs）。`target=user` 的条目全局共用、`botId` 为空；
 *  `target=memory` 的条目属于 `botId` 这一个 Bot。 */
export interface MemoryEntry {
  id: string;
  target: "memory" | "user";
  botId: string;
  content: string;
  /** `user` = 面板手动写入；`agent` = memory 工具写入；`review` = 后台复盘写入。 */
  source: "user" | "agent" | "review";
  createdAt: number;
  updatedAt: number;
}

/** 一个账本：条目 + 注入时实际占用的字符数（把每条渲染成 `- 内容` 行）。 */
export interface MemoryLedger {
  target: "memory" | "user";
  botId: string;
  entries: MemoryEntry[];
  used: number;
  limit: number;
}

/** 一条等待用户批准的写入（memory/pending.rs，启用「写入需要审批」时出现）。
 *  `content`/`oldText` 的必填组合与记忆工具一致：add 要 content，replace 两个
 *  都要，remove 只要 oldText。 */
export interface PendingMemoryWrite {
  id: string;
  op: "add" | "replace" | "remove";
  target: "memory" | "user";
  botId: string;
  content?: string;
  oldText?: string;
  /** 暂存时锁定的条目 id（replace/remove）。 */
  targetEntryId?: string;
  /** 暂存时目标条目的原文；审批时原文已变会拒绝执行。 */
  targetSnapshot?: string;
  /** `agent`（记忆工具）| `review`（后台复盘）。 */
  origin: "agent" | "review";
  createdAt: number;
}

/** `memory_pending_approve` 的结果：落盘/删除成功后的条目信息。 */
export interface MemoryWriteOutcome {
  kind: "applied";
  /** remove 成功时为 null。 */
  entry: MemoryEntry | null;
  created: boolean;
}

/** `memory_review` 的结果（Rust `ReviewOutcome`）。 */
export interface MemoryReviewOutcome {
  status: "applied" | "staged" | "empty" | "skipped" | "failed";
  applied: number;
  staged: number;
  /** 解析跳过或执行失败的条目数。 */
  failed: number;
  /** 跳过/失败的原因（`no_channel`、`busy` 或渠道错误原文）。 */
  message?: string;
  at: number;
}

/** `memory_list` 的返回值；没有选中 Bot 时 `memory` 为 null。 */
export interface MemoryView {
  memory: MemoryLedger | null;
  user: MemoryLedger;
  /** 等待用户批准的写入（这个 Bot 的 MEMORY + 全局 USER）。 */
  pending: PendingMemoryWrite[];
}

/** 记忆写入被退回的结构化原因（Rust `MemoryError`）。`code` 本地化用，
 *  `message` 是具体细节（安全扫描说明命中什么 / 超限的用量）。 */
export interface MemoryErrorPayload {
  code:
    | "bad_target"
    | "bad_scope"
    | "bad_op"
    | "db"
    | "empty"
    | "scan"
    | "limit"
    | "no_match"
    | "ambiguous"
    | "not_found"
    | "stale";
  message: string;
  kind?: "injection" | "secret" | "invisible";
  used?: number;
  limit?: number;
}

/** Partial update for `bot_update`: absent fields stay unchanged, `""`
 *  clears an optional text field. */
export type BotPatch = Partial<
  Pick<
    BotConfig,
    | "name"
    | "slug"
    | "title"
    | "description"
    | "avatar"
    | "soul"
    | "instructions"
    | "capabilities"
    | "runtime"
    | "memory"
    | "pinned"
    | "hidden"
  >
>;

/** Payload of `bot_create`. */
export interface BotCreateInput {
  name: string;
  title?: string;
  description?: string;
  avatar?: BotAvatar;
  soul?: string;
  instructions?: string;
  slug?: string;
  source?: "custom" | "builtin";
  builtinId?: string;
}

/** Provider block of the built-in agent catalog (`list_built_in_agents`). */
export interface BuiltInAgentProviderView {
  id: string;
  displayName: string;
  sourceUrl: string;
  sourceRevision: string;
  license: string;
}

/** One division (section) of the built-in catalog. `icon` is a lucide
 *  name, `color` a hex swatch used for badges. */
export interface BuiltInAgentDivisionView {
  id: string;
  order: number;
  icon: string;
  color: string;
  label: string;
  count: number;
  enabledCount: number;
}

/** One built-in catalog agent. `icon` is an emoji (null → fallback glyph). */
export interface BuiltInAgentView {
  id: string;
  divisionId: string;
  name: string;
  description: string;
  icon: string | null;
  enabled: boolean;
}

/** The full built-in catalog view (`list_built_in_agents`). */
export interface BuiltInAgentCatalogView {
  provider: BuiltInAgentProviderView;
  divisions: BuiltInAgentDivisionView[];
  agents: BuiltInAgentView[];
}

/** Full prompt of a built-in agent (`get_built_in_agent_prompt`). */
export interface BuiltInAgentPrompt {
  id: string;
  prompt: string;
  promptHash: string;
}

/** Send-time resolution of an enabled built-in agent
 *  (`resolve_enabled_built_in_agent`); fails when the agent is disabled. */
export interface ResolvedBuiltInAgent {
  id: string;
  name: string;
  icon: string | null;
  prompt: string;
  promptHash: string;
}

/** Where a custom prompt file lives: `<root>/.ccgui/prompts/` or the
 *  app-home `~/.ccgui-next/prompts/`. */
export type PromptScope = "workspace" | "global";

/** A custom prompt (`prompts_list`): one markdown file with `---`
 *  frontmatter (`description`, `argument-hint`); `name` is the filename
 *  stem, `path` the absolute file path. */
export interface CustomPromptEntry {
  name: string;
  path: string;
  description?: string;
  argumentHint?: string;
  content: string;
  scope: PromptScope;
}

/** Prompt directories for a workspace root (`prompts_dirs`). */
export interface PromptDirs {
  workspace: string;
  global: string;
}

export interface GitFileEntry {
  path: string;
  status: string;
  additions?: number;
  deletions?: number;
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
export interface AppMetrics {
  /** Resident memory of the app process, bytes. */
  memoryBytes: number;
  /** CPU usage since the previous poll, percent of one core. */
  cpuPercent: number;
}
/** The outbound relay: the phone reaches the app through a Worker. */
export interface RelayInfo {
  /** Address to open on the phone (key already in the path). */
  url: string;
  agentUrl: string;
  connected: boolean;
  error: string | null;
}

/** Outcome of a one-click relay deploy (mirrors Rust `RelayDeployResult`). */
export interface RelayDeployResult {
  /** `https://ccgui-relay.<subdomain>.workers.dev` — a suggestion, not a lock:
   *  the URL field stays editable so a custom domain can replace it. */
  url: string;
  /** The relay key that was uploaded with the Worker. */
  key: string;
  accountId: string;
  accountName: string;
}

/** A browser that reached the LAN bridge; approved devices may use it. */
export interface WebDevice {
  id: string;
  userAgent: string;
  createdAt: number;
  lastSeenAt: number;
  approvedAt: number | null;
  /** Name the user gave it; empty falls back to the user-agent summary. */
  name: string | null;
}

export interface LanIpEntry {
  ip: string;
  label: string;
  interfaceName?: string | null;
}

export interface WebAccessInfo {
  /** Full URL including the auth token — shareable as-is or as a QR code. */
  url: string;
  port: number;
  token: string;
  lanIp: string;
  availableIps?: LanIpEntry[];
}

/** An app that connected to the MCP server (its MCP clientInfo). */
export interface McpServerClient {
  name: string;
  version: string;
  lastSeenAt: number;
}

/** 设置 → MCP 服务 (`mcp_server_status`): desktop only. */
/** A tool a plugin offers through the MCP server (`ctx.mcp.registerTool`). */
export interface McpServerPluginTool {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
}

export interface McpServerInfo {
  enabled: boolean;
  running: boolean;
  url: string;
  /** Empty until the server is first switched on. */
  token: string;
  clients: McpServerClient[];
  /** Why the launch-time start failed, if it did. */
  startError: string | null;
}

// ---- DeepSeek Harness local host ----

/** Snapshot of the DSH local host + CLI probe (`dsh_host_status`,
 *  `dsh_host_start`). Never spawns on its own; `dsh_host_start` does. */
export interface DshHostStatus {
  installed: boolean;
  version: string | null;
  host: string;
  port: number;
  origin: string;
  autoStart: boolean;
  running: boolean;
  /** "spawned" = we launched it (and will kill it); "adopted" = pre-existing
   *  listener we attached to and never kill implicitly. */
  ownership: "spawned" | "adopted" | null;
  /** Normalized describe view (provider/model from the host's
   *  agent-default-model namespace; 0.1.2 removed raw host.describe). */
  describe: {
    provider?: string | null;
    model?: string | null;
  } | null;
  /** Web UI entry carrying the persisted launch token (BrowserAuth gates
   *  the web UI like every RPC); fall back to origin when null. */
  webUrl: string | null;
  /** Probe error, set only when the host is down. */
  error: string | null;
}

/** Managed-CLI local version + npm registry latest (`cli_version_status`). */
export interface CliVersionStatus {
  engine: string;
  /** Local Codex executable selected for this probe. */
  executablePath?: string | null;
  bundled?: boolean;
  probeError?: "notFound" | "launchFailed" | "versionFailed" | null;
  installed: boolean;
  localVersion: string | null;
  latestVersion: string | null;
  updateAvailable: boolean;
  /** How install/update acts: "npm" | "native"; null = no action (grok). */
  updateKind: "npm" | "native" | null;
}
/** Confirm-dialog execution plan for a one-click install/update. */
export interface CliUpdatePlan {
  engine: string;
  action: "install" | "update";
  /** "npm" | "native" | "none". */
  kind: string;
  /** Exact argv that will execute. */
  command: string[];
  /** Copy-paste fallback for a manual run. */
  manualCommand: string;
  /** Official installer scripts run in the built-in terminal: the exact line
   *  to type there (completion marker included). Null for in-app npm runs. */
  terminalCommand: string | null;
  canRun: boolean;
  blockers: string[];
  platform: string;
}

// ==================== Typed invoke wrappers ====================
// Shared in-flight/cached app-settings promise: startup, the settings page
// and the chat store all read the same settings, so fetch once.
let settingsPromise: Promise<AppSettings> | null = null;
// Backend writes that bypass update_app_settings (pet scale / position /
// visibility) broadcast this event; drop the shared cache in every window so
// a later read-modify-write save cannot resurrect the pre-write values.
void listen("settings://changed", () => {
  settingsPromise = null;
});
// Cold-start DSH autostart finishes asynchronously after the window mounts;
// bridge the backend event onto the DOM event that useEngineModels listens to.
void listen<boolean>("dsh-host://changed", (event) => {
  if (typeof window !== "undefined") {
    window.dispatchEvent(
      new CustomEvent("ccgui:dsh-host-changed", { detail: Boolean(event.payload) }),
    );
  }
});

function fetchAppSettings(): Promise<AppSettings> {
  return (settingsPromise ??= invoke<AppSettings>("get_app_settings").catch((e) => {
    // Allow retry after a failed fetch instead of caching the rejection.
    settingsPromise = null;
    throw e;
  }));
}

// ---- pi-family (pi/omp) provider auth & custom providers (供应商认证) ----

export type PiFamilyAuthState = "configured" | "none";
export type PiFamilyKeySource = "literal" | "command" | "envRef";

export interface PiFamilyAuthProviderSnapshot {
  id: string;
  envVar: string | null;
  state: PiFamilyAuthState;
  maskedKey?: string;
  keySource?: PiFamilyKeySource;
}

export interface PiFamilyAuthListResult {
  store: { path: string; kind: "authJson" | "sqlite"; exists: boolean };
  providers: PiFamilyAuthProviderSnapshot[];
  /** Provider ids holding an active OAuth credential (raw store ids — pi
   * lands ChatGPT subscription logins under `openai-codex`). */
  oauthProviders: string[];
}

export interface PiFamilyCustomProviderSummary {
  id: string;
  name: string | null;
  baseUrl: string | null;
  api: string | null;
  modelCount: number;
  hasApiKey: boolean;
}

export interface PiFamilyModelsConfigReadResult {
  file: { path: string; format: "json" | "yaml"; exists: boolean };
  text: string | null;
  template: string;
  providers: PiFamilyCustomProviderSummary[];
  parseError: string | null;
}

// ==================== Plugins (Phase 1 runtime, plan §4.3) ====================

export interface PluginInfo {
  id: string;
  name: string;
  version: string;
  description: string;
  author: string;
  tier: "declarative" | "js";
  source: "marketplace" | "local" | "ai" | "builtin";
  enabled: boolean;
  quarantined: boolean;
  lastError: string | null;
  permissions: string[];
  /** Unix 秒（backend `plugins.json` 的 `now_secs`），不是毫秒；重装 / 更新
   *  保留首次安装时间。 */
  installedAt: number;
  minAppVersion: string | null;
  /** Artwork declared by the installed manifest: `https://` URLs render
   *  directly, repo-relative paths are read from the plugin directory through
   *  `plugin_read_artwork`. Null / empty when the plugin ships none — the UI
   *  then keeps its deterministic letter tile and renders no gallery. */
  icon: string | null;
  screenshots: string[];
}

/** 内置「插件开发」skill 的落盘结果（`creator_skill_install`）：每个引擎
 *  skills 根一条，action 说明本次到底做了什么（written = 新装/刷新，
 *  current = 已最新，conflict = 同名目录非本应用所写、刻意未动，failed = 读写失败）。 */
export type CreatorSkillAction = "written" | "current" | "conflict" | "failed";

export interface CreatorSkillTarget {
  /** 目标 skills 根（`<engine home>/skills`）。 */
  root: string;
  /** 该 skill 目录的绝对路径。 */
  path: string;
  action: CreatorSkillAction;
  error: string | null;
}

export interface CreatorSkillReport {
  /** 随包资源里 skill 的目录；null = 打包缺资源（打包 bug）。 */
  source: string | null;
  targets: CreatorSkillTarget[];
}
/** Marketplace listing row (plan §6.1): community-plugins.json merged with
 *  plugins/<id>.json — the fields the market UI renders. */
export interface MarketPlugin {
  id: string;
  repo: string;
  name: string;
  description: string;
  author: string;
  tier: "declarative" | "js";
  version: string;
  /** Index-repo stamp of the pinned release's publish time (RFC 3339 UTC);
   *  null when the index entry predates the field — the rail hides the row. */
  updatedAt: string | null;
  minAppVersion: string | null;
  sdkVersion: string | null;
  permissions: string[];
  /** Lifetime download count from the index stats bot; null when the
   *  stats file is unavailable — decorative, never gates anything. */
  downloads: number | null;
  /** Detail-page carousel: absolute https URLs, already resolved by the
   *  backend from the index's repo-relative paths. Empty when the plugin
   *  ships no screenshots. */
  screenshots: string[];
  /** Market identity tile: absolute https URL, already resolved by the
   *  backend from the index's repo-relative path. Null when the index
   *  carries no icon — the row keeps its deterministic letter tile. */
  icon: string | null;
}

/** One editorial spotlight row (featured.json), already joined to the index by
 *  the backend: ids the index does not carry are dropped there, so every row
 *  the UI receives is installable. The carousel still looks the entry up in
 *  `entries` for the version/install state it renders. */
export interface FeaturedPlugin {
  id: string;
  /** One-line pitch; null = fall back to the index description. */
  tagline: string | null;
  /** Why it is featured (editor voice); null = render no note line. */
  note: string | null;
  /** Editorial cover, absolute https URL resolved by the backend from the
   *  index's repo-relative paths. Null = the carousel falls back to the
   *  plugin's own screenshot, then its icon, then its letter tile. */
  image: string | null;
}

/** One installed marketplace plugin with a newer indexed version. */
export interface PluginUpdate {
  id: string;
  currentVersion: string;
  latestVersion: string;
}

export interface PluginWorkspaceMetadata {
  id: string;
  path: string;
  gitBranch?: string;
  gitHead?: string;
  dirty?: boolean;
}
export type PluginDocumentStorageLocationKind = "data" | "program" | "custom";

/** Raw Rust response. The context boundary drops writable and renames
 * displayPath to the SDK's path field. */
export interface PluginDocumentStorageLocationResponse {
  kind: PluginDocumentStorageLocationKind;
  displayPath: string;
  writable: boolean;
}

export interface PluginDocumentReadResponse {
  content: string;
  version: string;
}

export type PluginDocumentWriteResponse =
  | { status: "written"; version: string }
  | { status: "conflict"; currentVersion: string | null };

export type PluginDocumentRemoveResponse =
  | { status: "removed" }
  | { status: "conflict"; currentVersion: string | null };

export interface OfficialConfigFile {
  /** Absolute path — the pane label, and the write-back key. */
  path: string;
  /** Editor language mode: "json" | "toml". */
  format: string;
  /** Live file content; "" when absent (`exists` distinguishes). */
  content: string;
  exists: boolean;
}

export interface OfficialConfigDraft {
  path: string;
  content: string;
}

export interface PetSummary {
  id: string;
  displayName: string;
  description: string;
  spriteVersionNumber: number;
  builtIn: boolean;
}

export interface PetPackage extends PetSummary {
  spritesheetPath: string;
  spritesheetDataUrl: string;
  frameCounts?: number[];
}

/** Native host and resolved shell behind a terminal PTY. Web-access clients
 * must use this rather than their browser platform when quoting input. */
export interface TerminalHostInfo {
  platform: string;
  shellPath: string;
}

export const ipc = {
  // config
  getCliConfig: () => invoke<CliConfig>("get_cli_config"),
  upsertProvider: (engine: string, id: string, json: unknown) =>
    invoke<void>("upsert_provider", { engine, id, json }),
  deleteProvider: (engine: string, id: string) =>
    invoke<void>("delete_provider", { engine, id }),
  setCurrentProvider: (engine: string, id: string) =>
    invoke<void>("set_current_provider", { engine, id }),
  /** Native config files of this engine (官方配置 editor). Empty for
   *  engines whose official state lives in auth stores. */
  providerFilePaths: (engine: string) =>
    invoke<string[]>("provider_file_paths", { engine }),
  /** Editable files of the engine's 官方配置 (pane order); empty for
   *  pi/omp/dsh, whose official state lives in auth stores. */
  officialConfigRead: (engine: string) =>
    invoke<OfficialConfigFile[]>("official_config_read", { engine }),
  /** Gated backend-side on 官方配置 being the active configuration. */
  officialConfigWrite: (engine: string, files: OfficialConfigDraft[]) =>
    invoke<void>("official_config_write", { engine, files }),
  reorderProviders: (engine: string, ids: string[]) =>
    invoke<void>("reorder_providers", { engine, ids }),
  setEngineEnabled: (engine: string, enabled: boolean) =>
    invoke<void>("set_engine_enabled", { engine, enabled }),
  // pi/omp provider auth (auth.json for pi, agent.db auth_credentials for omp)
  piFamilyAuthList: (engine: string) =>
    invoke<PiFamilyAuthListResult>("pi_family_auth_list", { engine }),
  piFamilyAuthSetApiKey: (engine: string, providerId: string, key: string) =>
    invoke<void>("pi_family_auth_set_api_key", { engine, providerId, key }),
  piFamilyAuthDeleteCredential: (engine: string, providerId: string) =>
    invoke<void>("pi_family_auth_delete_credential", { engine, providerId }),
  // pi/omp custom providers (models.json for pi, models.yml for omp)
  piFamilyModelsConfigRead: (engine: string) =>
    invoke<PiFamilyModelsConfigReadResult>("pi_family_models_config_read", { engine }),
  piFamilyModelsConfigWrite: (engine: string, text: string) =>
    invoke<void>("pi_family_models_config_write", { engine, text }),
  // cc-switch interop
  checkCcSwitch: () => invoke<CcSwitchStatus>("check_cc_switch"),
  dismissCcSwitch: (hash: string) => invoke<void>("dismiss_cc_switch", { hash }),
  importCcSwitch: (engine: string) =>
    invoke<CcSwitchImportResult>("import_cc_switch", { engine }),
  importCcSwitchFromPath: (path: string, engine: string) =>
    invoke<CcSwitchImportResult>("import_cc_switch_from_path", { path, engine }),
  /** 拉取模型: probe the channel's /v1/models endpoint for its model list. */
  fetchProviderModels: (baseUrl: string, apiKey: string) =>
    invoke<ProviderModelList>("fetch_provider_models", { baseUrl, apiKey }),
  // Local execution permissions are independent of the AppSettings cache.
  getPiWorkspaceTrust: (workspaceId: string, workspacePath: string) =>
    desktopPermission(`pi-trust:${workspaceId}`, "get_pi_workspace_trust", { workspaceId, workspacePath }),
  preparePiWorkspaceTrust: (workspaceId: string, workspacePath: string) =>
    desktopPermission<PiTrustTarget>(`pi-trust:${workspaceId}`, "prepare_pi_workspace_trust", { workspaceId, workspacePath }),
  setPiWorkspaceTrust: (workspaceId: string, workspacePath: string, trusted: boolean, expected?: PiTrustTarget) =>
    desktopPermission(`pi-trust:${workspaceId}`, "set_pi_workspace_trust", { workspaceId, workspacePath, trusted, expected }),
  getOmpWorkspaceExtensions: () =>
    desktopPermission("omp-extensions", "get_omp_workspace_extensions"),
  setOmpWorkspaceExtensions: (enabled: boolean) =>
    desktopPermission("omp-extensions", "set_omp_workspace_extensions", { enabled }),
  // settings
  getAppSettings: fetchAppSettings,
  /** De-cached read: settings the backend changed on its own (the pairing key
   *  rotates after a pairing and on a timer) never pass through a write here,
   *  so the cached copy would keep showing the retired code. */
  refreshAppSettings: () => {
    settingsPromise = null;
    return fetchAppSettings();
  },
  setWorkspaceDefaultEngine: async (workspaceId: string, engine: string) => {
    const engines = await invoke<Record<string, string>>("set_workspace_default_engine", { workspaceId, engine });
    settingsPromise = null;
    return engines;
  },
  updateAppSettings: async (settings: AppSettings) => {
    await invoke<void>("update_app_settings", { settings });
    // Drop the cache instead of caching `settings`: the backend adjusts what
    // it stores (it mints the pairing key, drops rejected bin paths), and a
    // write must never seed the shared copy with something the backend did
    // not answer — one bad value here blanks every settings page.
    settingsPromise = null;
  },
  listPets: () => invoke<PetSummary[]>("pet_list"),
  /** Raw bytes of an uploaded font file, base64-encoded (设置 → 外观): the
   *  webview cannot read the native dialog's file itself. */
  readFontFile: (path: string) => invoke<string>("read_font_file", { path }),
  importPet: (path: string) => invoke<PetSummary>("pet_import", { path }),
  removePet: (id: string) => invoke<void>("pet_remove", { id }),
  getPetPackage: (id: string) => invoke<PetPackage>("pet_get_package", { id }),
  setPetVisible: (visible: boolean) => invoke<void>("pet_set_visible", { visible }),
  setPetScale: async (scale: number) => {
    const applied = await invoke<number>("pet_set_scale", { scale });
    // pet_set_scale persists the value outside update_app_settings; invalidate
    // the shared read cache so reopening Settings cannot show the old scale.
    settingsPromise = null;
    return applied;
  },
  setPetState: (state: {
    sessionKey: string | null;
    sessionName: string | null;
    status: string;
    lookDirection: number;
    activity: "idle" | "thinking" | "tool" | "command" | "waiting" | "failed" | "completed";
    changedAt: number;
  }) =>
    invoke<void>("pet_set_state", { next: state }),
  savePetPosition: async (position: { x: number; y: number }) => {
    await invoke<void>("pet_save_position", { position });
    // pet_save_position persists outside update_app_settings (same bypass as
    // setPetScale above); invalidate this window's shared read cache too.
    settingsPromise = null;
  },
  /** "system" clears the native override so the window follows the OS. */
  setWindowTheme: (theme: "system" | "light" | "dark") =>
    invoke<void>("set_window_theme", { theme }),
  /** 立即重启应用（标题栏样式等需重启生效的设置项用）。 */
  restartApp: () => invoke<void>("restart_app"),
  // engine
  sendMessage: (args: {
    /** Route events before the send invocation resolves (older callers may omit). */
    runId?: string;
    engine: string;
    workspacePath: string;
    sessionId: string | null;
    prompt: string;
    promptContributions: Array<{
      id: string;
      content: string;
      placement: "system-tail" | "request-tail";
      visibility: "internal";
      persistence: "turn" | "session";
    }>;
    /** ccgui 自己拦下来的 `/compact`（底部按钮或内置 app 命令）：OMP 改走
     *  原生 compact RPC 命令。用户自定义的同名目录命令不会带这个标记，
     *  仍然作为普通提示词发给 CLI。 */
    nativeCompact?: boolean;
    imagePaths: string[] | null;
    model: string | null;
    effort: string | null;
    permission: string | null;
    providerId: string | null;
    /** 电脑操控: hand the agent the app's screenshot/input driver for this
     *  turn (see features/chat/computer-use.ts). */
    computerUse?: boolean;
    /** 记忆：把 memory MCP 工具挂给本次会话并绑定到这个 Bot（仅当这个 Bot
     *  开启了记忆、引擎支持挂载时传）。 */
    memoryBot?: string | null;
  }) => invoke<SendResult>("send_message", args),
  /** 预热常驻 OMP ACP 守护进程（若带 sessionId 则同步预加载会话，不产生用户回合）。 */
  prewarmOmpSession: (args: {
    workspacePath: string;
    sessionId: string | null;
    model: string | null;
    effort: string | null;
    permission: string | null;
    providerId: string | null;
    memoryBot: string | null;
  }) => invoke<void>("prewarm_omp_session", args),
  /** 关闭常驻 OMP ACP 守护进程中的空闲会话句柄（释放内存，不影响守护进程与其他会话）。 */
  closeOmpSession: (sessionId: string) =>
    invoke<void>("close_omp_session", { sessionId }),
  closeIdleCodeBuddy: (sessionId: string) =>
    invoke<void>("close_idle_codebuddy", { sessionId }),
  interruptSession: (sessionId: string) =>
    invoke<boolean>("interrupt_session", { sessionId }),
  /** Which of these run ids the host still runs: the orphan sweep asks
   *  before settling a run that has gone silent. */
  liveRuns: (runIds: string[]) => invoke<string[]>("live_runs", { runIds }),
  /** Live activity facts for these runs (run-status panel; polled only while
   *  the panel is open). Runs the host no longer tracks are absent. */
  runActivity: (runIds: string[]) =>
    invoke<RunActivitySnapshot[]>("run_activity", { runIds }),
  // 电脑操控 (computer use)
  /** macOS TCC probe. `osPermissionsRequired` is false on Windows/Linux,
   *  where the driver needs no OS grant. */
  computerUsePermissionStatus: () =>
    invoke<ComputerUsePermissionStatus>("computer_use_permission_status"),
  /** Deep-link the matching System Settings pane (macOS). */
  computerUseOpenPermissionSettings: (kind: "accessibility" | "screenRecording") =>
    invoke<void>("computer_use_open_permission_settings", { kind }),
  /** Arm/disarm the global Esc-to-stop while a computer-use run is active. */
  computerUseSetActive: (active: boolean) =>
    invoke<void>("computer_use_set_active", { active }),
  /** 任务工作台 agent 节点：原生桥（事件走 mission-agent://event）。 */
  missionAgentStart: (args: {
    /** 前端预生成的 runId（mission- 前缀）；先注册监听再 invoke。 */
    runId: string;
    engine: string;
    workspacePath: string;
    sessionId: string | null;
    prompt: string;
    model: string | null;
    effort: string | null;
    providerId: string | null;
    /** 只读白名单；null = 不加约束（普通 agent 节点）。 */
    allowedTools: string[] | null;
  }) => invoke<SendResult>("mission_agent_start", args),
  missionAgentInterrupt: (runId: string) =>
    invoke<boolean>("mission_agent_interrupt", { runId }),
  /** 插件介绍翻译：零工具纯文本轮次，跑在应用目录下的空沙盒里（后端
   *  translate.rs）。事件走 mission-agent://event，按 runId 路由。 */
  translateTextStart: (args: {
    /** 前端预生成的 runId（translate- 前缀）；先注册监听再 invoke。 */
    runId: string;
    engine: string;
    prompt: string;
    model: string | null;
    effort: string | null;
    providerId: string | null;
  }) => invoke<SendResult>("translate_text_start", args),
  translateTextInterrupt: (runId: string) =>
    invoke<boolean>("translate_text_interrupt", { runId }),
  listEngines: () => invoke<EngineInfo[]>("list_engines"),
  /** Record a complete internal frame already accepted by its live capture
   * validator, so history reload can hide only that exact frame.
   * `workspacePath` is the only key a workspace removal can reclaim the
   * identity by: a remote session never gets a `sessions` row to join through. */
  recordAcceptedInternalFrame: (
    engine: string,
    sessionId: string,
    frame: string,
    workspacePath: string,
  ) =>
    invoke<void>("record_accepted_internal_frame", {
      engine,
      sessionId,
      frame,
      workspacePath,
    }),
  recordAcceptedInternalFrames: (
    engine: string,
    sessionId: string,
    frames: string[],
    workspacePath: string,
  ) =>
    invoke<void>("record_accepted_internal_frames", {
      engine,
      sessionId,
      frames,
      workspacePath,
    }),
  /** Persist a clipboard image to app home; returns its absolute path so it
   * can flow through the same path-based image pipeline as picked files. */
  savePastedImage: (dataBase64: string, extension: string) =>
    invoke<string>("save_pasted_image", { dataBase64, extension }),
  /** Copy explicitly user-picked files into the app sandbox and return the
   * new paths (same order). Picked paths live outside the sandbox, so the
   * engines' path-based image pipeline cannot read them in place. */
  importAttachments: (paths: string[]) => invoke<string[]>("import_attachments", { paths }),
  /** Host-read OS clipboard snapshot (Finder / Explorer file copies expose
   *  no path to the webview). Rejects on a real read failure; the web bridge
   *  has no OS pasteboard and returns an empty snapshot with no generation. */
  clipboardFileSnapshot: () => invoke<ClipboardFileSnapshot>("clipboard_file_snapshot"),
  /** The OS clipboard generation alone. Unlike a snapshot it never opens the
   *  clipboard, so it answers while another program holds it; null where no
   *  native generation exists (Linux, the web bridge). */
  clipboardChangeCount: () => invoke<number | null>("clipboard_change_count"),
  /** Replace the OS clipboard with a file list, so Finder / Explorer paste
   *  the actual items. Rejects when the host cannot write; the in-app tree
   *  clipboard still carries the item (Linux has no native bridge). */
  setClipboardFilePaths: (paths: string[]) =>
    invoke<void>("clipboard_set_file_paths", { paths }),
  listEngineModels: (engine: string, workspace?: string, force?: boolean) =>
    withGrantRetry(() =>
      invoke<EngineCatalog>("list_engine_models", {
        engine,
        workspace: workspace ?? null,
        ...(force ? { force: true } : {}),
      }),
    ),
  // history
  listSessions: () => invoke<SessionMeta[]>("list_sessions"),
  listArchivedSessions: () => invoke<SessionMeta[]>("list_archived_sessions"),
  archiveSession: (session: SessionMeta) =>
    invoke<void>("archive_session", { session }),
  restoreSession: (engine: string, sessionId: string) =>
    invoke<void>("restore_session", { engine, sessionId }),
  readSessionFile: (engine: string, sessionId: string, workspacePath?: string, remotePath?: string) =>
    invoke<SessionFileDocument>("read_session_file", { engine, sessionId, workspacePath, remotePath }),
  writeSessionFile: (engine: string, sessionId: string, content: string, expectedVersion: string, workspacePath?: string, remotePath?: string) =>
    invoke<SessionFileDocument>("write_session_file", { engine, sessionId, content, expectedVersion, workspacePath, remotePath }),
  openSessionFileInDefaultEditor: (engine: string, sessionId: string) =>
    invoke<void>("open_session_file_in_default_editor", { engine, sessionId }),
  loadSessionPage: (
    engine: string,
    sessionId: string,
    limit?: number,
    beforeSeq?: number | null,
    forceReload?: boolean,
  ) => invoke<SessionPage>("load_session_page", { engine, sessionId, limit, beforeSeq, forceReload }),
  /** History pages carry `ccgui-image:<sha>.<ext>` references instead of
   *  base64. `full` returns the original for the lightbox; otherwise a
   *  bounded thumbnail is generated once and cached by the backend. */
  resolveSessionReference: (
    engine: string,
    sessionId: string,
    workspacePath: string,
    title?: string,
    liveMessages?: Pick<Message, "role" | "text">[],
  ) => invoke<SessionReference>("resolve_session_reference", { engine, sessionId, workspacePath, title, liveMessages }),
  /** History pages carry `ccgui-image:<sha>.<ext>` references instead of
   *  base64. `full` returns the original for the lightbox; otherwise a
   *  bounded thumbnail is generated once and cached by the backend. */
  loadSessionImage: (reference: string, full?: boolean) =>
    invoke<string>("load_session_image", { reference, full }),
  /** Full-text search over message bodies (⌘L palette). FTS5 trigram when
   *  every token is ≥3 chars, exact AND-substring LIKE otherwise. */
  searchMessages: (
    query: string,
    limit?: number,
    offset?: number,
  ) =>
    invoke<MessageSearchPage>("search_messages", { query, limit, offset }),
  /** Remote (WSL distro) transcript: host fetches the jsonl over the ssh
   *  channel, caches it locally, and parses with the same engine reader. */
  loadRemoteSessionPage: (
    workspacePath: string,
    engine: string,
    sessionId: string,
    remotePath: string,
    limit?: number,
    beforeSeq?: number | null,
    forceReload?: boolean,
  ) =>
    invoke<SessionPage>("load_remote_session_page", {
      workspacePath,
      engine,
      sessionId,
      remotePath,
      limit,
      beforeSeq,
      forceReload,
    }),
  deleteSession: (engine: string, sessionId: string) =>
    invoke<void>("delete_session", { engine, sessionId }),
  /** Remote (plugin-fed, e.g. WSL distro) session delete: no local db row
   *  exists, so the host rm's the validated remotePath over the same remote
   *  channel loadRemoteSessionPage reads through. The native id travels with
   *  it because no local row can recover it, and the accepted-frame
   *  identities recorded for this session are reclaimed with the transcript. */
  deleteRemoteSession: (
    workspacePath: string,
    engine: string,
    sessionId: string,
    remotePath: string,
  ) =>
    invoke<void>("delete_remote_session", { workspacePath, engine, sessionId, remotePath }),
  pinSession: (engine: string, sessionId: string, pinned: boolean) =>
    invoke<void>("pin_session", { engine, sessionId, pinned }),
  renameSession: (engine: string, sessionId: string, title: string) =>
    invoke<void>("rename_session", { engine, sessionId, title }),
  /** 会话分叉：**点击即落盘**——后端在这一步就把裁剪后的前缀写成分支转录本并
   *  登记 `sessions` 行，返回的 `ForkPlan` 带着新会话 id（见 `engine/fork/mod.rs` 与
   *  `docs/design/session-fork-conversation.zh-CN.md` §2.3）。
   *  分支之后的每条消息都只是**普通续接**，发送路径上没有分叉字段。
   *  `anchor` 省略即 tip 分叉（完整轮次末尾）。 */
  forkSession: (
    engine: string,
    sessionId: string,
    anchor?: { userTextSha256: string; seqHint?: number; tailOccurrence?: number; sourceRevision?: string } | null,
    forRevert?: boolean,
  ) =>
    invoke<ForkPlan>("fork_session", {
      engine,
      sessionId,
      at: anchor ?? null,
      forRevert,
    }),
  previewRewindFork: (engine: string, sessionId: string, at: TurnAnchor) =>
    invoke<string>("preview_rewind_fork", { engine, sessionId, at }),
  previewTurnFiles: (engine: string, sessionId: string, workspacePath: string, anchor: TurnAnchor) =>
    invoke<TurnFilesPreview>("preview_turn_files", { engine, sessionId, workspacePath, anchor }),
  restoreTurnFiles: (
    engine: string,
    sessionId: string,
    workspacePath: string,
    anchor: TurnAnchor,
    approvedPaths: string[],
  ) =>
    invoke<{ reverted: string[]; conflicts: string[] }>("restore_turn_files", {
      engine, sessionId, workspacePath, anchor, approvedPaths,
    }),
  /** Remember the model id this session ran ("provider/model", as the picker
   * spells it) — the engine's own transcript keeps only the bare name, so
   * this is what survives a restart or another client. */
  rememberSessionModel: (engine: string, sessionId: string, model: string) =>
    invoke<void>("remember_session_model", { engine, sessionId, model }),
  /** Remember the reasoning level a session ran, so reopening it — here, in
   *  another window, or on the phone — keeps that level. */
  rememberSessionEffort: (engine: string, sessionId: string, effort: string) =>
    invokePersisted<void>(`session-effort:${engine}\0${sessionId}`, "remember_session_effort", {
      engine,
      sessionId,
      effort,
    }),
  /** Remember the in-app channel a session ran, so reopening it keeps that
   *  channel without rewriting the CLI's own config file. */
  rememberSessionProvider: (engine: string, sessionId: string, providerId: string) =>
    invoke<void>("remember_session_provider", { engine, sessionId, providerId }),
  rescanSessions: () => invoke<void>("rescan_sessions"),
  listWorkspaces: () => invoke<Workspace[]>("list_workspaces"),
  addWorkspace: (path: string, meta?: Record<string, unknown>) =>
    invoke<Workspace>("add_workspace", { path, meta: meta ?? null }),
  /** Register a git worktree as a child workspace of `parentId`. The Rust
   *  side validates the parent row exists. */
  addWorktreeWorkspace: (path: string, parentId: string, meta?: Record<string, unknown>) =>
    invoke<Workspace>("add_workspace", {
      path,
      meta: meta ?? null,
      kind: "worktree",
      parentId,
    }),
  /** Plugin-scoped workspace registration: the Rust side re-checks the
   *  plugin's manifest grants (host:workspace; meta.wsl additionally needs
   *  host:workspace:remote) — the server-side counterpart of the JS gate in
   *  plugins/runtime/context.ts. pluginId is injected by the host bridge. */
  pluginAddWorkspace: (pluginId: string, path: string, meta?: Record<string, unknown>) =>
    invoke<Workspace>("plugin_add_workspace", { pluginId, path, meta: meta ?? null }),
  reorderWorkspaces: (ids: string[]) => invoke<void>("reorder_workspaces", { ids }),
  setWorkspacePinned: (id: string, pinned: boolean) => invoke<void>("set_workspace_pinned", { id, pinned }),
  removeWorkspace: (id: string) => invoke<void>("remove_workspace", { id }),
  setWorkspaceGroup: (id: string, groupId: string | null) =>
    invoke<void>("set_workspace_group", { id, groupId }),
  // terminal
  terminalHostInfo: () => invoke<TerminalHostInfo>("terminal_host_info"),
  /** Idempotent: re-opening a live session id is a no-op on the backend. */
  terminalOpen: (args: { id: string; cwd: string; cols: number; rows: number }) =>
    invoke<void>("terminal_open", args),
  terminalWrite: (id: string, data: string) =>
    invoke<void>("terminal_write", { id, data }),
  terminalResize: (id: string, cols: number, rows: number) =>
    invoke<void>("terminal_resize", { id, cols, rows }),
  /** No-op when the session is already gone. */
  terminalClose: (id: string) => invoke<void>("terminal_close", { id }),
  // files — every command goes through withGrantRetry so an outside-roots
  // rejection becomes a one-click grant prompt + retry (see lib/grant.ts).
  /** `gitIgnoreRoot` (the file tree's root) opts into per-entry `ignored`
   *  flags; callers that only need names leave it out and skip the Git work. */
  listDir: (path: string, opts?: { gitIgnoreRoot?: string }) =>
    withGrantRetry(() =>
      invoke<DirEntry[]>("list_dir", { path, gitIgnoreRoot: opts?.gitIgnoreRoot }),
    ),
  readFile: (path: string, encoding?: "utf-8" | "gbk") =>
    withGrantRetry(() => invoke<FileContent>("read_file", { path, encoding: encoding ?? null })),
  writeFile: (
    path: string,
    content: string,
    encoding?: "utf-8" | "gbk",
    bom?: boolean,
    lineEnding?: "lf" | "crlf" | "cr",
  ) =>
    withGrantRetry(() => invoke<void>("write_file", {
      path,
      content,
      encoding: encoding ?? null,
      bom: bom ?? false,
      lineEnding: lineEnding ?? null,
    })),
  createDir: (path: string) => withGrantRetry(() => invoke<void>("create_dir", { path })),
  /** Fails when the file already exists (unlike write_file, which overwrites). */
  createFile: (path: string) => withGrantRetry(() => invoke<void>("create_file", { path })),
  renameItem: (from: string, to: string) =>
    withGrantRetry(() => invoke<void>("rename_item", { from, to })),
  trashItem: (path: string) => withGrantRetry(() => invoke<void>("trash_item", { path })),
  duplicateItem: (path: string) =>
    withGrantRetry(() => invoke<FileOpResult>("duplicate_item", { path })),
  pasteItem: (source: string, targetDir: string) =>
    withGrantRetry(() => invoke<FileOpResult>("paste_item", { source, targetDir })),
  /** Copy whatever file list the OS clipboard holds into `targetDir`. The
   *  host reads the clipboard itself — source paths never come over IPC —
   *  and the web bridge answers with an empty list. */
  pasteClipboardItems: (targetDir: string) =>
    withGrantRetry(() =>
      invoke<PasteClipboardResult>("paste_clipboard_items", { targetDir }),
    ),
  searchText: (path: string, query: string) =>
    withGrantRetry(() => invoke<SearchHit[]>("search_text", { path, query })),
  /** Whole-tree file index for the composer @-mention picker (relative
   * paths; backend caps at 20k entries). */
  listFileIndex: (path: string, includeIgnored = false) =>
    withGrantRetry(() =>
      invoke<FileIndexEntry[]>("list_file_index", { path, includeIgnored }),
    ),
  /** Catalog for the composer `/` picker (workspace `.claude/commands` +
   *  `.claude/skills`, plus the global skill roots of the CLIs the app
   *  drives — Claude home, `$CODEX_HOME/skills` incl. `.system`,
   *  `~/.agents/skills`, Codex plugin cache). Commands and skills are
   *  distinguished by `entry.kind`. */
  listSlashCommands: (path: string) =>
    withGrantRetry(() => invoke<SlashCommandEntry[]>("list_slash_commands", { path })),
  // bots — one directory per bot under ~/.ccgui-next/bots (app home, so no
  // grant flow); picked via the composer `#` menu, managed in settings.
  // bot_update takes a patch; absent fields stay unchanged.
  listBots: () => invoke<BotConfig[]>("bot_list"),
  createBot: (input: BotCreateInput) => invoke<BotConfig>("bot_create", { input }),
  updateBot: (id: string, patch: BotPatch) =>
    invoke<BotConfig | null>("bot_update", { id, patch }),
  deleteBot: (id: string) => invoke<boolean>("bot_delete", { id }),
  duplicateBot: (id: string) => invoke<BotConfig | null>("bot_duplicate", { id }),
  // 记忆（memory/mcp.rs）：两个账本、写入前扫描 + 容量闸。写入失败时 reject
  // 的值是 MemoryErrorPayload（对象，或 JSON 字符串）——用 memoryErrorMessage
  // 转成用户可读文案。
  memoryList: (botId: string | null) => invoke<MemoryView>("memory_list", { botId }),
  memoryAdd: (args: { botId: string | null; target: "memory" | "user"; content: string }) =>
    invoke<MemoryEntry>("memory_add", args),
  memoryUpdate: (id: string, content: string) =>
    invoke<MemoryEntry>("memory_update", { id, content }),
  memoryRemove: (id: string) => invoke<void>("memory_remove", { id }),
  memoryClear: (args: { botId: string | null; target: "memory" | "user" }) =>
    invoke<number>("memory_clear", args),
  memoryPendingApprove: (id: string) =>
    invoke<MemoryWriteOutcome>("memory_pending_approve", { id }),
  memoryPendingReject: (id: string) =>
    invoke<PendingMemoryWrite>("memory_pending_reject", { id }),
  /** 后台复盘：用该引擎已配置的 API 渠道整理一段对话。失败原因收在返回值里
   *  （status=skipped/failed），不抛异常。 */
  memoryReview: (args: {
    botId: string;
    engine: string;
    providerId?: string | null;
    model?: string | null;
    transcript: string;
  }) => invoke<MemoryReviewOutcome>("memory_review", args),
  // built-in agent catalog — bundled read-only personas (resources/
  // agent-catalogs); enabled ids live in app settings. The composer `#`
  // menu merges enabled ones; sendPrompt resolves the current prompt via
  // resolveEnabledBuiltInAgent at send time.
  listBuiltInAgents: (locale: string) =>
    invoke<BuiltInAgentCatalogView>("list_built_in_agents", { locale }),
  setBuiltInAgentEnabled: (agentId: string, enabled: boolean) =>
    invoke<null>("set_built_in_agent_enabled", { agentId, enabled }),
  setBuiltInAgentDivisionEnabled: (divisionId: string, enabled: boolean) =>
    invoke<null>("set_built_in_agent_division_enabled", { divisionId, enabled }),
  getBuiltInAgentPrompt: (agentId: string) =>
    invoke<BuiltInAgentPrompt>("get_built_in_agent_prompt", { agentId }),
  resolveEnabledBuiltInAgent: (agentId: string) =>
    invoke<ResolvedBuiltInAgent>("resolve_enabled_built_in_agent", { agentId }),
  // custom prompts — markdown + frontmatter files under
  // <root>/.ccgui/prompts (workspace scope) or ~/.ccgui-next/prompts
  // (global scope); picked via the composer `!` menu, managed in settings.
  listPrompts: (path: string) =>
    withGrantRetry(() => invoke<CustomPromptEntry[]>("prompts_list", { path })),
  createPrompt: (
    path: string,
    scope: PromptScope,
    input: { name: string; description?: string; argumentHint?: string; content: string },
  ) =>
    withGrantRetry(() =>
      invoke<CustomPromptEntry>("prompts_create", { path, scope, ...input }),
    ),
  /** Partial update keyed by the entry's current file path. */
  updatePrompt: (
    path: string,
    promptPath: string,
    updates: { name?: string; description?: string; argumentHint?: string; content?: string },
  ) =>
    withGrantRetry(() =>
      invoke<CustomPromptEntry>("prompts_update", { path, promptPath, updates }),
    ),
  deletePrompt: (path: string, promptPath: string) =>
    withGrantRetry(() => invoke<boolean>("prompts_delete", { path, promptPath })),
  /** Move a prompt file between the workspace and global directories. */
  movePrompt: (path: string, promptPath: string, scope: PromptScope) =>
    withGrantRetry(() =>
      invoke<CustomPromptEntry>("prompts_move", { path, promptPath, scope }),
    ),
  /** Absolute prompts directories for a workspace root (settings display). */
  promptsDirs: (path: string) => invoke<PromptDirs>("prompts_dirs", { path }),
  // granted directories (desktop-only commands; the settings list hides on web)
  listGrantedRoots: () => invoke<string[]>("list_granted_roots"),
  /** Directory a grant for `path` would cover (path itself when a dir, else
   * its parent) — the grant card shows this before the user approves. */
  grantScope: (path: string) => invoke<string>("grant_scope", { path }),
  /** Persist a user-approved directory grant; subsequent claude launches
   * receive it as --add-dir. */
  grantRoot: (path: string) => invoke<void>("grant_root", { path }),
  /** Answer a pending AskUserQuestion card (claude control protocol).
   * `answers` maps each question's text to the chosen label(s); null = the
   * user skipped the question. Routed by run id (falls back to session id). */
  answerQuestion: (
    sessionId: string,
    requestId: string,
    answers: Record<string, string | string[]> | null,
  ) => invoke<void>("answer_question", { sessionId, requestId, answers }),
  /** 提交计划审批决策（approve / request_changes / defer）。重复提交同一
   *  revision 返回 conflict 与当前状态，不会重复执行。 */
  respondPlanReview: (
    planId: string,
    expectedRevision: number,
    decision: PlanReviewDecision,
    feedback?: string,
  ) =>
    invoke<PlanRespondOutcome>("respond_plan_review", {
      planId,
      expectedRevision,
      decision,
      feedback: feedback ?? null,
    }),
  /** 启动时恢复仍在等待用户处理的计划。 */
  listPendingPlanReviews: () => invoke<PlanReview[]>("list_pending_plan_reviews"),
  /** 会话的计划审批历史（重启后历史页加载；按 planId/revision 去重）。 */
  listPlanReviews: (engine: string, sessionId: string) =>
    invoke<PlanReview[]>("list_plan_reviews", { engine, sessionId }),
  revokeGrantedRoot: (path: string) => invoke<void>("revoke_granted_root", { path }),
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
  gitCommit: (path: string, message: string) =>
    invoke<string>("git_commit", { path, message }),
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
  gitWorktreeRemove: (
    repoPath: string,
    worktreePath: string,
    branch: string | null,
    deleteBranch: boolean,
  ) =>
    invoke<WorktreeRemoveResult>("git_worktree_remove", {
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
  // metrics
  appMetrics: () => invoke<AppMetrics>("app_metrics"),
  performanceDiagnostics: () => invoke<NativePerformanceDiagnostics>("performance_diagnostics"),
  performanceDiagnosticsEnabled: () => invoke<boolean>("performance_diagnostics_enabled"),
  performanceDiagnosticsSetEnabled: (enabled: boolean) => invoke<boolean>("performance_diagnostics_set_enabled", { enabled }),
  // plugins
  pluginList: () => invoke<PluginInfo[]>("plugin_list"),
  pluginInstallFromPath: (path: string) =>
    invoke<PluginInfo>("plugin_install_from_path", { path }),
  pluginUninstall: (id: string, deleteData: boolean) =>
    invoke<void>("plugin_uninstall", { id, deleteData }),
  pluginSetEnabled: (id: string, enabled: boolean) =>
    invoke<PluginInfo>("plugin_set_enabled", { id, enabled }),
  pluginQuarantine: (id: string, error: string) =>
    invoke<PluginInfo>("plugin_quarantine", { id, error }),
  pluginReadFile: (id: string, name: string) =>
    invoke<string>("plugin_read_file", { id, name }),
  /** One declared artwork file of an installed plugin as a data URL. The
   *  webview has no filesystem access, so locally installed plugins get their
   *  icon/gallery through this path-scoped read. */
  pluginReadArtwork: (id: string, path: string) =>
    invoke<string>("plugin_read_artwork", { id, path }),
  pluginStorageGet: (id: string, key: string) =>
    invoke<unknown>("plugin_storage_get", { id, key }),
  pluginStorageSet: (id: string, key: string, value: unknown) =>
    invokePersisted<void>(`plugin-storage:${id}\0${key}`, "plugin_storage_set", { id, key, value }),
  pluginStorageDelete: (id: string, key: string) =>
    invokePersisted<void>(`plugin-storage:${id}\0${key}`, "plugin_storage_delete", { id, key }),
  pluginWorkspaceMetadata: (pluginId: string, workspacePath: string) =>
    invoke<PluginWorkspaceMetadata>("workspace_metadata", { pluginId, workspacePath }),
  pluginDocumentStorageGetLocation: (pluginId: string) =>
    invoke<PluginDocumentStorageLocationResponse>("plugin_document_storage_get_location", {
      pluginId,
    }),
  pluginDocumentStorageSelectLocation: (
    pluginId: string,
    kind: PluginDocumentStorageLocationKind,
    customPath: string | null,
  ) =>
    invoke<PluginDocumentStorageLocationResponse>("plugin_document_storage_select_location", {
      pluginId,
      kind,
      customPath,
    }),
  pluginDocumentStorageReadText: (pluginId: string, relativePath: string) =>
    invoke<PluginDocumentReadResponse | null>("plugin_document_storage_read_text", {
      pluginId,
      relativePath,
    }),
  pluginDocumentStorageWriteTextAtomic: (
    pluginId: string,
    relativePath: string,
    content: string,
    expectedVersion: string | null,
  ) =>
    invoke<PluginDocumentWriteResponse>("plugin_document_storage_write_text_atomic", {
      pluginId,
      relativePath,
      content,
      expectedVersion,
    }),
  pluginDocumentStorageRemove: (
    pluginId: string,
    relativePath: string,
    expectedVersion: string | null,
  ) =>
    invoke<PluginDocumentRemoveResponse>("plugin_document_storage_remove", {
      pluginId,
      relativePath,
      expectedVersion,
    }),
  pluginDocumentStorageList: (pluginId: string, prefix?: string) =>
    invoke<string[]>("plugin_document_storage_list", { pluginId, prefix: prefix ?? null }),
  // plugin marketplace (Phase 3, plan §6) — install is desktop-only on the
  // web bridge; fetch/checkUpdates ride the read-only whitelist.
  pluginFetchIndex: (force = false) =>
    invoke<MarketPlugin[]>("plugin_fetch_index", { force }),
  /** 编辑精选（featured.json）。软依赖：后端把「文件缺失 / 拉不到」都折成空
   *  数组，前端拿空数组就不渲染轮播区 —— 市场表格不受影响。调用顺序上要排在
   *  pluginFetchIndex 之后：它校验 id 用的是索引缓存，先拿到索引就不会重复
   *  拉取那一批详情。 */
  pluginFetchFeatured: (force = false) =>
    invoke<FeaturedPlugin[]>("plugin_fetch_featured", { force }),
  /** Long-form intro (README.md from the plugin repo's default branch) for
   *  the market detail page. Fetched on open, cached backend-side for 1h. */
  pluginFetchMarketReadme: (id: string) =>
    invoke<string>("plugin_fetch_market_readme", { id }),
  pluginInstallFromMarketplace: (id: string) =>
    invoke<PluginInfo>("plugin_install_from_marketplace", { id }),
  pluginCheckUpdates: () => invoke<PluginUpdate[]>("plugin_check_updates"),
  /** 内置「插件开发」skill 的落盘：幂等地同步进各引擎的 skills 根（Claude /
   *  Codex / ~/.agents）。插件中心的「创建插件」在开新会话前调一次，这样
   *  `/ccgui-plugin-creator` 在引擎侧确实存在、可被解析。 */
  creatorSkillInstall: () => invoke<CreatorSkillReport>("creator_skill_install"),
  // usage analytics: the backend sends one page view per launch (desktop-only switch)
  analyticsEnabledGet: () => invoke<boolean>("analytics_enabled_get"),
  analyticsEnabledSet: (enabled: boolean) => invoke<void>("analytics_enabled_set", { enabled }),
  // web access (start/stop are desktop-only; the bridge answers status too)
  webDevices: () => invoke<WebDevice[]>("web_devices"),
  webDeviceApprove: (id: string) => invoke<boolean>("web_device_approve", { id }),
  webDeviceRevoke: (id: string) => invoke<boolean>("web_device_revoke", { id }),
  webDeviceRename: (id: string, name: string) =>
    invoke<boolean>("web_device_rename", { id, name }),
  webRelayStatus: () => invoke<RelayInfo | null>("web_relay_status"),
  webRelayStart: (url: string, key: string) => invoke<RelayInfo>("web_relay_start", { url, key }),
  webRelayStop: () => invoke<void>("web_relay_stop"),
  /** 无人值守 marker: remembers the relay across launches. Turning it on also
   *  needs a dial (`webRelayStart`) — the card does both. */
  webRelayUnattended: (enabled: boolean) =>
    invoke<void>("web_relay_unattended_set", { enabled }),
  /** Is a browser driving this machine through the relay right now? */
  remoteControlActive: () => invoke<boolean>("remote_control_active"),
  /** Replace the pairing key now instead of waiting for the automatic
   *  rotation. Desktop-only — a phone rotating it would lock others out. */
  rotateWebPairKey: () => invoke<string>("rotate_web_pair_key"),
  /** Write the deploy pack (source + wrangler project + how-to) to `path` as a
   *  STORE-only zip; resolves with the relay key baked into it. */
  relayDeployPack: (path: string, key: string | null) =>
    invoke<string>("relay_deploy_pack", { path, key }),
  /** Deploy the relay Worker into the token's account: creates the Durable
   *  Object class, its binding and a freshly minted key in one upload.
   *  `accountId` is only needed for account-owned tokens (`cfat_…`), which
   *  Cloudflare does not let list their own accounts. The key is never taken
   *  from the caller — it is the only guard on the agent endpoint. */
  relayDeploy: (token: string, accountId: string | null) =>
    invoke<RelayDeployResult>("relay_deploy", { token, accountId }),
  webAccessStart: () => invoke<WebAccessInfo>("web_access_start"),
  webAccessStop: () => invoke<void>("web_access_stop"),
  webAccessStatus: () => invoke<WebAccessInfo | null>("web_access_status"),
  webAccessAvailableIps: () => invoke<LanIpEntry[]>("web_access_available_ips"),
  webAccessRotateToken: () => invoke<string>("web_access_rotate_token"),
  mcpServerStatus: () => invoke<McpServerInfo>("mcp_server_status"),
  mcpServerSetEnabled: (enabled: boolean) =>
    invoke<McpServerInfo>("mcp_server_set_enabled", { enabled }),
  mcpServerRotateToken: () => invoke<McpServerInfo>("mcp_server_rotate_token"),
  /** Answers an `mcp-server://request` the desktop window handled. */
  mcpServerReply: (requestId: string, result: unknown, error: string | null) =>
    invoke<void>("mcp_server_reply", { requestId, result, error }),
  /** The tools enabled plugins offer, so tools/list answers without the window. */
  mcpServerSetPluginTools: (tools: McpServerPluginTool[]) =>
    invoke<void>("mcp_server_set_plugin_tools", { tools }),
  // DeepSeek Harness local host (dsh web --host H --port P)
  dshHostStatus: () => invoke<DshHostStatus>("dsh_host_status"),
  dshHostStart: () => invoke<DshHostStatus>("dsh_host_start"),
  dshHostStop: () => invoke<{ ok: boolean }>("dsh_host_stop"),
  // managed-CLI lifecycle (CLI 管理 header: version probe + install/update)
  cliVersionStatus: (engine: string, refreshPaths = false) =>
    invoke<CliVersionStatus>("cli_version_status", { engine, refreshPaths }),
  cliUpdatePlan: (engine: string) =>
    invoke<CliUpdatePlan>("cli_update_plan", { engine }),
  cliUpdate: (engine: string, runId: string) =>
    invoke<{ ok: boolean; version: string | null }>("cli_update", { engine, runId }),
};
