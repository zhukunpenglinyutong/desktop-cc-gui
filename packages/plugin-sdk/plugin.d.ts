/**
 * @ccgui/plugin-sdk — 插件侧公共契约声明（VS Code 的 vscode.d.ts 同款模式：
 * 本文件是插件作者面对的公共 API 定义，与 src/ 同包维护、同版本发布；
 * 双向漂移由 src/contract-check.ts 在类型层面把守）。
 *
 * 插件仓用法（包未发布 npm 前的过渡方案）：复制本文件为插件仓的
 * `src/ccgui-plugin.d.ts`，首行版本戳必须与所用宿主 SDK 一致。
 *
 * @ccgui/plugin-sdk v0.3.27
 */

/** 宿主实现的 SDK 契约版本。 */
export declare const SDK_VERSION: string;

/** 每次注册的撤销句柄；卸载时逆序执行。 */
export type Disposer = () => void;

/** The clicked file link. run is dispatched only with a resolvedPath. */
export interface FileLinkMenuTarget {
  readonly path: string;
  readonly resolvedPath: string | null;
  readonly workspacePath: string;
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
  /** 引擎当前可用模型。provider 是模型所属渠道 id（与 providers[].id 对齐，
   *  0.3.18 起），插件可据此分组；label 已是显示名。 */
  models: { id: string; label: string; provider?: string }[];
  /** 该引擎支持的推理强度档位（滑块顺序；空数组 = 不支持配置）。 */
  efforts: string[];
}

/** 侧栏工作区行(ctx.workspaces.list())。刻意不含 meta:那是宿主与其它插件
 *  写入的私有载荷,读接口只给展示与路径解析需要的字段。 */
export interface PluginWorkspaceRow {
  id: string;
  /** 本机绝对路径(远程/WSL 工作区的路径在本机不存在,但字符串原样可用)。 */
  path: string;
  /** 侧栏显示名(目录名或用户重命名后的名字)。 */
  name: string;
  /** "worktree" = git worktree 子行;undefined = 普通工作区。 */
  kind?: "worktree";
  /** 侧栏分组 id;null = 未分组。 */
  groupId: string | null;
  /** 父工作区 id;仅 kind="worktree" 时存在。 */
  parentId?: string;
  /** 上次打开时间(Unix 毫秒);从未打开为 null。 */
  lastOpenedAt: number | null;
  /** worktree 子行的只读投影(0.3.17 起):分支名与来源 PR 编号。kind 为
   *  "worktree" 时存在;meta 里的其它私有载荷(如 wsl)仍然不出。 */
  worktree?: { branch: string; prNumber?: number };
}

/** worktree 徽标色调（0.3.22 起）。宿主映射到 status token；白名单外的值
 *  按 "neutral" 处理。 */
export type WorktreeBadgeTone =
  | "neutral"
  | "blue"
  | "cyan"
  | "green"
  | "lime"
  | "yellow"
  | "rose"
  | "purple";

/** 侧栏 worktree 子行目标（0.3.22 起，需要 host:workspace）。 */
export interface WorktreeBadgeTarget {
  workspaceId: string;
  parentWorkspaceId: string;
  path: string;
  branch: string;
  prNumber: number | null;
}

/** 一块 worktree 徽标（0.3.22 起）。label 去空白后按码点截到 6，空 label
 *  视为不显示；tooltip 为纯文本、截到 300。 */
export interface WorktreeBadge {
  label: string;
  tone: WorktreeBadgeTone;
  tooltip?: string;
}

/** ctx.ui.registerWorktreeBadges 的句柄（0.3.22 起）。list/onChange 额外
 *  需要 host:workspace；set/clear 只需要 ui:worktree-badge。卸载时宿主清掉
 *  本插件的徽标与订阅。 */
export interface WorktreeBadgeHandle {
  list(): WorktreeBadgeTarget[];
  onChange(cb: (targets: WorktreeBadgeTarget[]) => void): Disposer;
  set(workspaceId: string, badge: WorktreeBadge | null): void;
  clear(): void;
  dispose(): void;
}

export interface PluginWindowBounds {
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

/** 信任层级（ADR-1）：declarative = 零 JS 声明式。 */
export type PluginTier = "declarative" | "js";

/** 插件入口唯一约定：main.js 默认导出本函数。 */
export type PluginActivate = (ctx: PluginContext) => void | (() => void);
/** Validates safe lowercase point-separated plugin ids: 2..=64 bytes total,
 *  each segment `[a-z0-9][a-z0-9-]*`. Byte-for-byte identical to the Rust
 *  install-time check. */
export declare function isValidPluginId(id: string): boolean;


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

export interface JsonSchemaProperty {
  type?: "string" | "number" | "integer" | "boolean";
  title?: string;
  description?: string;
  default?: unknown;
  enum?: (string | number)[];
}

export interface JsonSchemaObject {
  type: "object";
  properties?: Record<string, JsonSchemaProperty>;
  required?: string[];
}

/** ccgui.plugin.json（plan §5.1）。 */
export interface PluginManifest {
  id: string;
  name: string;
  version: string;
  minAppVersion?: string;
  /** SDK 兼容区间："^0.3" / "~0.3.0" / ">=0.3.0" / 精确 / "*"（缺省不校验）。 */
  sdkVersion?: string;
  author?: string;
  description?: string;
  tier: PluginTier;
  /** 基座权限与 `network:<host>[…]` / `exec:<bin>` 授权；全集、形状与放行
   *  规则以包内 spec/permissions.json 为单一事实源（TS/Rust/模板校验脚本
   *  三方消费同一文件）。`network:none` 是基座权限（声明无网络），永远
   *  不是授权——它不会放行任何主机。 */
  permissions: string[];
  contributes?: {
    themes?: { name?: string; tokens: { light?: Record<string, string>; dark?: Record<string, string> } }[];
    i18n?: { lang: string; ns?: string; resources: Record<string, unknown> }[];
    statusBarItems?: { key?: string; text: string }[];
    commands?: { key: string; title: string; emits?: string }[];
  };
  configSchema?: JsonSchemaObject;
  /** 市场方形图标：仓库内相对路径（推荐 `docs/icon.png`）或 https URL；
   *  缺省 = 市场用首字母瓷砖。仅索引消费，宿主安装不读。 */
  icon?: string;
  /** 市场详情页效果图：仓库内相对路径或 https URL，≤ 5 张；缺省 = 不渲染图集。 */
  screenshots?: string[];
}

export type ComposerSlotId = "addMenu" | "cliMenu" | "permissionMenu";
export type WorkspaceMenuStatusTone = "success" | "muted";
export interface WorkspaceMenuLabel {
  text: string;
  status?: { text: string; tone: WorkspaceMenuStatusTone };
}
export type WorkspaceMenuLabelValue = string | WorkspaceMenuLabel;


/** 侧栏会话右键菜单被打开时所在的会话行。 */
export interface SessionMenuTarget {
  engine: string;
  sessionId: string;
}

export type ComponentLike<P = Record<string, never>> = (props: P) => unknown;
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
export interface SessionRestoredEvent extends SessionEventBase { sessionId: string }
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
/** A denied engine capability surfaced for host approval, not a promise
 * that the engine is paused. No user-facing message text is exposed. */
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
export interface DocumentReadResult { content: string; version: string }
export interface DocumentWriteResult { version: string }
export interface DocumentStorage {
  getLocation(): Promise<ResolvedDocumentStorageLocation>;
  selectLocation(kind: DocumentStorageLocationKind): Promise<ResolvedDocumentStorageLocation>;
  readText(relativePath: string): Promise<DocumentReadResult | null>;
  /** expectedVersion=null requires the document not to exist. */
  writeTextAtomic(
    relativePath: string,
    content: string,
    expectedVersion: string | null,
  ): Promise<DocumentWriteResult>;
  /** Delete a document. Pass the opaque version from the last read for a
   *  conditional (CAS) delete; omit/null deletes unconditionally. A stale
   *  version rejects with a conflict. */
  remove(relativePath: string, expectedVersion?: string | null): Promise<void>;
  list(prefix?: string): Promise<string[]>;
}

export interface AssetDirectoryGrant {
  grantId: string;
  /** Canonical host filesystem path. */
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
  /** assets:bundle permission. */
  bundleUrl(relativePath: string): string;
  /** plugin.storage permission; follows the selected document root. */
  documentUrl(relativePath: string): string;
  /** HTTP(S) proxy, exact network:<host> grant; no embedded credentials. */
  remoteUrl(url: string): string;
  /** User action only; assets:directory permission. Cancellation rejects. */
  grantDirectory(): Promise<AssetDirectoryGrant>;
  /** Call from a user action, never activation: selects a file and grants its
   * parent directory. Cancellation resolves null without granting access.
   * Requires assets:directory. */
  grantFile(options?: AssetFilePickerOptions): Promise<AssetFileGrant | null>;
  listDirectories(): Promise<AssetDirectoryGrant[]>;
  revokeDirectory(grantId: string): Promise<void>;
  /** Forward-slash relative path inside a directory granted to this plugin. */
  directoryUrl(grantId: string, relativePath: string): string;
}


/** 插件唯一能力门面（plan §5.2）。每个 register* 需要对应权限声明，
 *  返回 Disposer；未显式回收也由宿主 disposer 栈兜底。 */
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

export interface PluginContext {
  pluginId: string;
  version: string;
  /** 宿主共享 React：宿主树容器组件经它创建（createElement/useRef/...）；
   *  插件自有子树用自己的 createRoot 挂进容器（双段挂载模式）。 */
  react: typeof import("react");
  hooks: {
    registerSessionHooks(hooks: SessionHooks): Disposer;
    registerTurnHooks(hooks: TurnHooks): Disposer;
    registerRuntimeSwitchHooks(hooks: RuntimeSwitchHooks): Disposer;
  };
  workspace: {
    /** 稳定的宿主登记工作区身份（权限 workspace.metadata.read）。 */
    getMetadata(): Promise<WorkspaceMetadata>;
  };
  /** 插件隔离的 CAS 文本文档存储（权限 plugin.storage）。 */
  documentStorage: DocumentStorage;
  assets: PluginAssets;
  shell: {
    /** Reveal only within this plugin's document root or granted directories. */
    revealPath(path: string): Promise<void>;
  };
  ui: {
    /** Persistent viewport mount (ui:overlay); interactive children must
     * explicitly opt into pointer-events: auto. Removed on plugin unload. */
    registerOverlay(def: {
      key?: string;
      component: ComponentLike;
      order?: number;
    }): Disposer;
    registerConversationMode(def: {
      key?: string;
      label: () => string;
      component: ComponentLike<PluginConversationProps>;
    }): Disposer;
    /** 设置页 section（权限 ui:settings-section）。 */
    registerSettingsSection(def: {
      key?: string;
      label: () => string;
      icon?: ComponentLike<{ className?: string }>;
      component: ComponentLike;
    }): Disposer;
    /** Composer「Add」菜单行（权限 ui:add-menu）。 */
    registerAddMenuRow(def: {
      key?: string;
      label: () => string;
      description?: () => string;
      icon?: ComponentLike<{ className?: string }>;
      onSelect: () => void;
    }): Disposer;
    /** Composer 工具栏插槽额外控件（权限 ui:composer-status；历史上曾要求
     *  不存在的 `ui:composer`，1.0.4 及更早版本据此拒绝一切声明，现已随
     *  spec/permissions.json 收敛为同一权限字符串）。 */
    registerComposerSlot(def: {
      slot: ComposerSlotId;
      key?: string;
      component: ComponentLike;
      order?: number;
    }): Disposer;
    /** 聊天右侧面板 tab（权限 ui:panel-tab）。插件 tab 在页签条里只渲染
     *  图标，`icon` 即用户看到的主体；缺省时回落插件素材 / 首字母瓷砖，
     *  `label` 作为 title 与可访问名。 */
    registerPanelTab(def: {
      key?: string;
      label: () => string;
      icon?: ComponentLike<{ className?: string }>;
      component: ComponentLike<{ workspacePath: string }>;
      order?: number;
    }): Disposer;
    /** 应用底部状态栏条目（权限 ui:status-bar）。 */
    registerStatusBarItem(def: {
      key?: string;
      component: ComponentLike;
      order?: number;
      /** 摆放区域（0.3.8 起）："start" = 左对齐区；缺省/"end" =
       *  同步状态之后、版本号之前的既有槽位。 */
      zone?: "start" | "end";
    }): Disposer;
    /** Composer 状态行条目（权限 ui:composer-status，0.3.9 起）：渲染在
     *  输入框状态行（分支/上下文用量那一行）左组、分支切换器之后。 */
    registerComposerStatusItem(def: {
      key?: string;
      component: ComponentLike;
      order?: number;
    }): Disposer;
    /** ⌘K 命令面板命令（权限 ui:command）。 */
    registerCommand(def: {
      key: string;
      title: () => string;
      keywords?: () => string[];
      run: () => void;
    }): Disposer;
    /** Chat file-link actions before the external editor (ui:file-link-menu, 0.3.23). */
    registerFileLinkMenuItem(def: {
      key?: string;
      label: (target: FileLinkMenuTarget) => string;
      icon?: ComponentLike<{ className?: string }>;
      visible?: (target: FileLinkMenuTarget) => boolean;
      run: (target: FileLinkMenuTarget) => void | Promise<void>;
      order?: number;
    }): Disposer;
    /** 侧栏会话右键菜单追加行（权限 ui:session-menu，0.3.5 起）；
     *  run 收到打开菜单的会话。 */
    registerSessionMenuItem(def: {
      key?: string;
      label: () => string;
      icon?: ComponentLike<{ className?: string }>;
      danger?: boolean;
      run: (target: SessionMenuTarget) => void;
    }): Disposer;
    /** 跳转到本插件的设置页（权限 `ui:settings-section`，0.3.6 起）。
     *  `key` 对应 registerSettingsSection 的子 key，省略时打开主 section；
     *  供状态栏 chip、面板按钮等做深链入口。 */
    openSettings(key?: string): void;
    /** Markdown 渲染管线追加（权限 ui:markdown）。 */
    registerMarkdownRenderer(def: {
      key?: string;
      remarkPlugins?: unknown[];
      rehypePlugins?: unknown[];
      components?: Record<string, unknown>;
    }): Disposer;
    /** 覆盖层页面，路由 `#/p/<id>`（权限 ui:page）。 */
    registerPage(def: {
      key?: string;
      title: () => string;
      component: ComponentLike;
    }): Disposer;
    /** 自定义 timeline 行 kind 渲染器（权限 ui:timeline-row）。 */
    registerTimelineRowRenderer(def: {
      kind: string;
      key?: string;
      component: ComponentLike<{ row: { kind: string } }>;
    }): Disposer;
    /** 侧边栏工作区行右键菜单条目（权限 ui:workspace-menu）。 */
    registerWorkspaceMenuItem(def: {
      key?: string;
      label: (ctx: { workspaceId: string; archived: boolean }) => WorkspaceMenuLabelValue;
      icon?: ComponentLike<{ className?: string }>;
      visible?: (ctx: { workspaceId: string; archived: boolean }) => boolean;
      onSelect: (ctx: { workspaceId: string; archived: boolean }) => void;
      order?: number;
    }): Disposer;
    /** 首页侧栏导航入口，位于内建「自动化」之下（权限 ui:sidebar-entry，
     *  0.3.12 起）。onOpen 通常经 openCenterTab 打开本插件的中心页签。
     *  badge（0.3.22 起）是可选的尾部计数 pill，每次渲染求值；同一 key
     *  重新注册即刷新（Registry upsert），抛错按「无徽标」处理。 */
    registerSidebarNav(def: {
      key?: string;
      label: () => string;
      icon?: ComponentLike<{ className?: string }>;
      order?: number;
      badge?: () => string | number | null;
      onOpen: () => void;
    }): Disposer;
    /** 侧栏 worktree 子行徽标（权限 ui:worktree-badge，0.3.22 起）。
     *  set/clear 只需要 ui:worktree-badge；list/onChange 额外需要
     *  host:workspace，缺失时抛可读错误（`requires "host:workspace"`）。
     *
     *  形状：target = { workspaceId, parentWorkspaceId, path, branch,
     *  prNumber: number | null }；badge = { label, tone, tooltip? }。
     *
     *  渲染规则：每行最多 2 个（按 order，再按注册先后）；tone 取
     *  "neutral" | "blue" | "cyan" | "green" | "lime" | "yellow" | "rose" |
     *  "purple"，其余按 neutral；label 去空白后按码点截到 6（空 = 不显示）；
     *  tooltip 纯文本截到 300。onClick 在插件上下文中执行，且不会展开
     *  侧栏行；onClick 的 target 与 list/onChange 一致，但**不受**
     *  host:workspace 门禁（点击目标本来就是宿主交给插件的那一行）。
     *  卸载（或 dispose()）清掉本插件的徽标与订阅。 */
    registerWorktreeBadges(def: {
      key?: string;
      order?: number;
      onClick?: (target: WorktreeBadgeTarget) => void;
    }): WorktreeBadgeHandle;
    /** 中心页签定义（权限 ui:center-tab，0.3.12 起）：与会话/文件/浏览器
     *  页签共享中部页签条；打开经 openCenterTab。 */
    registerCenterTab(def: {
      key?: string;
      title: () => string;
      icon?: ComponentLike<{ className?: string }>;
      component: ComponentLike;
      order?: number;
    }): Disposer;
    /** 打开（或聚焦）本插件已注册的中心页签（权限 ui:center-tab，
     *  0.3.12 起）；页签未注册时抛错——打开失败必须可见。 */
    openCenterTab(key?: string): void;
  };
  theme: {
    /** 注入样式表（权限 theme）；拒绝 @import/远程 url。 */
    injectCss(css: string): Disposer;
    /** BoardUI token 覆盖快捷方式；key 必须是 --* 自定义属性。 */
    setTokens(tokens: { light?: Record<string, string>; dark?: Record<string, string> }): Disposer;
    /**
     * 插件可消费的宿主 token 公开契约见 @ccgui/plugin-ui 的
     * PLUGIN_UI_TOKEN_CONTRACT（packages/plugin-ui/src/tokens.ts）：清单内
     * 的 --color-…、--gradient-… 等变量宿主承诺不重命名、不删除，插件样式
     * 可安全 var() 引用（建议带 fallback）。做界面优先用 @ccgui/plugin-ui
     * 组件包，而不是手搓样式或猜变量名。
     */
  };
  i18n: {
    /** 注册语言包（权限 i18n）。 */
    addBundle(lang: string, ns: string, resources: Record<string, unknown>): Disposer;
  };
  storage: {
    /** 每插件 KV（权限 storage）。 */
    get<T>(key: string): Promise<T | null>;
    set(key: string, value: unknown): Promise<void>;
    delete(key: string): Promise<void>;
  };
  events: {
    /** 事件总线（权限 events）。宿主话题：`usage://updated`（引擎 usage
     *  事件透传，payload 为完整 EngineEventPayload `{ runId, sessionId,
     *  engine, seq, kind, data, ts?, genMs? }`，data 是引擎原始 usage JSON）；
     *  `usage://done`（0.3.8 起，引擎 done 事件透传，data.usage 携带
     *  该轮最终用量——claude/grok 等只经 Done 上报用量的引擎由此对插件
     *  可见）；`session://activated`（0.3.8 起，活动会话切换，payload
     *  `{ engine, sessionId, provider, model }`——provider/model 自 0.3.24 起：
     *  provider 为会话所用渠道 id，引擎使用自身配置时为 null；model 为会话
     *  选择器（如 `deepseek/deepseek-flash`）或引擎回报的实际模型，可能与输入框
     *  的下一次请求选择器不同，CLI 默认且无记录时为 null；pending 标签 sessionId 为
     *  null，无活动标签时全为 null）；`session://selection-changed`（0.3.24
     *  起，当前会话的 provider/model 变化时发出，无论来自输入框选择、设置页
     *  改默认渠道、历史加载、其他窗口还是引擎回报；同值不重发，切换会话只发
     *  activated；payload 同上，activated 的保留值同步更新）；
     *  `composer://draft`（payload { text }，草稿
     *  变化/清空/会话切换均发射）。
     *
     *  `genMs`（0.3.15 起，仅 `usage`/`done` 携带）：该报告对应的宿主实测
     *  生成窗口毫秒——从响应流打开到流关闭，工具执行、用户等待与轮间隔
     *  全部排除。插件按 `output tokens ÷ genMs` 即得不含工具等待的生成速度；
     *  字段缺失（旧宿主 / 未计时的报告）时回退相邻报告 `ts` 间隔。 */
    on(topic: string, cb: (data: unknown) => void): Disposer;
    emit(topic: string, data: unknown): void;
  };
  /** 聊天输入框(composer)草稿写入(权限 composer:draft,0.3.2 起)。
   *  写入即替换当前活动会话的草稿;不触发发送——发送永远是用户动作。 */
  composer: {
    setDraft(text: string): void;
  };
  /** 工作区登记(权限 host:workspace,0.3.3 起)。把任意路径登记为侧栏
   *  工作区——不要求本机存在该目录(如经 ssh 管理的远程机/WSL 发行版内
   *  路径)。meta 透传存储在宿主工作区行上(如 { wsl: { hostId, distro } }),
   *  会话/文件等宿主能力按需消费;形状由写入方与消费方约定。
   *
   *  list 返回侧栏当前的工作区行(含 worktree 子行,kind 区分),是只读快照:
   *  不含 meta、不含分组定义。需要跟随变更时重新调用,宿主不为插件广播
   *  工作区变更事件。
   *
   *  meta 携带 `wsl` 键(远程工作区,宿主引擎经 ssh 把会话流量导到
   *  meta.wsl 指定的主机与发行版)需要额外权限 `host:workspace:remote`
   *  (0.3.4 起)——这等效于出网 + 远程执行导向,远超登记一行侧栏数据。
   *  信任权衡:远程通道首连采用 StrictHostKeyChecking=accept-new
   *  (首连自动记录 host key,之后变更才拒绝),插件作者应知晓这是
   *  TOFU 而非严格 pinning。 */
  workspaces: {
    add(path: string, meta?: Record<string, unknown>): Promise<void>;
    /** 侧栏工作区快照(只读;权限 host:workspace,0.3.16 起)。worktree 子行
     *  额外带 worktree: { branch, prNumber? } 只读投影(0.3.17 起),用来把
     *  PR 绑到本地 worktree;meta 本体仍不输出。 */
    list(): Promise<PluginWorkspaceRow[]>;
  };
  /** Worktree 创建(权限 host:worktree,0.3.17 起):经宿主「新建 Worktree」
   *  管线(validate → fetch → add → register)创建,宿主侧栏出现同一份进度
   *  行与取消/重试语义;成功后 worktree 以 kind="worktree" 登记进侧栏
   *  (父行是 parentWorkspaceId 对应的工作区),resolve 已注册的路径。
   *
   *  prNumber 存在时 fetch pull/<n>/head 再检出;existingBranch 表示
   *  branch 是已存在的本地分支(检出而非新建)。路径缺省 = 宿主默认布局
   *  <仓库同级>/<仓库名>-worktrees/<branch>。
   *
   *  失败/取消以 Error reject,message 形如 "<errorKind>: <detail>"
   *  (kind 与宿主错误分类一致:not_a_repo / repo_open_failed /
   *  invalid_branch / branch_not_found / branch_exists / branch_checked_out /
   *  dir_exists / pr_not_found / fetch_failed / register_failed /
   *  sparse_checkout_empty / canceled / unknown),插件据此给用户可读文案。
   *  repo_open_failed = 仓库存在但打不开(如属主校验拒绝),detail 以
   *  GIT_UNSAFE_REPO: / GIT_OPEN_FAILED: 开头并带原因。 */
  worktrees: {
    create(def: {
      /** 本地仓库路径(父工作区目录,必须是 git 仓库)。 */
      repoPath: string;
      /** 侧栏父工作区 id:新 worktree 作为子行挂在它下面。 */
      parentWorkspaceId: string;
      /** 新 worktree 检出的分支名。 */
      branch: string;
      /** 新建分支时的起点;缺省 = 仓库 HEAD。 */
      baseRef?: string | null;
      /** 从 PR 创建:fetch pull/<n>/head 到 branch。 */
      prNumber?: number | null;
      prTitle?: string | null;
      prUrl?: string | null;
      /** true = branch 是已存在的本地分支(检出而非新建)。 */
      existingBranch?: boolean;
    }): Promise<{ worktreePath: string }>;
    /** 删除本地 worktree(权限 host:worktree,0.3.19 起):走宿主侧栏
     *  的删除流程——git worktree remove(可选删分支)+ 注销侧栏/终端
     *  登记。reject 的 message 形如 "<errorKind>: <detail>"(errorKind 与
     *  创建同一套分类,另有 not_found / remove_failed)。resolve 带非致命
     *  尾巴:orphanDirectory(目录没能删掉)、branchKeptReason
     *  ("checked_out_elsewhere" | "unknown";null = 分支已删或未要求删)。 */
    remove(def: {
      repoPath: string;
      worktreePath: string;
      branch?: string | null;
      deleteBranch?: boolean;
    }): Promise<{ orphanDirectory: boolean; branchKeptReason: string | null }>;
  };
  /** 会话打开 + 外部会话源(权限 host:session;selectSession 0.3.3 起,
   *  registerSource 0.3.4 起)。registerSource:登记异步会话源,宿主在会话
   *  目录刷新时调用 list() 并把行合并进侧栏列表——本机扫描结果优先,同
   *  engine/sessionId/workspacePath 的外部行被丢弃。返回 Disposer,插件
   *  卸载时自动注销。 */
  sessions: {
    /** 是否支持续接已有原生会话（0.3.26 起）；旧宿主不提供此标记。 */
    readonly supportsResume: boolean;
    selectSession(engine: string, sessionId: string, workspacePath: string): Promise<void>;
    /** 请求宿主立即刷新会话目录（侧栏/标签页），0.3.7 起。
     *  插件绕过宿主直写会话数据（如 sqlite custom_title、转录 title 行）后
     *  调用——否则变更要等用户手动同步或下次常规刷新才可见。 */
    refresh(): Promise<void>;
    /** 修改已有会话的 effort 档位，0.3.10 起。直写宿主会话状态并持久化
     *  （等价于用户在会话内切换档位，refreshSessions 不会回滚）。未知会话
     *  或空 effort 以 rejection 失败——不会创建幽灵会话条目。 */
    setEffort(engine: string, sessionId: string, workspacePath: string, effort: string): Promise<void>;
    /** 把一个 AI 轮次跑成**宿主聊天会话**(0.3.18 起,权限 host:session):
     *  会话立刻出现在侧栏(带运行中状态,不需要手动同步),打开就是实时流式
     *  输出;停止既能在聊天里点,也能用 interruptRun。会话挂在 workspacePath
     *  工作区下；新建轮次可覆盖模型/强度/渠道，不动用户的全局默认，续接轮次沿用已有会话的选择。
     *  续接忽略 model / effort / providerId 覆盖，并切回该会话；只应由用户
     *  主动操作触发，不用于定时或后台任务。
     *
     *  与 ctx.agent.start 的分工:那个是插件自有的后台轮次(事件只回插件,
     *  不进聊天);这个就是「像用户自己发了一条」。需要用户看得见、随时
     *  能接管/停止的轮次用本方法。
     *
     *  spawn 成功后 resolve { runId, sessionId }(引擎稍后才 announce
     *  sessionId 时为 null);轮次终止经 plugin-run://<pluginId> 事件回执:
     *  { runId, sessionId, engine, workspacePath, kind: "done" | "error", error }。
     *  被用户/插件中断的轮次同样以 done 收尾。 */
    startRun(def: {
      /** 0.3.26 起：续接已有原生会话；省略或 null 时创建新会话。
       * 引擎与工作区必须匹配；正在运行或加载、目标不存在、历史读取失败时拒绝，
       * 不创建替代会话。宿主切回聊天并恢复历史后发送，沿用会话的模型、渠道与推理强度，
       * 忽略本轮 model / effort / providerId 覆盖。续接只应由用户主动操作触发，
       * 不应用于定时或后台任务，以免切走用户当前画面。 */
      sessionId?: string | null;
      engine: string;
      prompt: string;
      /** 会话所属工作区路径(如某个 worktree)。 */
      workspacePath: string;
      /** 本轮模型 id(ctx.agent.catalog 的 models[].id)。 */
      model?: string | null;
      /** 本轮推理强度(catalog 的 efforts 里的一档)。 */
      effort?: string | null;
      /** 本轮渠道 id(catalog 的 providers[].id)。 */
      providerId?: string | null;
    }): Promise<{ runId: string; sessionId: string | null }>;
    /** 停止本插件通过 startRun 启动的在跑轮次（等价于聊天里的停止按钮）。
     *  省略 sessionId 或传 null 时，停止本插件在该引擎与工作区下的全部在跑轮次；
     *  提供 ID 时去除首尾空白并停止匹配的会话，拒绝空白 ID。
     *  尚未获得原生会话 ID 时按轮次 ID 停止。无匹配轮次时拒绝。 */
    interruptRun(def: {
      engine: string;
      workspacePath: string;
      sessionId?: string | null;
    }): Promise<void>;
    registerSource(def: {
      /** 源 id,插件内唯一;同 id 重复登记覆盖(热重载语义)。 */
      id: string;
      list: () => Promise<ExternalSessionRow[]>;
    }): Disposer;
  };
  /** 主窗口访问（权限 host:window，SDK 0.3.19；宿主 ≥ 1.0.10）。物理像素坐标；
   *  设置 bounds 只允许普通态且必须保留在连接的屏幕内。微信采样在 Windows
   *  按 Weixin.exe/WeChat.exe 进程名识别，其他平台返回 Unsupported。 */
  window: {
    getState(): Promise<PluginWindowSnapshot>;
    setNormalBounds(bounds: PluginWindowBounds): Promise<PluginWindowSnapshot>;
    sampleWechat(): Promise<PluginWechatWindow>;
  };
  /** 权威宿主模型目录（权限 host:models，SDK 0.3.19；宿主 ≥ 1.0.10）。
   *  返回 engine/model 的公开字段与 authoritative/remote 标志，不返回密钥、
   *  token 或完整 provider 配置。 */
  models: {
    listEngines(): Promise<PluginEngineInfo[]>;
    listEngineModels(engine: string, workspace?: string): Promise<PluginEngineCatalog>;
    /** 仅 refreshProviders=true 才联网；调用方必须绑定显式用户动作。 */
    catalog(options?: {
      workspace?: string;
      refreshProviders?: boolean;
    }): Promise<PluginModelCatalogResult>;
  };
  /** 本机用量统计（权限 `usage.read`，0.3.25 起）。数据由宿主从各 CLI 的会话
   *  日志计算，不上传。refresh 增量读取新内容；rescan 从头重读磁盘上全部日志
   *  （进度经 onScanProgress），已被 CLI 清理的旧日志对应的用量保留不丢，
   *  60 秒内重复调用会被拒绝。updatePrices 下载公开价格表（LiteLLM），应只在
   *  用户开启自动更新或显式操作时调用；10 分钟内重复调用直接返回当前价格表。
   *  宿主在插件首次调用后才开始后台扫描，约 10 分钟无调用即停止。 */
  usage: {
    query(query: UsageStatsQuery): Promise<UsageStatsResult>;
    sources(): Promise<UsageSourceStatus[]>;
    refresh(): Promise<UsageScanSummary>;
    rescan(): Promise<UsageScanSummary>;
    prices(): Promise<UsagePriceInfo>;
    updatePrices(): Promise<UsagePriceInfo>;
    onChange(cb: (event: { scannedAt: number }) => void): Disposer;
    onScanProgress(cb: (progress: UsageScanProgress) => void): Disposer;
  };
  /** 订阅限额（权限 `limits.read`，0.3.25 起）。缺省查询全部平台；宿主缓存
   *  60 秒，refresh 跳过缓存但 20 秒内重复刷新仍复用上次结果，并遵守 429
   *  退避。 */
  limits: {
    get(options?: {
      providers?: UsageLimitProviderId[];
      refresh?: boolean;
    }): Promise<UsageLimitsResult>;
  };
  /** Agent 轮次（权限 `agent`，0.3.13 起）：经宿主引擎管线拉起 agent
   *  进程——渠道注入、进程注册与聊天发送同构。事件经 `agent://<pluginId>`
   *  总线话题推送（ctx.events.on 订阅）。桌面专属。 */
  agent: {
    catalog(workspacePath: string): Promise<PluginAgentCatalogEntry[]>;
    start(def: {
      engine: string;
      prompt: string;
      workspacePath: string;
      model?: string;
      providerId?: string;
      sessionId?: string;
      readOnly?: boolean;
      requestId?: string;
    }): Promise<{ runId: string; sessionId: string | null }>;
    interrupt(runId: string): Promise<boolean>;
  };
  /** 向本机「设置 → MCP 服务」开放工具（权限 `mcp:tool`，0.3.28 起）：
   *  用户开着 MCP 服务时，连上的外部应用（如 Nengyong Bot）能列出并调用
   *  它们，对外名为 `<pluginId>__<key>`。工具在桌面窗口里执行；同一 key
   *  重新注册即覆盖，插件卸载时自动撤下。 */
  mcp: {
    registerTool(def: PluginMcpToolDef): Disposer;
  };
  bridge: {
    /** 通用能力出口（0.3.0 起；旧的 `cmd:<command>` 逐命令授权机制已删除）。
     *  仅四条命令，`pluginId` 由宿主自动注入（插件无需也不能传）：
     *
     *  - `plugin_http_request` `{ method, url, headers?, body? }` →
     *    `{ status, body }`：url 限 http/https，host(+端口) 须命中 manifest 的
     *    `network:<host>` / `network:<host>:<port>` / `network:<host>:<a>-<b>` 授权
     *    （形状与放行规则以 spec/permissions.json 为准）。
     *  - `plugin_exec_run` `{ bin, args, env?, timeoutMs? }` →
     *    `{ code, stdout, stderr }`：bin 须命中 `exec:<bin>` 授权（裸名，无路径）。
     *  - `plugin_exec_spawn` `{ bin, args, env?, lifecycle? }` → void：
     *    同授权；成功时 resolve 为 void（Rust 返回 ()），失败 reject。
     *    lifecycle 缺省 "detached"（用户级服务，活过插件）；"plugin" =
     *    附属进程，宿主跟踪，插件禁用/卸载时自动 kill。
     *  - `plugin_exec_kill` `{}` → `{ killed: number }`：kill 本插件全部
     *    lifecycle="plugin" 子进程（配置变更改名重启用；需任意 exec: 授权）。
     *
     *  授权未命中的调用在 JS 侧即 reject（不打 IPC）；Rust 侧对授权与插件
     *  启用态另有强制（纵深防御）。 */
    invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
  };
  host: {
    appVersion: string;
    /** 宿主实现的 SDK 版本（= @ccgui/plugin-sdk version）。 */
    sdkVersion: string;
    locale: string;
    /** Web 客户端为 true；上述桌面独占桥命令在那里不可用。 */
    isWeb: boolean;
  };
}
