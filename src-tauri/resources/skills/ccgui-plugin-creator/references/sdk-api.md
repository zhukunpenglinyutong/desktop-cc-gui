<!-- 由 src/features/plugins/skill/creator-skill-docs.ts 从源码生成，请勿手改。 -->
<!-- 重新生成：pnpm plugin-skill:docs（测试 creator-skill-docs.test.ts 会断言本文件与源码一致）。 -->

# CC GUI 插件 SDK 参考（SDK 0.3.28）

本文件由脚本从 `packages/plugin-sdk`（公共契约）与宿主运行时（权限门禁）派生，属于 `ccgui-plugin-creator` skill。
字段、方法、权限以本文件为准：**文中没有的 API 一律视为不存在**，不要凭记忆猜测方法名或权限名。

## manifest.json 字段

```ts
export default function activate(ctx: PluginContext): void | (() => void) {
  …
}
```

返回值（可选）是卸载清理函数：卸载时先跑它，再按注册顺序逆序执行所有 Disposer；插件不需要（也不应该）自己保存 Disposer 列表。

| 字段 | 类型 | 必填 | 说明 |
|---|---|---|---|
| `id` | `string` | 必填 | — |
| `name` | `string` | 必填 | — |
| `version` | `string` | 必填 | Semver 三段（x.y.z）。 |
| `minAppVersion`? | `string` | 可选 | 要求的宿主最低版本。 |
| `sdkVersion`? | `string` | 可选 | 要求的 SDK 版本区间（"^0.4" / "~0.4.0" / ">=0.4.0" / 精确 / "*"）。 缺省 = "*"（不校验）。宿主 SDK 不满足时插件进入 incompatible 态。 |
| `author`? | `string` | 可选 | — |
| `description`? | `string` | 可选 | — |
| `tier` | `PluginTier` | 必填 | — |
| `permissions` | `string[]` | 必填 | 基座权限与 `network:`/`exec:` 授权；全集与形状规则见 spec/permissions.json（单一事实源）。`network:none` 是基座权限 （声明无网络），永远不是授权。 |
| `contributes`? | `{ themes?: { name?: string; tokens: { light?: Record<string, string>; dark?: Record<string, string> } }[]; i18n?: { lang: string; ns?: string; resources: Record<string, unknown> }[]; statusBarItems?: { key?: string; text: string }[]; commands?: { key: string; title: string; emits?: string }[] }` | 可选 | — |
| `configSchema`? | `JsonSchemaObject` | 可选 | JSON Schema object; the settings UI auto-renders a config form. |
| `icon`? | `string` | 可选 | 市场展示用的方形图标：仓库内相对路径（推荐放 `docs/`，如 `docs/icon.png`）或绝对 https URL。缺省 = 市场用插件名首字母瓷砖。 面板页签没注册 `icon` 时也回落到它：市场安装会把索引品牌图按相对路径 落到插件目录（发布包无需内含图片文件），绝对 URL 直接联网加载。 |
| `screenshots`? | `string[]` | 可选 | 市场详情页的效果图：仓库内相对路径或绝对 https URL，≤ 5 张，按数组 顺序展示。缺省 = 详情页不渲染图集。图片在插件仓库默认分支上按路径读取， 换图无需发版。 |

字段取值规则（`id` 命名、`version` 与 Release tag 的关系、`tier` 取值、`configSchema` 渲染范围、`contributes` 声明式能力）见 `references/development-guide.md` §5 与 §8。

### 版本握手

- `sdkVersion` 接受：`"*"`、精确 `"0.3.13"`、`"^0.3"`、`"~0.3.0"`、`">=0.3.0"`；其余写法一律不满足（插件进入 incompatible 态，宿主不会静默放行）。
- 运行时自检用 `ctx.host.sdkVersion` / `ctx.host.appVersion`；`minAppVersion` 由宿主在加载前比对。

## 扩展点与所需权限

声明式能力写进 manifest 的 `contributes`（Tier-0，零 JS）；下表是 JS 插件的注册入口。
**权限列不是建议**：manifest `permissions` 没声明对应权限时，调用会抛错（`used <capability> without declaring it`）——先声明权限，再写代码。

| 入口 | 权限 | 说明 |
|---|---|---|
| `ctx.hooks.registerSessionHooks` | `session.lifecycle.read` | — |
| `ctx.hooks.registerTurnHooks` | `runtime.events.read`（`prompt.contribute.internal` 按需） | — |
| `ctx.hooks.registerRuntimeSwitchHooks` | `runtime.switch.observe` | — |
| `ctx.workspace.getMetadata` | `workspace.metadata.read` | Stable host-registered workspace identity for the active path. |
| `ctx.documentStorage.getLocation` | `plugin.storage` | — |
| `ctx.documentStorage.selectLocation` | `plugin.storage` | Selecting custom opens the host directory picker. |
| `ctx.documentStorage.readText` | `plugin.storage` | — |
| `ctx.documentStorage.writeTextAtomic` | `plugin.storage` | expectedVersion=null requires the document not to exist. |
| `ctx.documentStorage.remove` | `plugin.storage` | Delete a document. Pass the opaque version from the last read to make the delete conditional (CAS); omit it (or pass null) to delete unconditionally. A stale version rejects with a conflict and leaves the newer document in place. |
| `ctx.documentStorage.list` | `plugin.storage` | — |
| `ctx.assets.bundleUrl` | `assets:bundle` | Bundled resource URL; requires assets:bundle. |
| `ctx.assets.documentUrl` | `plugin.storage` | Resource under the current documentStorage root; requires plugin.storage. |
| `ctx.assets.grantDirectory` | `assets:directory` | Call from a user action, never activation: opens the host directory chooser. Cancellation rejects. Requires assets:directory. |
| `ctx.assets.grantFile` | `assets:directory` | Call from a user action, never activation: selects a file and grants its parent directory. Cancellation resolves null without granting access. Requires assets:directory. |
| `ctx.assets.listDirectories` | `assets:directory` | — |
| `ctx.assets.revokeDirectory` | `assets:directory` | — |
| `ctx.assets.directoryUrl` | `assets:directory` | Resource in a directory granted to this plugin; requires assets:directory. Paths use forward slashes and are relative to the directory root. |
| `ctx.ui.registerConversationMode` | `ui:conversation-mode` | — |
| `ctx.ui.registerSettingsSection` | `ui:settings-section` | — |
| `ctx.ui.registerAddMenuRow` | `ui:add-menu` | — |
| `ctx.ui.registerComposerSlot` | `ui:composer-status` | Extra control rendered beside a composer slot's builtin control (plan §4.2 #2). Permission `ui:composer-status` (shared with registerComposerStatusItem — both gate on the same composer-area grant; there is no separate `ui:composer` permission). |
| `ctx.ui.registerPanelTab` | `ui:panel-tab` | Chat right-panel tab (plan §4.2 #4); renders with the active workspace path. The strip renders plugin tabs icon-only, so `icon` is the visible identity — without one the tab falls back to the plugin's artwork / letter tile, and the label stays a title/accessible name. |
| `ctx.ui.registerStatusBarItem` | `ui:status-bar` | App status-bar chip (plan §4.2 #8). |
| `ctx.ui.registerComposerStatusItem` | `ui:composer-status` | Composer status-row chip (permission `ui:composer-status`, 0.3.9): renders in the composer's status row (branch/context meter row), left group after the branch switcher. |
| `ctx.ui.registerOverlay` | `ui:overlay` | Persistent viewport mount; requires ui:overlay. The plugin controls placement and opts interactive children into pointer-events: auto. |
| `ctx.ui.registerCommand` | `ui:command` | Command palette entry (plan §4.2 #9). |
| `ctx.ui.registerFileLinkMenuItem` | `ui:file-link-menu` | Chat file-link actions before the external editor (0.3.23). Permission: ui:file-link-menu. run receives a non-null resolvedPath for the clicked link, never the currently active editor's file. label/visible run on every menu open and see the clicked path. |
| `ctx.ui.registerSessionMenuItem` | `ui:session-menu` | Sidebar session right-click menu row (permission `ui:session-menu`, 0.3.5 起)。`run` 收到打开菜单的会话 `{ engine, sessionId }`。 |
| `ctx.ui.openSettings` | `ui:settings-section` | 跳转到本插件的设置页（权限 `ui:settings-section`，0.3.6 起）。 `key` 对应 registerSettingsSection 的子 key，省略时打开主 section； 供状态栏 chip、面板按钮等做深链入口。 |
| `ctx.ui.registerMarkdownRenderer` | `ui:markdown` | Markdown pipeline additions, merged over host defaults (plan §4.2 #5). |
| `ctx.ui.registerPage` | `ui:page` | Overlay page at `#/p/<id>` (plan §4.2 #10). |
| `ctx.ui.registerTimelineRowRenderer` | `ui:timeline-row` | Renderer for a plugin-defined chat timeline row kind (plan §4.2 #5). The row payload is plugin-defined and typed loosely — blob bundles can't share the host's TimelineRow type identity. |
| `ctx.ui.registerWorkspaceMenuItem` | `ui:workspace-menu` | Sidebar workspace row context-menu entry. |
| `ctx.ui.registerSidebarNav` | `ui:sidebar-entry` | Home sidebar nav entry under the builtin 自动化 row (permission `ui:sidebar-entry`, 0.3.12). `onOpen` usually opens the plugin's center tab via openCenterTab. `badge` (0.3.22) is an optional trailing count pill, re-evaluated every render; re-registering the same key refreshes it. |
| `ctx.ui.registerWorktreeBadges` | `ui:worktree-badge` | Sidebar worktree-row badges (permission `ui:worktree-badge`, 0.3.22): push labels onto the "WORKTREES" child rows. `set`/`clear` need only `ui:worktree-badge`; `list`/`onChange` also need `host:workspace` and throw a readable error without it. Shapes — target `{ workspaceId, parentWorkspaceId, path, branch, prNumber: number \| null }`, badge `{ label, tone, tooltip? }`. Rendering rules: at most 2 badges per row (sorted by `order`, then registration order); `tone` outside "neutral" \| "blue" \| "cyan" \| "green" \| "lime" \| "yellow" \| "rose" \| "purple" falls back to "neutral"; `label` is trimmed then truncated to 6 code points (empty = no badge); `tooltip` is plain text truncated to 300. `onClick` runs in the plugin context and never expands the sidebar row. Unload (or `dispose()`) clears this plugin's badges and subscriptions. |
| `ctx.ui.registerCenterTab` | `ui:center-tab` | Center-area tab definition (permission `ui:center-tab`, 0.3.12): renders in the center tab strip like session/file/browser tabs. Opening goes through openCenterTab; multiple keys = multiple tabs. |
| `ctx.ui.openCenterTab` | `ui:center-tab` | Open (or focus) one of this plugin's registered center tabs (permission `ui:center-tab`, 0.3.12). Throws when the tab was never registered — open failures must be visible, not silent. |
| `ctx.theme.injectCss` | `theme` | Inject a stylesheet scoped to this plugin; removed on unload. Rejects remote references (`@import`, `url(http…)`): plugins must be self-contained (plan §8 gate rules). |
| `ctx.theme.setTokens` | `theme` | Shorthand for BoardUI token overrides: keys must be `--*` custom properties; emits `:root {…}` and `.dark {…}` blocks. |
| `ctx.i18n.addBundle` | `i18n` | — |
| `ctx.storage.set` | `storage` | — |
| `ctx.storage.delete` | `storage` | — |
| `ctx.events.on` | `events` | — |
| `ctx.events.emit` | `events` | — |
| `ctx.composer.setDraft` | `composer:draft` | — |
| `ctx.workspaces.add` | `host:workspace`（`host:workspace:remote` 按需） | — |
| `ctx.workspaces.list` | `host:workspace` | 侧栏工作区快照（只读；权限 `host:workspace`，0.3.16 起）。 worktree 子行额外带 `worktree: { branch, prNumber? }` 只读投影 （0.3.17 起），用来把 PR 绑到本地 worktree；字段定义见 `PluginWorkspaceRow`，`meta` 本体仍不输出。 |
| `ctx.worktrees.create` | `host:worktree` | — |
| `ctx.worktrees.remove` | `host:worktree` | 删除本地 worktree（权限 `host:worktree`，0.3.19 起）：走宿主侧栏 的删除流程——`git worktree remove`（可选删分支）+ 注销侧栏/终端 登记。reject 的 message 形如 "<errorKind>: <detail>"（errorKind 与 创建同一套分类，另有 not_found / remove_failed）。resolve 带非致命 尾巴：`orphanDirectory`（目录没能删掉）、`branchKeptReason` （"checked_out_elsewhere" \| "unknown"；null = 分支已删或未要求删）。 |
| `ctx.sessions.selectSession` | `host:session` | — |
| `ctx.sessions.refresh` | `host:session` | 请求宿主立即刷新会话目录（侧栏/标签页），0.3.7 起。 插件绕过宿主直写会话数据（如 sqlite custom_title、转录 title 行）后 调用——否则变更要等用户手动同步或下次常规刷新才可见。 |
| `ctx.sessions.setEffort` | `host:session` | 修改已有会话的 effort 档位，0.3.10 起。直写宿主会话状态并持久化 （等价于用户在会话内切换档位，refreshSessions 不会回滚）。未知会话 或空 effort 以 rejection 失败——不会创建幽灵会话条目。 |
| `ctx.sessions.startRun` | `host:session` | 把一个 AI 轮次跑成**宿主聊天会话**（0.3.18 起，权限 `host:session`）： 会话立刻出现在侧栏（带运行中状态，不需要手动同步），打开就是实时 流式输出；停止既能在聊天里点，也能用 `interruptRun`。会话挂在 `workspacePath` 工作区下；新建轮次可覆盖模型/强度/渠道，不动用户的 全局默认，续接轮次沿用已有会话的选择。 续接忽略 model / effort / providerId 覆盖，并切回该会话；只应由用户 主动操作触发，不用于定时或后台任务。 与 `ctx.agent.start` 的分工：那个是插件自有的后台轮次（事件只回 插件，不进聊天）；这个就是「像用户自己发了一条」。需要用户看得见、 随时能接管/停止的轮次用本方法。 spawn 成功后 resolve `{ runId, sessionId }`（引擎稍后才 announce sessionId 时为 null）；轮次终止经 `plugin-run://<pluginId>` 事件回执： `{ runId, sessionId, engine, workspacePath, kind: "done" \| "error", error }`。 被用户/插件中断的轮次同样以 `done` 收尾。 |
| `ctx.sessions.interruptRun` | `host:session` | 停止本插件通过 `startRun` 启动的在跑轮次（等价于聊天里的停止按钮）。 省略 sessionId 或传 null 时，停止本插件在该引擎与工作区下的全部在跑轮次； 提供 ID 时去除首尾空白并停止匹配的会话，拒绝空白 ID。 尚未获得原生会话 ID 时按轮次 ID 停止。无匹配轮次时拒绝。 |
| `ctx.sessions.registerSource` | `host:session` | — |
| `ctx.window.getState` | `host:window` | — |
| `ctx.window.setNormalBounds` | `host:window` | — |
| `ctx.window.sampleWechat` | `host:window` | — |
| `ctx.models.listEngines` | `host:models` | — |
| `ctx.models.listEngineModels` | `host:models` | — |
| `ctx.models.catalog` | `host:models` | Aggregated safe catalog. Provider endpoints are contacted only when refreshProviders is true (must be tied to an explicit user action). |
| `ctx.agent.catalog` | `agent` | — |
| `ctx.agent.start` | `agent` | 启动一个 agent 轮次；返回的 runId 用于事件过滤与 interrupt。 |
| `ctx.agent.interrupt` | `agent` | 中断本插件启动的 run（run id 属主前缀由宿主强制）。 |
| `ctx.mcp.registerTool` | `mcp:tool` | — |

## PluginContext 完整签名

以下签名与 `@ccgui/plugin-sdk` 源码逐字对应（类型已收成一行）。

### ctx.hooks

```ts
hooks: {
  /** 权限：session.lifecycle.read */
  registerSessionHooks(hooks: SessionHooks): Disposer;
  /** 权限：runtime.events.read、prompt.contribute.internal */
  registerTurnHooks(hooks: TurnHooks): Disposer;
  /** 权限：runtime.switch.observe */
  registerRuntimeSwitchHooks(hooks: RuntimeSwitchHooks): Disposer;
}
```

### ctx.workspace

```ts
workspace: {
  /** 权限：workspace.metadata.read */
  getMetadata(): Promise<WorkspaceMetadata>;
}
```

### ctx.documentStorage

Isolated CAS text storage rooted under plugin-data/<plugin-id>.

```ts
export interface ResolvedDocumentStorageLocation {
  kind: DocumentStorageLocationKind;
  path: string;
}

export type DocumentStorageLocationKind = "data" | "program" | "custom";

export interface DocumentReadResult {
  content: string;
  /** Opaque compare-and-swap token. */
  version: string;
}

export interface DocumentWriteResult {
  /** Opaque token to use as expectedVersion for the next write. */
  version: string;
}
```

```ts
documentStorage: {
  /** 权限：plugin.storage */
  getLocation(): Promise<ResolvedDocumentStorageLocation>;
  /** 权限：plugin.storage */
  selectLocation(kind: DocumentStorageLocationKind): Promise<ResolvedDocumentStorageLocation>;
  /** 权限：plugin.storage */
  readText(relativePath: string): Promise<DocumentReadResult | null>;
  /** 权限：plugin.storage */
  writeTextAtomic(relativePath: string, content: string, expectedVersion: string | null): Promise<DocumentWriteResult>;
  /** 权限：plugin.storage */
  remove(relativePath: string, expectedVersion?: string | null): Promise<void>;
  /** 权限：plugin.storage */
  list(prefix?: string): Promise<string[]>;
}
```

### ctx.assets

```ts
export interface AssetDirectoryGrant {
  grantId: string;
  /** Canonical host filesystem path, for display and revealPath. */
  path: string;
}

export interface AssetFilePickerOptions {
  title?: string;
  filters?: { name: string; extensions: string[] }[];
}

export interface AssetFileGrant extends AssetDirectoryGrant {
  /** Selected filename relative to the granted parent directory. */
  relativePath: string;
}
```

```ts
assets: {
  /** 权限：assets:bundle */
  bundleUrl(relativePath: string): string;
  /** 权限：plugin.storage */
  documentUrl(relativePath: string): string;
  remoteUrl(url: string): string;
  /** 权限：assets:directory */
  grantDirectory(): Promise<AssetDirectoryGrant>;
  /** 权限：assets:directory */
  grantFile(options?: AssetFilePickerOptions): Promise<AssetFileGrant | null>;
  /** 权限：assets:directory */
  listDirectories(): Promise<AssetDirectoryGrant[]>;
  /** 权限：assets:directory */
  revokeDirectory(grantId: string): Promise<void>;
  /** 权限：assets:directory */
  directoryUrl(grantId: string, relativePath: string): string;
}
```

### ctx.shell

```ts
shell: {
  revealPath(path: string): Promise<void>;
}
```

### ctx.ui

```ts
ui: {
  /** 权限：ui:conversation-mode */
  registerConversationMode(def: { key?: string; label(): string; component: ComponentType<PluginConversationProps> }): Disposer;
  /** 权限：ui:settings-section */
  registerSettingsSection(def: { key?: string; label(): string; icon?: ComponentType<{ className?: string }>; component: ComponentType }): Disposer;
  /** 权限：ui:add-menu */
  registerAddMenuRow(def: { key?: string; label(): string; description?(): string; icon?: ComponentType<{ className?: string }>; onSelect(): void }): Disposer;
  /** 权限：ui:composer-status */
  registerComposerSlot(def: { slot: ComposerSlotId; key?: string; component: ComponentType; order?: number }): Disposer;
  /** 权限：ui:panel-tab */
  registerPanelTab(def: { key?: string; label(): string; icon?: ComponentType<{ className?: string }>; component: ComponentType<{ workspacePath: string }>; order?: number }): Disposer;
  /** 权限：ui:status-bar */
  registerStatusBarItem(def: { key?: string; component: ComponentType; order?: number; zone?: "start" | "end" }): Disposer;
  /** 权限：ui:composer-status */
  registerComposerStatusItem(def: { key?: string; component: ComponentType; order?: number }): Disposer;
  /** 权限：ui:overlay */
  registerOverlay(def: { key?: string; component: ComponentType; order?: number }): Disposer;
  /** 权限：ui:command */
  registerCommand(def: { key: string; title(): string; keywords?(): string[]; run(): void }): Disposer;
  /** 权限：ui:file-link-menu */
  registerFileLinkMenuItem(def: { key?: string; label(target: FileLinkMenuTarget): string; icon?: ComponentType<{ className?: string }>; visible?(target: FileLinkMenuTarget): boolean; run(target: FileLinkMenuTarget): void | Promise<void>; order?: number }): Disposer;
  /** 权限：ui:session-menu */
  registerSessionMenuItem(def: { key?: string; label(): string; icon?: ComponentType<{ className?: string }>; danger?: boolean; run(target: SessionMenuTarget): void }): Disposer;
  /** 权限：ui:settings-section */
  openSettings(key?: string): void;
  /** 权限：ui:markdown */
  registerMarkdownRenderer(def: { key?: string; remarkPlugins?: unknown[]; rehypePlugins?: unknown[]; components?: Record<string, unknown> }): Disposer;
  /** 权限：ui:page */
  registerPage(def: { key?: string; title(): string; component: ComponentType }): Disposer;
  /** 权限：ui:timeline-row */
  registerTimelineRowRenderer(def: { kind: string; key?: string; component: ComponentType<{ row: { kind: string } }> }): Disposer;
  /** 权限：ui:workspace-menu */
  registerWorkspaceMenuItem(def: { key?: string; label(ctx: { workspaceId: string; archived: boolean }): WorkspaceMenuLabelValue; icon?: ComponentType<{ className?: string }>; visible?(ctx: { workspaceId: string; archived: boolean }): boolean; onSelect(ctx: { workspaceId: string; archived: boolean }): void; order?: number }): Disposer;
  /** 权限：ui:sidebar-entry */
  registerSidebarNav(def: { key?: string; label(): string; icon?: ComponentType<{ className?: string }>; order?: number; badge?(): string | number | null; onOpen(): void }): Disposer;
  /** 权限：ui:worktree-badge */
  registerWorktreeBadges(def: { key?: string; order?: number; onClick?(target: WorktreeBadgeTarget): void }): WorktreeBadgeHandle;
  /** 权限：ui:center-tab */
  registerCenterTab(def: { key?: string; title(): string; icon?: ComponentType<{ className?: string }>; component: ComponentType; order?: number }): Disposer;
  /** 权限：ui:center-tab */
  openCenterTab(key?: string): void;
}
```

### ctx.theme

```ts
theme: {
  /** 权限：theme */
  injectCss(css: string): Disposer;
  /** 权限：theme */
  setTokens(tokens: { light?: Record<string, string>; dark?: Record<string, string> }): Disposer;
}
```

### ctx.i18n

```ts
i18n: {
  /** 权限：i18n */
  addBundle(lang: string, ns: string, resources: Record<string, unknown>): Disposer;
}
```

### ctx.storage

```ts
storage: {
  get<T>(key: string): Promise<T | null>;
  /** 权限：storage */
  set(key: string, value: unknown): Promise<void>;
  /** 权限：storage */
  delete(key: string): Promise<void>;
}
```

### ctx.events

```ts
events: {
  /** 权限：events */
  on(topic: string, cb: (data: unknown) => void): Disposer;
  /** 权限：events */
  emit(topic: string, data: unknown): void;
}
```

### ctx.composer

聊天输入框（composer）草稿写入（权限 `composer:draft`，0.3.2 起）。 写入即替换当前活动会话的草稿；不触发发送——发送永远是用户动作。

```ts
composer: {
  /** 权限：composer:draft */
  setDraft(text: string): void;
}
```

### ctx.workspaces

工作区登记与读取（权限 `host:workspace`，0.3.3 起； `list` 0.3.16 起）。把任意路径登记为侧栏工作区——不要求本机存在该 目录（如经 ssh 管理的远程机/WSL 发行版内路径）。`meta` 透传存储在 宿主工作区行上，形状由写入方与消费方约定。 `list` 返回侧栏当前的工作区行（含 worktree 子行，`kind` 区分）。它是 *只读快照**：不含 `meta`（远程/其它插件写入的私有载荷）、不含分组 定义，只给插件做「按本机工作区解析仓库/路径」这类用途。需要跟随宿主 变更时重新调用，宿主不为插件广播工作区变更事件。 `meta` 携带 `wsl` 键（远程工作区，宿主引擎经 ssh 把会话流量导到 meta.wsl 指定的主机与发行版）需要额外权限 `host:workspace:remote` （0.3.4 起）——这等效于出网 + 远程执行导向，远超登记一行侧栏数据。 信任权衡：远程通道首连采用 StrictHostKeyChecking=accept-new （首连自动记录 host key，之后变更才拒绝），插件作者应知晓这是 TOFU 而非严格 pinning。

```ts
workspaces: {
  /** 权限：host:workspace、host:workspace:remote */
  add(path: string, meta?: Record<string, unknown>): Promise<void>;
  /** 权限：host:workspace */
  list(): Promise<PluginWorkspaceRow[]>;
}
```

### ctx.worktrees

Worktree 创建（权限 `host:worktree`，0.3.17 起）：经宿主「新建 Worktree」 管线（validate → fetch → add → register）创建，宿主侧栏出现同一份进度 行与取消/重试语义；成功后 worktree 以 `kind="worktree"` 登记进侧栏 （父行是 `parentWorkspaceId` 对应的工作区），resolve 已注册的路径。 `prNumber` 存在时 fetch `pull/<n>/head` 再检出；`existingBranch` 表示 `branch` 是已存在的本地分支（检出而非新建）。路径缺省 = 宿主默认布局 `<仓库同级>/<仓库名>-worktrees/<branch>`。 失败/取消以 `Error` reject，message 形如 `"<errorKind>: <detail>"` （kind 与宿主错误分类一致：not_a_repo / repo_open_failed / invalid_branch / branch_not_found / branch_exists / branch_checked_out / dir_exists / pr_not_found / fetch_failed / register_failed / sparse_checkout_empty / canceled / unknown），插件据此给用户可读文案。 `repo_open_failed` = 仓库存在但打不开（如属主校验拒绝），detail 以 `GIT_UNSAFE_REPO:` / `GIT_OPEN_FAILED:` 开头并带原因。

```ts
worktrees: {
  /** 权限：host:worktree */
  create(def: { repoPath: string; parentWorkspaceId: string; branch: string; baseRef?: string | null; prNumber?: number | null; prTitle?: string | null; prUrl?: string | null; existingBranch?: boolean }): Promise<{ worktreePath: string }>;
  /** 权限：host:worktree */
  remove(def: { repoPath: string; worktreePath: string; branch?: string | null; deleteBranch?: boolean }): Promise<{ orphanDirectory: boolean; branchKeptReason: string | null }>;
}
```

### ctx.sessions

会话打开 + 外部会话源(权限 `host:session`;selectSession 0.3.3 起, registerSource 0.3.4 起)。registerSource:登记异步会话源,宿主在会话 目录刷新(init/refreshSessions/rescan)时调用 `list()` 并把行合并进 侧栏列表——本机扫描结果优先,同 engine/sessionId/workspacePath 的外部 行被丢弃。返回 Disposer,插件卸载时自动注销。

```ts
sessions: {
  supportsResume: boolean;
  /** 权限：host:session */
  selectSession(engine: string, sessionId: string, workspacePath: string): Promise<void>;
  /** 权限：host:session */
  refresh(): Promise<void>;
  /** 权限：host:session */
  setEffort(engine: string, sessionId: string, workspacePath: string, effort: string): Promise<void>;
  /** 权限：host:session */
  startRun(def: { sessionId?: string | null; engine: string; prompt: string; workspacePath: string; model?: string | null; effort?: string | null; providerId?: string | null }): Promise<{ runId: string; sessionId: string | null }>;
  /** 权限：host:session */
  interruptRun(def: { engine: string; workspacePath: string; sessionId?: string | null }): Promise<void>;
  /** 权限：host:session */
  registerSource(def: { id: string; list(): Promise<ExternalSessionRow[]> }): Disposer;
}
```

### ctx.window

主窗口访问（权限 `host:window`，0.3.19 起）。坐标与尺寸均为物理像素； setNormalBounds 仅接受普通态窗口，并要求至少 64x64 像素落在当前任一屏幕。 sampleWechat 在 Windows 按可执行名 Weixin.exe/WeChat.exe 采样；其他平台 以 Unsupported 拒绝，找不到以 NotFound 拒绝。

```ts
window: {
  /** 权限：host:window */
  getState(): Promise<PluginWindowSnapshot>;
  /** 权限：host:window */
  setNormalBounds(bounds: PluginWindowBounds): Promise<PluginWindowSnapshot>;
  /** 权限：host:window */
  sampleWechat(): Promise<PluginWechatWindow>;
}
```

### ctx.models

宿主模型目录（权限 `host:models`，0.3.19 起）。结果来自宿主权威 list_engines/list_engine_models，不包含 API key、token 或完整 provider 配置。 workspace 可选；远程工作区由拥有 CLI 的远程宿主/WSL 侧探测。

```ts
models: {
  /** 权限：host:models */
  listEngines(): Promise<PluginEngineInfo[]>;
  /** 权限：host:models */
  listEngineModels(engine: string, workspace?: string): Promise<PluginEngineCatalog>;
  /** 权限：host:models */
  catalog(options?: { workspace?: string; refreshProviders?: boolean }): Promise<PluginModelCatalogResult>;
}
```

### ctx.usage

本机用量统计（权限 `usage.read`，0.3.25 起）。数据由宿主从各 CLI 的会话 日志计算，不上传。refresh 增量读取新内容；rescan 从头重读磁盘上全部日志 （进度经 onScanProgress），已被 CLI 清理的旧日志对应的用量保留不丢， 60 秒内重复调用会被拒绝。updatePrices 下载公开价格表（LiteLLM），应只在 用户开启自动更新或显式操作时调用；10 分钟内重复调用直接返回当前价格表。 宿主在插件首次调用后才开始后台扫描，约 10 分钟无调用即停止。

```ts
usage: {
  query(query: UsageStatsQuery): Promise<UsageStatsResult>;
  sources(): Promise<UsageSourceStatus[]>;
  refresh(): Promise<UsageScanSummary>;
  rescan(): Promise<UsageScanSummary>;
  prices(): Promise<UsagePriceInfo>;
  updatePrices(): Promise<UsagePriceInfo>;
  onChange(cb: (event: { scannedAt: number }) => void): Disposer;
  onScanProgress(cb: (progress: UsageScanProgress) => void): Disposer;
}
```

### ctx.limits

订阅限额（权限 `limits.read`，0.3.25 起）。缺省查询全部平台；宿主缓存 60 秒，refresh 跳过缓存但 20 秒内重复刷新仍复用上次结果，并遵守 429 退避。宿主读取本机 CLI 登录前先向桌面用户列出读取位置并征求同意（仅 询问一次，可在插件详情页撤销）；未同意时 get 以 `CredentialConsentRequired: ` 开头的错误拒绝，插件应提示用户而不是 重试轰炸。

```ts
limits: {
  get(options?: { providers?: UsageLimitProviderId[]; refresh?: boolean }): Promise<UsageLimitsResult>;
}
```

### ctx.agent

Agent 轮次（权限 `agent`，0.3.13 起）：经宿主引擎管线拉起 agent 进程——渠道注入、进程注册与聊天发送同构。事件走独立的 `agent://<pluginId>` 总线话题（ctx.events.on 订阅；payload 为引擎 事件信封 { runId, sessionId, engine, seq, kind, data, ts }，kind ∈ delta | tool | usage | done | error …）。桌面专属（isWeb 下不可用的 插件要自呈现）。

```ts
agent: {
  /** 权限：agent */
  catalog(workspacePath: string): Promise<PluginAgentCatalogEntry[]>;
  /** 权限：agent */
  start(def: { engine: string; prompt: string; workspacePath: string; model?: string; providerId?: string; sessionId?: string; readOnly?: boolean; requestId?: string }): Promise<{ runId: string; sessionId: string | null }>;
  /** 权限：agent */
  interrupt(runId: string): Promise<boolean>;
}
```

### ctx.mcp

向本机「设置 → MCP 服务」开放工具（权限 `mcp:tool`，0.3.28 起）： 用户开着 MCP 服务时，连上的外部应用（如 Nengyong Bot）能列出并调用 它们，对外名为 `<pluginId>__<key>`。工具在桌面窗口里执行；同一 key 重新注册即覆盖，插件卸载时自动撤下。

```ts
mcp: {
  /** 权限：mcp:tool */
  registerTool(def: PluginMcpToolDef): Disposer;
}
```

### ctx.bridge

通用能力出口（0.3.0 起；旧的 `cmd:<command>` 逐命令授权机制已删除）。 仅下列命令，`pluginId` 由宿主自动注入（插件无需也不能传）： - `plugin_http_request` `{ method, url, headers?, body? }` → `{ status, body }`：url 限 http/https，host(+端口) 须命中 manifest 的 `network:<host>` / `network:<host>:<port>` / `network:<host>:<a>-<b>` 授权 （形状与放行规则见 spec/permissions.json）。 - `plugin_exec_run` `{ bin, args, env?, timeoutMs? }` → `{ code, stdout, stderr }`：bin 须命中 `exec:<bin>` 授权（裸名，无路径）。 子进程 PATH 由宿主注入为"插件 env 的 PATH（如有，保持优先）+ 宿主 CLI 搜索目录（进程 PATH + 常见安装位置）"，保证 `#!/usr/bin/env node` 类 shim 能找到解释器；插件无法借 env 完全锁死 PATH。 - `plugin_exec_spawn` `{ bin, args, env?, lifecycle? }` → void： 同授权；成功时 resolve 为 void（Rust 返回 ()），失败 reject。 PATH 注入语义同 `plugin_exec_run`。 lifecycle 缺省 "detached"（用户级服务，活过插件）；"plugin" = 附属进程，宿主跟踪，插件禁用/卸载时自动 kill。 - `plugin_exec_kill` `{}` → `{ killed: number }`：kill 本插件全部 lifecycle="plugin" 子进程（配置变更改名重启用；需任意 exec: 授权）。 - `plugin_agent_start` / `plugin_agent_interrupt`（0.3.13 起）： 与 `ctx.agent` 同一能力（需 `agent` 授权）——引擎管线由宿主接管， run id 属主前缀在 Rust 侧强制。 授权未命中的调用在 JS 侧即 reject（不打 IPC）；Rust 侧对授权与插件 启用态另有强制（纵深防御）。

```ts
bridge: {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
}
```

### ctx.host

```ts
host: {
  appVersion: string;
  sdkVersion: string;
  locale: string;
  isWeb: boolean;
}
```

### 标量属性

```ts
ctx.pluginId: string;
ctx.version: string;
ctx.react: typeof React; // Shared host React instance: external bundles can't resolve bare imports, so they build host-tree components with `ctx.react.createElement`; 插件自己的子树用自带 React cre…
```

## 权限目录

`manifest.permissions` 只接受下表列出的基座权限，或形状合法的 `network:` / `exec:` 授权；未声明能力的调用会抛错，未知权限 = 安装/加载期直接拒绝。

| 权限 | 门禁的入口 |
|---|---|
| `storage` | `ctx.storage.get`、`ctx.storage.set`、`ctx.storage.delete` |
| `ui:settings-section` | `ctx.ui.registerSettingsSection`、`ctx.ui.openSettings` |
| `ui:add-menu` | `ctx.ui.registerAddMenuRow` |
| `ui:composer-status` | `ctx.ui.registerComposerSlot`、`ctx.ui.registerComposerStatusItem` |
| `ui:panel-tab` | `ctx.ui.registerPanelTab` |
| `ui:status-bar` | `ctx.ui.registerStatusBarItem` |
| `ui:overlay` | `ctx.ui.registerOverlay` |
| `ui:command` | `ctx.ui.registerCommand` |
| `ui:markdown` | `ctx.ui.registerMarkdownRenderer` |
| `ui:page` | `ctx.ui.registerPage` |
| `ui:timeline-row` | `ctx.ui.registerTimelineRowRenderer` |
| `ui:workspace-menu` | `ctx.ui.registerWorkspaceMenuItem` |
| `ui:session-menu` | `ctx.ui.registerSessionMenuItem` |
| `ui:file-link-menu` | `ctx.ui.registerFileLinkMenuItem` |
| `ui:sidebar-entry` | `ctx.ui.registerSidebarNav` |
| `ui:center-tab` | `ctx.ui.registerCenterTab`、`ctx.ui.openCenterTab` |
| `ui:conversation-mode` | `ctx.ui.registerConversationMode` |
| `ui:worktree-badge` | `ctx.ui.registerWorktreeBadges` |
| `mcp:tool` | `ctx.mcp.registerTool` |
| `agent` | `ctx.agent.catalog`、`ctx.agent.start`、`ctx.agent.interrupt` |
| `theme` | `ctx.theme.injectCss`、`ctx.theme.setTokens` |
| `i18n` | `ctx.i18n.addBundle` |
| `events` | `ctx.events.on`、`ctx.events.emit` |
| `network:none` | — |
| `composer:draft` | `ctx.composer.setDraft` |
| `host:session` | `ctx.sessions.selectSession`、`ctx.sessions.refresh`、`ctx.sessions.setEffort`、`ctx.sessions.startRun`、`ctx.sessions.interruptRun`、`ctx.sessions.registerSource` |
| `host:workspace` | `ctx.workspaces.add`、`ctx.workspaces.list` |
| `host:workspace:remote` | `ctx.workspaces.add` |
| `host:worktree` | `ctx.worktrees.create`、`ctx.worktrees.remove` |
| `host:window` | `ctx.window.getState`、`ctx.window.setNormalBounds`、`ctx.window.sampleWechat` |
| `host:models` | `ctx.models.listEngines`、`ctx.models.listEngineModels`、`ctx.models.catalog` |
| `usage.read` | — |
| `limits.read` | — |
| `session.lifecycle.read` | `ctx.hooks.registerSessionHooks` |
| `runtime.events.read` | `ctx.hooks.registerTurnHooks` |
| `runtime.switch.observe` | `ctx.hooks.registerRuntimeSwitchHooks` |
| `prompt.contribute.internal` | `ctx.hooks.registerTurnHooks` |
| `workspace.metadata.read` | `ctx.workspace.getMetadata` |
| `plugin.storage` | `ctx.documentStorage.getLocation`、`ctx.documentStorage.selectLocation`、`ctx.documentStorage.readText`、`ctx.documentStorage.writeTextAtomic`、`ctx.documentStorage.remove`、`ctx.documentStorage.list`、`ctx.assets.documentUrl` |
| `assets:bundle` | `ctx.assets.bundleUrl` |
| `assets:directory` | `ctx.assets.grantDirectory`、`ctx.assets.grantFile`、`ctx.assets.listDirectories`、`ctx.assets.revokeDirectory`、`ctx.assets.directoryUrl` |

### network: / exec: 授权形状

- `network:<host>`（任意端口）/ `network:<host>:<port>` / `network:<host>:<a>-<b>`（含端点，1–65535）。host 精确匹配（大小写不敏感，无通配、子域不命中），仅 http/https。合法示例：`network:127.0.0.1`、`network:api.example.com`、`network:EXAMPLE.com`、`network:api.example.com:8443`。
- `exec:<bin>`：裸二进制名（`^[A-Za-z0-9._-]+$`，禁路径分隔符），精确匹配、大小写敏感。
- `network:none` 是基座权限，语义为「本插件不用网络」，**不是**授权——它永远不放行任何主机。
- 出网/执行只能走 `ctx.bridge.invoke` 的命令表（下表从宿主实现提取；未列出的命令名会被 reject）：

| bridge 命令 | 需要的授权 |
|---|---|
| `plugin_http_request` | `network:<host>` 授权 |
| `plugin_exec_run`、`plugin_exec_spawn` | `exec:<bin>` 授权 |
| `plugin_exec_kill` | 任意 `exec:` 授权 |
| `plugin_agent_start`、`plugin_agent_interrupt` | `agent` |
