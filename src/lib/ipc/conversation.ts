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
  /** Frontend only. Two plugin sources gave different paths for the same row. */
  remotePathConflict?: true;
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

/** Public bot identity captured from a verified history row.
 *
 * This is deliberately display-only. It carries no prompt body or generated
 * instructions, so a reloaded timeline can keep the badge without exposing
 * the private bot block that produced the turn. */
export interface AgentBadge {
  name: string;
  icon?: string;
  botId?: string;
}

export interface Message {
  /** Live anchor after native paste recovery; reload already returns this text. */
  forkText?: string;
  hostAppendedBot?: boolean;
  seq: number;
  /** On a confirmed compaction summary, the command's seq in this transcript. */
  compactCommandSeq?: number;
  role: string; // "user" | "assistant" | "tool" | "thinking" | internal tags
  text: string;
  /** Target file of a tool call (read/edit/write/...); renders as a file chip. */
  path?: string | null;
  /** Full tool-call arguments; shown in the expandable tool-call panel. */
  args?: unknown;
  /** Web export truncates tool payloads before transmission. */
  argsOmitted?: number;
  argsLang?: string;
  resultOmitted?: number;
  resultLang?: string;
  /** Tool execution result/output; shown in the tool panel. */
  result?: unknown;
  /** Engine call id, shared by live events and transcript rows when available.
   *  An observer may receive only the result of an already running call. */
  toolCallId?: string;
  todos?: TodosPayload;
  ts: string | null;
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
  /** Verified public bot identity for a persisted user turn. */
  agentBadge?: AgentBadge;
  /** Export-only attachment count. It may be present when image bytes were not
   * materialized, including for remote image-only turns. */
  imageCount?: number;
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

export type PastedTextAttachments = Record<string, { inserted: string; original: string }>;

export interface EngineInfo {
  id: string;
  available: boolean;
  /** False when the user disabled this CLI in settings — hidden from the
   * picker and history lists; running sessions are unaffected. */
  enabled: boolean;
  supportsImages: boolean;
  /** Local modes that can read pasted text in the app data directory. */
  pastedTextFilePermissions?: string[];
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

export interface SendResult {
  /** Effective prompt identity after native paste recovery, before engine annotations. */
  agentPromptHash?: string;
  forkText?: string;
  runId: string;
  sessionId: string | null;
}

/** Confirmed destination for a Codex branch. The channel id is local to
 *  CC GUI, while modelProvider is the id Codex binds to its thread. */
export interface CodexForkChannel {
  providerId: string;
  modelProvider: string;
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
