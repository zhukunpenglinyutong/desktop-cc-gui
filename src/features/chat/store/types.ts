import type { TurnAnchor } from "@/lib/ipc";
import type { RevertPreview } from "./revert-actions";
import type { OmpServiceTier } from "@/lib/omp-service-tier";
import type {
  CodexForkChannel,
  EngineInfo,
  PlanReview,
  PlanReviewDecision,
  SessionMeta,
  Workspace,
  WorkspaceGroup,
} from "@/lib/ipc";
import type { EffortLevel } from "@/components/application/ai-chat/cli-menu";
import type { ComposerPermission } from "@/components/application/ai-chat/permission-menu";
import type { ActiveSession } from "./persistence";
import type {
  ComposerAttachmentMoves,
  ComposerAttachments,
  ComposerAttachmentsByKey,
} from "./attachments";
import type { parkSelectedBot } from "@/features/bots/selected-bot";
import type { SessionContributions } from "./session-contributions";
import type { QueueMoveDirection, SessionState } from "./stream";

/** Result of a plan-decision submit. `applied`/`conflict` come from the
 *  backend CAS (the returned record already replaced the local card);
 *  `error` keeps the card pending — a failure is never shown as approval. */
export type PlanReviewRespondResult =
  | { kind: "applied"; record: PlanReview }
  | { kind: "conflict"; record: PlanReview }
  | { kind: "error"; error: string };

/** 用户点了气泡上的编辑/撤回按钮，等着在确认框里点"确定"的那一条。
 *  `turnAnchor` 是目标消息自己这一轮的锚点（文件快照查找用），`forkAnchor`
 *  是它前一轮的锚点（Fork 截断点用）——两者跟 `revertTurn` 的参数顺序和
 *  含义一一对应，不要传反。`text`/`images` 是目标消息的原始内容，只有
 *  `mode === "edit"` 时才用得上（撤回后回填到新会话的草稿框）。 */
export interface PendingRevert {
  engine: string;
  sessionId: string;
  workspacePath: string;
  mode: "edit" | "revert";
  text: string;
  images: string[];
  turnAnchor: TurnAnchor;
  forkAnchor: TurnAnchor | null;
}

/** Per-send options carried from the composer to the spawn request. */
export interface SendOptions {
  /** 电脑操控: mount the app's computer-use driver (screenshot/input MCP
   *  server + virtual pointer overlay) for this turn. Engines that cannot
   *  mount it are refused before the send (see computer-use.ts). */
  computerUse?: boolean;
  /** ccgui 自己拦下的 `/compact`（底部按钮或内置 app 命令）：OMP 改走原生
   *  compact RPC 命令。用户自定义的同名目录命令不带这个标记，仍按普通
   *  提示词发给 CLI。 */
  nativeCompact?: boolean;
  /** Clear the submitted composer content once the assembled prompt passes validation. */
  onAccepted?: () => void;
  /** Plugin runs do not originate in the composer and must not consume its rewind draft. */
  allowRewindContext?: boolean;
  /** Plugin tasks are independent of the user's composer assistant selection. */
  includeSelectedBot?: boolean;
  /** Re-check ownership after asynchronous preparation (queue drain only). */
  isCurrent?: () => boolean;
  /** 内部：宿主能力（插件 session-run bridge）用它在 spawn 成功后拿到
   *  runId / 原生 sessionId，好把轮次回执给发起方。聊天发送不传。 */
  onStarted?: (info: { runId: string; sessionId: string | null }) => void;
}

export interface ChatStore {
  workspaces: Workspace[];
  sessions: SessionMeta[];
  /** Sources for tabs that outlive their engine's visibility in the sidebar. */
  hiddenRemoteSessions: SessionMeta[];
  /** Persisted archive identities mirrored from the backend. Engine events
   * consult this map so a late event cannot reinsert an archived row. */
  archivedSessionKeys: Record<string, true>;
  engines: EngineInfo[];
  active: ActiveSession | null;
  /** Open conversation tabs, in display order. Persisted in localStorage. */
  openTabs: ActiveSession[];
  activeEngine: string;
  /** Composer permission mode ("auto" | "manual" | "plan" | "bypass"),
   * persisted in localStorage; engines resolve unsupported modes to their
   * first supported one at send time (and the picker greys them out). */
  permission: ComposerPermission;
  /** Per-engine reasoning effort ("low" | … | "ultra"), persisted in app settings. */
  efforts: Record<string, EffortLevel>;
  ompServiceTier: OmpServiceTier;
  /** Codex Fast override; null preserves ~/.codex. */
  codexServiceTier: OmpServiceTier;
  /** Per-engine model override ("" = CLI/provider default), persisted in app settings. */
  models: Record<string, string>;
  /** Per-engine default channel (settings `current`). New chats and sessions
   *  that never recorded one fall back to this; spawn injects env, never
   *  writes the CLI's own config file. */
  providers: Record<string, string>;
  /** Max sessions listed per workspace in the sidebar, persisted in app settings. */
  threadLimit: number;
  /** Sidebar workspace groups, persisted in app settings. The assignment
   *  lives on each workspace (`Workspace.groupId`), same as the legacy app. */
  workspaceGroups: WorkspaceGroup[];
  /** Workspace id -> sidebar display alias, persisted in app settings;
   *  workspaces missing here show their folder name. */
  workspaceAliases: Record<string, string>;
  /** Ids of workspaces hidden into the sidebar's collapsible 已归档 section,
   *  persisted in app settings; records and sessions stay intact. */
  archivedWorkspaces: string[];
  /** Composer send gesture ("enter" | "cmdEnter"), persisted in app settings. */
  sendShortcut: string;
  /** Thinking-process row behavior once its thinking settles: true = auto-fold
   *  (default), false = stay expanded until the user folds it. Persisted in
   *  app settings. */
  thinkingAutoCollapse: boolean;
  thinkingDefaultCollapsed: boolean;
  /** Per-switch edit counters. A late settings read must not undo a newer click,
   *  even when the user has toggled back to the initial value. */
  thinkingAutoRevision: number;
  thinkingDefaultRevision: number;
  /** 始终显示回复明细 (设置 → 通用 → 行为): false = reveal on hover
   *  (default), true = keep completed replies' metadata visible. Persisted in
   *  app settings. */
  alwaysShowReplyDetails: boolean;
  /** 宽幕布: true = the chat content column fills its pane instead of the
   *  centered track (750px / 48rem by default). Persisted in app settings. */
  wideLayout: boolean;
  bySession: Record<string, SessionState>;
  /** Open plan approvals survive eviction from the closed-tab history cache. */
  pendingPlanReviewsByKey: Record<string, readonly PlanReview[]>;
  /** Flat sessionKey -> streaming map, written only when a flag flips. The
   * tab strip and sidebar select this instead of scanning bySession on every
   * store write (streaming deltas would otherwise re-render them per frame). */
  streamingByKey: Record<string, true>;
  /** Flat sessionKey -> retrying flag, written only on retry start/stop.
   * Keeps the sidebar out of the per-token bySession update path. */
  retryingByKey: Record<string, true>;
  /** Flat sessionKey -> 分叉在飞标记（来源会话），只在分叉开始/结束时写。
   *  分叉是点击即落盘的一次 IPC：双击会让两次调用各建一个分支，用户拿到两条
   *  看起来一样的会话。入口据此置灰成"进行中"。只管本窗口；跨客户端的并发由
   *  后端串行化（`fork_session_blocking`）。 */
  forkingByKey: Record<string, true>;
  /** Sessions with activity the user has not opened yet (sidebar green dot),
   * keyed `${engine}/${sessionId}` like the sidebar thread id. In-memory only. */
  unseen: Record<string, boolean>;
  drafts: Record<string, string>;
  /** An ordinary pending draft temporarily displaced by an edit or revert. */
  parkedPendingChats: Record<string, { tab: ActiveSession; draft?: string; attachments?: ComposerAttachments; selectedBot?: ReturnType<typeof parkSelectedBot> }>;
  /** Pending image attachments per session key. Keyed like `drafts` because a
   * single ChatConversation instance serves every session the tab strip and
   * the split panes show: attachments belong to the conversation, not to the
   * component. In-memory only (pasted-image files are swept at startup). */
  composerAttachments: ComposerAttachmentsByKey;
  /** Recent key changes of conversations (pending → native id, engine
   * retarget, no-tab composer → first chat): a picture still being saved
   * when its tab changed key lands on the new key, not the old one. */
  composerAttachmentMoves: ComposerAttachmentMoves;
  /** File-tree "+" click asking the active composer to insert an @path
   * mention; nonce re-fires for the same path. */
  pendingMention: { path: string; nonce: number } | null;
  /** Last failed store action (add/remove workspace, delete/pin/rename
   * session); surfaced as a dismissable banner in ChatPage. */
  actionError: string | null;
  initialized: boolean;
  /** Session lifecycle events already emitted for the current frontend lifetime. */
  restoredSessionKeys: Record<string, true>;
  createdSessionKeys: Record<string, true>;
  /** `persistence:"session"` internal contributions remembered per
   * (engine, nativeSessionId) scope and keyed by contribution id; re-injected
   * on every later turn of that session. Bounded; cleared with the tab or
   * session. */
  sessionContributions: SessionContributions;
  /** A never-launched tab retargeted to another runtime; consumed on first send. */
  pendingRuntimeSwitch: {
    sourceEngine: string;
    targetEngine: string;
    sourceSessionId: string | null;
    targetSessionId: string | null;
    workspacePath: string;
  } | null;

  init: () => Promise<void>;
  refreshSessions: () => Promise<void>;
  /** Re-read engines + sessions after CLI config changes (enable switch,
   * channel edits): refreshes the picker's enabled set and re-filters the
   * history list, migrating the engine pref off a disabled CLI. */
  refreshEngines: () => Promise<void>;
  refreshWorkspaces: () => Promise<void>;
  /** 登记工作区（单个 / 多个目录同一入口，侧栏「添加工作区」支持一次多选）：
   *  返回真正登记成功的路径（失败原因只留 actionError）——零工作区的
   *  「新建会话」据此取首个成功目录接着开待发会话（见 use-chat-sidebar 的
   *  handleAddWorkspace）。 */
  addWorkspaces: (paths: string[]) => Promise<string[]>;
  reorderWorkspaces: (ids: string[]) => Promise<void>;
  setWorkspacePinned: (id: string, pinned: boolean) => Promise<void>;
  removeWorkspace: (id: string) => Promise<void>;
  selectSession: (
    engine: string,
    sessionId: string,
    workspacePath: string,
  ) => Promise<void>;
  /** Re-read one native transcript without changing the active tab or composer.
   *  `onAccepted` runs once the refresh is accepted: never when the session
   *  still runs, the check fails or Stop, archive or deletion supersedes it. */
  reloadSession: (session: SessionMeta, options?: { onAccepted?: () => void }) => Promise<void>;
  /** 会话分叉：以某条历史消息为分叉点，开一个继承上下文的新会话 tab。
   *  后端**点击即落盘**（写好继承的前缀转录本并登记新会话），返回的新 tab
   *  可以直接读历史。`anchor` 省略即从来源会话末尾（完整轮次边界）分叉。 */
  forkSession: (
    engine: string,
    sessionId: string,
    workspacePath: string,
    anchor?: { userTextSha256: string; seqHint?: number; tailOccurrence?: number } | null,
    codexChannel?: CodexForkChannel,
  ) => Promise<void>;
  revertTurn: (
    engine: string, sessionId: string, workspacePath: string,
    turnAnchor: TurnAnchor, forkAnchor: TurnAnchor | null,
  ) => Promise<{ reverted: string[]; conflicts: string[] } | null>;
  pendingRevert: PendingRevert | null;
  revertPreview: RevertPreview | null;
  requestRevert: (args: PendingRevert) => Promise<void>;
  dismissPendingRevert: () => void;
  confirmPendingRevert: () => Promise<string | undefined>;
  closeTab: (
    engine: string,
    sessionId: string | null,
    workspacePath: string,
  ) => void;
  /** Activate an already-open tab without changing the tab list. */
  focusTab: (
    engine: string,
    sessionId: string | null,
    workspacePath: string,
  ) => void;
  /** Move an open tab to a new position (drag-reorder in the tab strip). */
  moveTab: (
    engine: string,
    sessionId: string | null,
    workspacePath: string,
    toIndex: number,
  ) => void;
  workspaceDefaultEngines: Record<string, string>;
  unavailableNewChat: { workspacePath: string; engine: string; onOpened?: () => void } | null;
  dismissUnavailableNewChat: () => void;
  setWorkspaceDefaultEngine: (workspaceId: string, engine: string) => Promise<void>;
  startNewChat: (workspacePath: string, engineOverride?: string, onOpened?: () => void) => void;
  setActiveEngine: (engine: string) => void;
  setPermission: (permission: ComposerPermission) => void;
  setEffort: (engine: string, effort: EffortLevel) => Promise<void>;
  setOmpServiceTier: (tier: OmpServiceTier) => Promise<void>;
  setCodexServiceTier: (tier: OmpServiceTier) => Promise<void>;
  setModel: (engine: string, model: string) => Promise<void>;
  /** Session-scoped channel. An existing conversation keeps the pick; only a
   *  pending new-chat tab also updates the engine default for the next chat. */
  setProvider: (engine: string, providerId: string) => Promise<void>;
  /** Pin several engines' models at once (startup defaulting); one settings
   * write instead of one per engine. */
  /** persist=false keeps the update session-scoped (remote-catalog resets
   *  must not rewrite the persisted default for local workspaces). */
  pinModels: (updates: Record<string, string>, persist?: boolean) => Promise<void>;
  setThreadLimit: (limit: number) => void;
  /** Create a named sidebar group; throws on empty/duplicate names. */
  createWorkspaceGroup: (name: string) => Promise<WorkspaceGroup | null>;
  /** Rename a group; throws on empty/duplicate names. */
  renameWorkspaceGroup: (id: string, name: string) => Promise<boolean>;
  /** Persist a new sidebar group order (ids in display order). */
  reorderWorkspaceGroups: (orderedIds: string[]) => Promise<void>;
  /** Delete a group; its workspaces fall back to ungrouped. */
  deleteWorkspaceGroup: (id: string) => Promise<void>;
  /** Put a workspace into a group (null = ungrouped). */
  assignWorkspaceGroup: (
    workspaceId: string,
    groupId: string | null,
  ) => Promise<void>;
  /** Set (or clear, null/empty/name-equal) the sidebar alias of a workspace. */
  setWorkspaceAlias: (
    workspaceId: string,
    alias: string | null,
  ) => Promise<void>;
  /** Save one workspace or a confirmed parent/worktree group in one write. */
  setWorkspaceArchived: (
    workspaceIds: string | readonly string[],
    archived: boolean,
  ) => Promise<void>;
  setSendShortcut: (shortcut: string) => void;
  setThinkingAutoCollapse: (autoCollapse: boolean) => void;
  setThinkingDefaultCollapsed: (collapsed: boolean) => void;
  /** 始终显示回复明细 (设置 → 通用 → 行为), persisted in app settings. */
  setAlwaysShowReplyDetails: (alwaysShow: boolean) => void;
  /** 宽幕布 (设置 → 通用 → 外观), persisted in app settings. */
  setWideLayout: (wide: boolean) => void;
  setDraft: (key: string, text: string) => void;
  /** Replace one session's pending image attachments (null = clear). */
  setComposerAttachments: (
    key: string,
    next: ComposerAttachments | null,
  ) => void;
  /** Ask the active composer to insert an @path mention at the caret. */
  requestMention: (path: string) => void;
  clearPendingMention: () => void;
  dismissActionError: () => void;
  /** Clear a session's turn/load error banner. */
  dismissSessionError: (key: string) => void;
  /** Surface a banner on a session without a send (e.g. a refused
   *  computer-use command); the composer keeps the user's draft. */
  setSessionError: (key: string, message: string) => void;
  loadEarlier: (key?: string) => Promise<void>;
  /** Refresh hidden delegation status deliveries from the latest history page. */
  refreshSubagentStatus: (key: string) => Promise<void>;
  /** Cancel retries and discard an in-flight subagent-status result. */
  cancelSubagentStatusRefresh: (key: string) => void;
  /** 仅当前发送得到成功回执且未取消时返回 true。`target` 不传时发给当前激活会话；分屏里每格带上自己的会话。 */
  send: (
    prompt: string,
    images: string[],
    options?: SendOptions,
    target?: ActiveSession | null,
  ) => Promise<boolean>;
  /** Answer a permission-denial grant card: persist the directory grant
   * (accept) or mark the card declined. */
  respondToGrant: (key: string, seq: number, accept: boolean) => Promise<void>;
  /** Native tool approvals are bound to the displayed request, never a row number. */
  respondToToolPermission: (
    key: string, runId: string, requestId: string, allow: boolean,
  ) => Promise<void>;
  /** Answer a pending AskUserQuestion card: send the picked labels (null =
   * skipped) to the parked CLI process via the control protocol. */
  respondToQuestion: (
    key: string,
    seq: number,
    answers: Record<string, string | string[]> | null,
  ) => Promise<void>;
  /** Submit a plan decision: optimistic `submitting`, then the backend CAS
   *  decides applied/conflict (expectedRevision stale = conflict, never a
   *  duplicate execution). Errors keep the revision open for a retry. */
  respondToPlanReview: (
    key: string,
    planId: string,
    expectedRevision: number,
    decision: PlanReviewDecision,
    feedback?: string,
  ) => Promise<PlanReviewRespondResult>;
  /** Reopen the approval dock for a deferred plan (its timeline card's
   *  「继续审批」), or clear the marker (null) once a decision lands. */
  resumePlanReview: (key: string, resume: string | null) => void;
  /** Re-send the session's last user message (grant card's one-click retry
   * after a directory grant takes effect on the next launch). */
  resendLastUser: (key: string) => Promise<boolean>;
  /** Enqueue a message while a turn streams (default: the active session). */
  queueMessage: (
    text: string,
    images: string[],
    options?: SendOptions,
    target?: ActiveSession | null,
  ) => void;
  /** Drop a queued message (default: the active session). */
  removeQueued: (id: string, key?: string) => void;
  editQueued: (id: string, key: string) => boolean;
  /** Move a queued message one row up or down in the queue card; directions
   *  are screen-relative, see `QueueMoveDirection`. */
  moveQueued: (id: string, direction: QueueMoveDirection, key?: string) => void;
  /** Send one queued message now: it takes the head of the queue, and a
   *  running turn is stopped so the send is not left behind it. */
  sendQueuedNow: (id: string, key?: string) => Promise<boolean>;
  /** Drop every queued message from a session (default: the active one). */
  clearQueue: (key?: string) => void;
  /** Stop the running turn (default: the active session). */
  interrupt: (target?: ActiveSession | null, runId?: string) => Promise<void>;
  archiveSession: (session: SessionMeta) => Promise<void>;
  deleteSession: (engine: string, sessionId: string, confirmed?: SessionMeta) => Promise<void>;
  pinSession: (
    engine: string,
    sessionId: string,
    pinned: boolean,
  ) => Promise<void>;
  renameSession: (
    engine: string,
    sessionId: string,
    title: string,
  ) => Promise<void>;
  /** Send /compact to compress conversation context. `trigger` records who
   *  asked: the composer action/command ("manual") or the per-session
   *  auto-compaction threshold ("threshold"). */
  compactContext: (
    key?: string,
    options?: { trigger?: "manual" | "threshold" },
  ) => Promise<void>;
  /** Re-fetch the latest token usage from session history for the current session. */
  refreshSessionUsage: (key?: string) => Promise<void>;
}
