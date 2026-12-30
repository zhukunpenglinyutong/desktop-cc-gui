import { invoke } from "../transport";
import { invokePersisted } from "./persistence";
import type {
  PluginInfo, CreatorSkillReport, MarketPlugin, FeaturedPlugin, PluginUpdate,
  PluginWorkspaceMetadata, PluginDocumentStorageLocationKind,
  PluginDocumentStorageLocationResponse, PluginDocumentReadResponse, PluginDocumentWriteResponse,
  PluginDocumentRemoveResponse,
} from "./extensions";

export const extensionsCommands = {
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
};
