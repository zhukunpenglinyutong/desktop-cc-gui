import type { Disposer } from "./manifest";

export interface WorkspaceMetadata {
  id: string;
  path: string;
  gitBranch?: string;
  gitHead?: string;
  dirty?: boolean;
}

export interface PromptContribution {
  id: string;
  content: string;
  placement: "system-tail" | "request-tail";
  visibility: "internal";
  persistence: "turn" | "session";
  /** Called synchronously by the host exactly once after the engine accepts a
   * launch carrying this contribution. It is not called when launch fails or
   * when the byte budget rejects the contribution. Callback failures are
   * isolated and do not fail the accepted launch. Admitted contributions are
   * confirmed before afterTurn, even if the terminal event arrives first. */
  onAccepted?: () => void;
}

/** Optional text-frame capture for runtimes without a structured internal
 * message channel. The nonce correlates a frame to this turn; it is not an
 * authentication mechanism, and delivered payloads remain untrusted. */
export interface InternalMessageCapture {
  channel: string;
  nonce?: string;
  maxBytes: number;
  /** Synchronous predicate the host calls on each candidate frame's parsed
   *  payload, inline while parsing. Return true to let the host hide the frame
   *  from the transcript and deliver it to the plugin; returning false (or
   *  throwing) keeps the frame visible. NOT authoritative — the payload is
   *  still untrusted, so the plugin must validate again in
   *  `onInternalMessage`. Must be synchronous: it gates visibility before the
   *  async delivery can run. */
  validate?: (payload: unknown) => boolean;
}

export interface BeforeTurnResult {
  promptContributions?: PromptContribution[];
  internalMessageCapture?: InternalMessageCapture;
  /** Pure synchronous lifetime guard, checked during collection, replay,
   * launch acceptance, and capture parsing/delivery. False or throwing retires
   * this result's prompts and capture; a retired lifetime must not revive. */
  isCurrent?: () => boolean;
}

interface SessionEventBase {
  engine: string;
  sessionId: string | null;
  workspace: WorkspaceMetadata;
  occurredAt: string;
}

export interface SessionCreatedEvent extends SessionEventBase {}

export interface SessionRestoredEvent extends SessionEventBase {
  sessionId: string;
}

export interface SessionClosedEvent extends SessionEventBase {}

interface TurnEventBase {
  runId: string;
  turnId: string;
  engine: string;
  sessionId: string | null;
  workspace: WorkspaceMetadata;
  occurredAt: string;
}

export interface BeforeTurnEvent extends TurnEventBase {}

export interface AfterTurnEvent extends TurnEventBase {
  status: "completed" | "cancelled" | "failed";
  error?: string;
}

export interface InternalMessageEvent extends TurnEventBase {
  channel: string;
  nonce?: string;
  payload: unknown;
}

export interface RuntimeSwitchEvent {
  /** Stable identity shared by beforeSwitch and afterSwitch for one launch. */
  switchId: string;
  sourceEngine: string;
  targetEngine: string;
  sourceSessionId: string | null;
  targetSessionId: string | null;
  workspace: WorkspaceMetadata;
  occurredAt: string;
}

interface NormalizedRuntimeEventBase {
  eventId: string;
  runId: string;
  turnId: string;
  engine: string;
  sessionId: string | null;
  workspaceId: string;
  workspacePath: string;
  occurredAt: string;
}

export interface FileChangedEvent extends NormalizedRuntimeEventBase {
  kind: "file-changed";
  path: string;
  /** `touched`（适配器可确定的最弱事实）：引擎报告了针对该路径的修改类
   *  工具调用；不断言是创建、修改还是删除。 */
  change: "created" | "modified" | "deleted" | "touched";
  /** 可选的展示用改动预览：优先引擎结果里的 `details.perFileResults[].diff`
   *  或 `details.diff`，否则在单文件调用中取工具调用参数里的 patch / patch
   *  原文（apply_patch / OMP hashline 的 `input`）/ 新内容 / old→new 文本，
   *  按固定上限截断（不是可直接应用的 patch）。
   *  缺失 = 引擎没有提供可展示的改动内容（例如结果只回报路径，或无逐文件
   *  diff 的多文件调用）。
   *  同一工具调用的参数与结果分两条消息到达时，由宿主按 toolCallId 关联。 */
  preview?: string;
}

/** 引擎已发起该命令：本事件不含结果，退出码未知；结果由同一工具行的
 *  command-finished 声明。 */
export interface CommandStartedEvent extends NormalizedRuntimeEventBase {
  kind: "command-started";
  command: string;
  cwd: string;
  startedAt: string;
}

export interface CommandFinishedEvent extends NormalizedRuntimeEventBase {
  kind: "command-finished";
  command: string;
  cwd: string;
  /** 仅引擎在同一工具消息里给出结构化数字退出码时才有值；null 表示结果
   *  里没有退出码，status 随之是 unknown。 */
  exitCode: number | null;
  startedAt?: string;
  finishedAt: string;
  status: "completed" | "failed" | "cancelled" | "unknown";
}

export interface ToolFinishedEvent extends NormalizedRuntimeEventBase {
  kind: "tool-finished";
  toolName: string;
  status: "completed" | "failed" | "cancelled" | "unknown";
}

/** The engine reported a denied capability and the host can present an
 * approval card. This does not assert that the engine is paused. */
export interface PermissionRequestedEvent extends NormalizedRuntimeEventBase {
  kind: "permission-requested";
  tool: string | null;
  path: string | null;
}

export interface AssistantCompletedEvent extends NormalizedRuntimeEventBase {
  kind: "assistant-completed";
}

export interface TurnCancelledEvent extends NormalizedRuntimeEventBase {
  kind: "turn-cancelled";
}

export interface TurnFailedEvent extends NormalizedRuntimeEventBase {
  kind: "turn-failed";
  error?: string;
}

export interface RuntimeExitedEvent extends NormalizedRuntimeEventBase {
  kind: "runtime-exited";
  exitCode: number | null;
}

export type NormalizedRuntimeEvent =
  | FileChangedEvent
  | CommandStartedEvent
  | CommandFinishedEvent
  | ToolFinishedEvent
  | PermissionRequestedEvent
  | AssistantCompletedEvent
  | TurnCancelledEvent
  | TurnFailedEvent
  | RuntimeExitedEvent;

export interface SessionHooks {
  onCreated?(event: SessionCreatedEvent): void | Promise<void>;
  onRestored?(event: SessionRestoredEvent): void | Promise<void>;
  onClosed?(event: SessionClosedEvent): void | Promise<void>;
}

export interface TurnHooks {
  beforeTurn?(event: BeforeTurnEvent): BeforeTurnResult | void | Promise<BeforeTurnResult | void>;
  /** Read-only launch observation; requires runtime.events.read, not prompt
   * contribution permission. Correlate start and finish using turnId. */
  onTurnStarted?(event: BeforeTurnEvent): void | Promise<void>;
  onRuntimeEvent?(event: NormalizedRuntimeEvent): void;
  afterTurn?(event: AfterTurnEvent): void | Promise<void>;
  onInternalMessage?(event: InternalMessageEvent): void | Promise<void>;
}

export interface RuntimeSwitchHooks {
  beforeSwitch?(event: RuntimeSwitchEvent): void | Promise<void>;
  afterSwitch?(event: RuntimeSwitchEvent): void | Promise<void>;
}

export type DocumentStorageLocationKind = "data" | "program" | "custom";

export interface ResolvedDocumentStorageLocation {
  kind: DocumentStorageLocationKind;
  path: string;
}

export interface DocumentReadResult {
  content: string;
  /** Opaque compare-and-swap token. */
  version: string;
}

export interface DocumentWriteResult {
  /** Opaque token to use as expectedVersion for the next write. */
  version: string;
}

export interface DocumentStorage {
  getLocation(): Promise<ResolvedDocumentStorageLocation>;
  /** Selecting custom opens the host directory picker. */
  selectLocation(kind: DocumentStorageLocationKind): Promise<ResolvedDocumentStorageLocation>;
  readText(relativePath: string): Promise<DocumentReadResult | null>;
  /** expectedVersion=null requires the document not to exist. */
  writeTextAtomic(
    relativePath: string,
    content: string,
    expectedVersion: string | null,
  ): Promise<DocumentWriteResult>;
  /** Delete a document. Pass the opaque version from the last read to make
   *  the delete conditional (CAS); omit it (or pass null) to delete
   *  unconditionally. A stale version rejects with a conflict and leaves the
   *  newer document in place. */
  remove(relativePath: string, expectedVersion?: string | null): Promise<void>;
  list(prefix?: string): Promise<string[]>;
}

export interface AssetDirectoryGrant {
  grantId: string;
  /** Canonical host filesystem path, for display and revealPath. */
  path: string;
}

export interface AssetFileGrant extends AssetDirectoryGrant {
  /** Selected filename relative to the granted parent directory. */
  relativePath: string;
}

export interface AssetFilePickerOptions {
  title?: string;
  filters?: { name: string; extensions: string[] }[];
}

export interface PluginAssets {
  /** Bundled resource URL; requires assets:bundle. */
  bundleUrl(relativePath: string): string;
  /** Resource under the current documentStorage root; requires plugin.storage. */
  documentUrl(relativePath: string): string;
  /** Proxied HTTP(S) URL; requires an exact network:<host> grant. Relative
   * resources remain proxied. Embedded URL credentials are not accepted. */
  remoteUrl(url: string): string;
  /** Call from a user action, never activation: opens the host directory
   * chooser. Cancellation rejects. Requires assets:directory. */
  grantDirectory(): Promise<AssetDirectoryGrant>;
  /** Call from a user action, never activation: selects a file and grants its
   * parent directory. Cancellation resolves null without granting access.
   * Requires assets:directory. */
  grantFile(options?: AssetFilePickerOptions): Promise<AssetFileGrant | null>;
  listDirectories(): Promise<AssetDirectoryGrant[]>;
  revokeDirectory(grantId: string): Promise<void>;
  /** Resource in a directory granted to this plugin; requires assets:directory.
   * Paths use forward slashes and are relative to the directory root. */
  directoryUrl(grantId: string, relativePath: string): string;
}


/**
 * PluginContext（plan §5.2）：插件唯一能力门面。宿主 runtime/context.ts
 * 实现本接口；插件侧的类型镜像见包根 plugin.d.ts（双向漂移由
 * contract-check.ts 在类型层面把守）。
 */

/** 外部会话源行(ctx.sessions.registerSource,0.3.4 起):插件上报的
 *  远端/容器内会话摘要。workspacePath 必须是已登记工作区的 path,否则
 *  宿主合并时丢弃(侧栏按 workspacePath 分组)。 */
export interface ExternalSessionRow {
  engine: string;
  sessionId: string;
  workspacePath: string;
  title?: string;
  updatedAt?: number | null;
  /** 远端 jsonl 绝对路径(可选;宿主历史回放经远程通道拉取)。 */
  remotePath?: string;
}

export type PluginConversationProps = {
  conversationId: string;
  workspacePath: string;
  language: string;
  onExit: () => void;
  setExitBlocked?: (blocked: boolean) => void;
};

export interface PluginAgentCatalogEntry {
  engine: string;
  label: string;
  available: boolean;
  readOnly: boolean;
  providers: { id: string; label: string }[];
  /** 引擎当前可用模型。`provider` 是模型所属渠道 id（与 `providers[].id`
   *  对齐，0.3.18 起），插件可据此分组；`label` 已是显示名。 */
  models: { id: string; label: string; provider?: string }[];
  /** 该引擎支持的推理强度档位（滑块顺序；空数组 = 不支持配置）。 */
  efforts: string[];
}

/** 侧栏工作区行（`ctx.workspaces.list()`）。刻意不含 `meta`：那是宿主与
 *  其它插件写入的私有载荷，读接口只给展示与路径解析需要的字段。 */
export interface PluginWorkspaceRow {
  id: string;
  /** 本机绝对路径（远程/WSL 工作区的路径在本机不存在，但字符串原样可用）。 */
  path: string;
  /** 侧栏显示名（目录名或用户重命名后的名字）。 */
  name: string;
  /** "worktree" = git worktree 子行；undefined = 普通工作区。 */
  kind?: "worktree";
  /** 侧栏分组 id；null = 未分组。 */
  groupId: string | null;
  /** 父工作区 id；仅 kind="worktree" 时存在。 */
  parentId?: string;
  /** 上次打开时间（Unix 毫秒）；从未打开为 null。 */
  lastOpenedAt: number | null;
  /** worktree 子行的只读投影（0.3.17 起）：分支名与来源 PR 编号。`kind` 为
   *  "worktree" 时存在；`meta` 里的其它私有载荷（如 wsl）仍然不出。 */
  worktree?: { branch: string; prNumber?: number };
}

/** Worktree badge accent（0.3.22）。宿主把它映射到 status token；不在
 *  白名单里的值按 "neutral" 处理，不会透传到 CSS。 */
export type WorktreeBadgeTone =
  | "neutral"
  | "blue"
  | "cyan"
  | "green"
  | "lime"
  | "yellow"
  | "rose"
  | "purple";

/** 侧栏 worktree 子行（`host:workspace` 投影，0.3.22）：徽标接口与列表
 *  回调收到的目标。`prNumber` 缺失为 null（不是 undefined）。 */
export interface WorktreeBadgeTarget {
  workspaceId: string;
  parentWorkspaceId: string;
  path: string;
  branch: string;
  prNumber: number | null;
}

/** 一行 worktree 子行上的一块徽标（0.3.22）。`label` 去掉首尾空白后按
 *  码点截到 6；`tooltip` 截到 300；空 label 视为不显示。 */
export interface WorktreeBadge {
  label: string;
  tone: WorktreeBadgeTone;
  tooltip?: string;
}

/** `ctx.ui.registerWorktreeBadges` 的句柄（0.3.22）。`list`/`onChange` 额外
 *  需要 `host:workspace`；`set`/`clear` 只需要 `ui:worktree-badge`。
 *  卸载时宿主清掉本插件的全部徽标与订阅，`dispose()` 可提前做同样的事。 */
export interface WorktreeBadgeHandle {
  /** 当前侧栏的 worktree 子行快照（需要 `host:workspace`）。 */
  list(): WorktreeBadgeTarget[];
  /** 跟随 worktree 子行增删或分支/PR/路径变化（需要 `host:workspace`）；
   *  回调在插件上下文中执行。 */
  onChange(cb: (targets: WorktreeBadgeTarget[]) => void): Disposer;
  /** 给一行设置（替换）徽标；`null` 等于清除该行。 */
  set(workspaceId: string, badge: WorktreeBadge | null): void;
  /** 清掉本句柄设置的全部徽标（保留订阅）。 */
  clear(): void;
  /** 清掉徽标与订阅；幂等，卸载时宿主也会调用。 */
  dispose(): void;
}

export interface PluginWindowBounds {
  /** Physical desktop coordinates; may be negative on left/top monitors. */
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface PluginWindowSnapshot {
  bounds: PluginWindowBounds;
  state: "normal" | "minimized" | "maximized" | "fullscreen";
  scaleFactor: number;
}

export interface PluginWechatWindow {
  bounds: PluginWindowBounds;
  executable: "Weixin.exe" | "WeChat.exe";
}

export interface PluginEngineInfo {
  id: string;
  available: boolean;
  enabled: boolean;
  supportsImages: boolean;
  supportsComputerUse: boolean;
  supportsEffort: boolean;
  supportsToolConstraints: boolean;
  permissions: string[];
}

export interface PluginEngineModel {
  id: string;
  name?: string | null;
  description?: string | null;
  provider: string;
  contextWindow?: number | null;
}

export interface PluginEngineCatalog {
  models: PluginEngineModel[];
  authoritative: boolean;
  remote?: boolean;
}

export interface PluginEngineCatalogEntry {
  engine: PluginEngineInfo;
  catalog: PluginEngineCatalog;
}

export interface PluginModelCatalogResult {
  engines: PluginModelCatalogEngine[];
  errors: PluginModelCatalogError[];
  refreshedAt: number;
}
/** 用量统计（权限 `usage.read`，0.3.25 起）：宿主从本机各 CLI 自己的会话日志
 *  增量计算，只读、不联网（`updatePrices` 除外，它只下载公开价格表）。
 *  日期均为宿主本地日期 `YYYY-MM-DD`，时区由宿主运行时代填。 */
export type UsageStatsBucket = "day" | "hour";
export interface UsageStatsQuery {
  /** 起始本地日期（含）。 */
  from: string;
  /** 结束本地日期（含）。 */
  to: string;
  /** 缺省 "day"；"hour" 的 bucket 形如 `2026-10-27T14`。 */
  bucket?: UsageStatsBucket;
}
export interface UsageStatRow {
  /** `2026-10-27`（day）或 `2026-10-27T14`（hour），本地时间。 */
  bucket: string;
  /** 引擎 id：claude / codex / pi / omp …（随宿主支持的日志格式增加）。 */
  engine: string;
  model: string;
  /** 会话的工作目录（cwd）；日志里没有时为 null。 */
  project: string | null;
  /** 该分组里出现的不同会话数（跨分组相加会重复计）。 */
  sessions: number;
  /** 模型响应次数。 */
  requests: number;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  /** 推理 tokens，已包含在 output 里，单列仅供参考。 */
  reasoning: number;
  /** 按价格表估算的美元费用；价格表里查不到该模型时为 null。 */
  cost: number | null;
}
export interface UsageStatsResult {
  rows: UsageStatRow[];
  /** 全部数据里最早有用量的本地日期。 */
  firstDay: string | null;
  /** 最近一次扫描完成时间（epoch ms）。 */
  scannedAt: number | null;
  /** 正在扫描时为 true，此时 rows 是扫描前的数据。 */
  scanning: boolean;
  /** rows 中没有价格的模型。 */
  unknownModels: string[];
}
export type UsageSourceState = "ok" | "missing" | "denied" | "error";
export interface UsageSourceStatus {
  engine: string;
  label: string;
  /** 扫描的根目录（已展开环境变量覆盖）。 */
  roots: string[];
  /** 可覆盖根目录的环境变量名。 */
  env: string | null;
  files: number;
  status: UsageSourceState;
  error: string | null;
  lastScanAt: number | null;
}
export interface UsageScanSummary {
  filesScanned: number;
  eventsAdded: number;
  durationMs: number;
  scannedAt: number;
}
export interface UsageScanProgress {
  done: number;
  total: number;
  engine: string | null;
  finished: boolean;
}
export interface UsagePriceInfo {
  source: "bundled" | "online";
  /** 内置快照日期 `YYYY-MM-DD`。 */
  snapshotDate: string;
  /** 在线价格表的下载时间（epoch ms）；从未更新为 null。 */
  updatedAt: number | null;
  models: number;
}

/** 订阅限额（权限 `limits.read`，0.3.25 起）：宿主只读本机 CLI 的登录状态，
 *  只请求厂商官方接口，不刷新、不改写任何凭据；插件拿不到凭据。 */
export type UsageLimitProviderId = "claude" | "codex";
export type UsageLimitStatus = "ok" | "signedOut" | "expired" | "rateLimited" | "offline" | "error";
export interface UsageLimitWindow {
  /** five_hour / seven_day / seven_day_opus / seven_day_sonnet / scoped:<model> / session / weekly */
  id: string;
  kind: "session" | "weekly" | "other";
  /** 模型级窗口的模型显示名；其他为 null。 */
  label: string | null;
  /** 已用百分比 0–100。 */
  usedPercent: number;
  windowSeconds: number | null;
  /** 重置时间（epoch ms）。 */
  resetsAt: number | null;
}
export interface UsageLimitProvider {
  id: UsageLimitProviderId;
  status: UsageLimitStatus;
  plan: string | null;
  /** rateLimited / offline 时保留上一次成功的数据。 */
  windows: UsageLimitWindow[];
  /** 额外用量（Extra usage），账号未开启时为 null。 */
  extra: { usedUsd: number; limitUsd: number } | null;
  /** 所示数据的获取时间（epoch ms）。 */
  fetchedAt: number | null;
  /** rateLimited 时下一次自动重试的时间（epoch ms）。 */
  retryAt: number | null;
  /** 简短原因，不含凭据。 */
  error: string | null;
  /** 查询的官方接口主机名，用于提示文案。 */
  host: string;
}
export interface UsageLimitsResult {
  providers: UsageLimitProvider[];
}

export interface PluginModelCatalogEngine {
  engine: PluginEngineInfo;
  sources: PluginModelSource[];
}
export interface PluginModelSource {
  id: string;
  name: string;
  kind: "cli" | "official" | "provider" | "custom" | "configured" | "builtin";
  authoritative: boolean;
  remote: boolean;
  models: PluginEngineModel[];
  refreshedAt: number;
  detail?: string;
}
export interface PluginModelCatalogError {
  engine: string;
  sourceId?: string;
  message: string;
}

/** 插件向 MCP 服务开放的一个工具（`ctx.mcp.registerTool`，0.3.28 起）。 */
export interface PluginMcpToolDef {
  /** 工具名的后半段：小写字母开头，只含小写字母、数字和下划线，最长 40。 */
  key: string;
  /** 给调用方（外部应用里的模型）看的说明：做什么、何时用、返回什么。 */
  description: string;
  /** 参数的 JSON Schema，根须是 `{ type: "object" }`；缺省为不收参数。 */
  inputSchema?: Record<string, unknown>;
  /** 参数来自外部应用、未经校验，插件自己校验。返回值须能 JSON 序列化，
   *  原样交给调用方；抛错时以错误消息作为失败结果。 */
  run(args: Record<string, unknown>): unknown;
}
