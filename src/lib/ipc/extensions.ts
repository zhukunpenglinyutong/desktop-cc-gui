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
