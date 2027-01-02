export interface PiTrustTarget {
  root: string;
  directoryId: string;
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
  /** For `agy`, distinguishes CLI-verified discovery (`"cli"`) from direct
   *  HTTP fallback (`"http_fallback"`). */
  source?: "cli" | "http_fallback";
  /** Machine-readable reason when `source === "http_fallback"`. */
  fallbackReason?: string;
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

export interface OfficialConfigFile {
  /** Absolute path — the pane label, and the write-back key. */
  path: string;
  /** Editor language mode: "json" | "toml". */
  format: string;
  /** Live file content; "" when absent (`exists` distinguishes). */
  content: string;
  exists: boolean;
  /** Opaque revision, including the absent-file state. */
  version: string;
}

export interface OfficialConfigDraft {
  path: string;
  content: string;
  version: string;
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
