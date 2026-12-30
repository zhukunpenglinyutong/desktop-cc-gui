import { invoke, isWeb } from "../transport";
import { withGrantRetry } from "../grant";
import { invokePersisted } from "./persistence";
import type {
  Message, SessionMeta, SessionPage, SessionFileDocument, EngineInfo, ComputerUsePermissionStatus,
  EngineCatalog, RunActivitySnapshot, SendResult, ForkPlan, SessionReference, TurnAnchor, TurnFilesPreview, CodexForkChannel,
} from "./conversation";
import type {
  ClipboardFileSnapshot, MessageSearchPage,
} from "./workspace";

export const conversationCommands = {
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
  /** Full parsed message list for exporting a session without timeline page
   *  truncation; remote sessions pull the transcript once instead of per page. */
  loadAllSessionMessages: (
    engine: string,
    sessionId: string,
    workspacePath?: string,
    remotePath?: string,
    options?: { includeTools: boolean; includeThinking: boolean },
    expectedFilePath?: string,
    signal?: AbortSignal,
  ) =>
    invoke<Message[]>("load_all_session_messages", {
      engine,
      sessionId,
      workspacePath: workspacePath ?? null,
      remotePath: remotePath ?? null,
      expectedFilePath,
      ...(isWeb && { ...options, chunked: true, windowed: true }),
    }, signal),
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
    anchor?: TurnAnchor | null,
    channelOrRevert?: CodexForkChannel | boolean,
  ) =>
    invoke<ForkPlan>("fork_session", {
      engine,
      sessionId,
      at: anchor ?? null,
      ...(typeof channelOrRevert === "boolean"
        ? { forRevert: channelOrRevert }
        : channelOrRevert && { codexChannel: channelOrRevert }),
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
};
