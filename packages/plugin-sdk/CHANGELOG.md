# @ccgui/plugin-sdk changelog

## 0.3.28 — 2026-12-05

- 新增权限 `mcp:tool` 与 `ctx.mcp.registerTool(def)`：插件向本机「设置 → MCP 服务」开放工具，返回 `Disposer`。用户开着 MCP 服务时，连上的外部应用（如 Nengyong Bot）在 `tools/list` 里看到它，名为 `<pluginId>__<key>`，调用由桌面窗口在插件上下文中执行。
  - `PluginMcpToolDef`：`key` 小写字母开头、只含小写字母 / 数字 / 下划线、最长 40；`description` 必填（最长 2000）；`inputSchema` 根须是 `{ type: "object" }`，缺省为不收参数；`run(args)` 的参数来自外部应用、未经校验，返回值须能 JSON 序列化，抛错以错误消息作为失败结果。不合规的 def 在注册时抛可读错误。
  - 同一 key 重新注册即覆盖；插件卸载（或调用返回的 Disposer）时撤下。设置页「开放的工具」列出插件开放的工具与来源插件。桌面专属，Web 访问端注册无效果。
  - 依赖它的插件声明 `sdkVersion: ">=0.3.28"`；旧宿主不认识 `mcp:tool`，安装时会拒绝。
- `contract-check.ts` 补齐 `PluginMcpToolDef` 与 `mcp` 能力组的双向断言与 key 对齐。

## 0.3.27 — 2026-11-27

- `FileChangedEvent` 新增可选 `preview`：多文件编辑优先读结果里的 `details.perFileResults[]`（每项各取自己的 `path` 与 `diff`，某项无 `diff` 时不混用其他文件的 `input` 原文）；单文件优先读 `details.diff`，否则取编辑类工具（Edit / Write / MultiEdit / apply_patch / OMP hashline edit 等）调用参数里的 `patch` / `diff`、`input`（patch 原文）、`content`、`old_string` + `new_string` 或 `edits[]`，生成面向展示的改动预览（新内容按 `+` 行、old→new 按 `-`/`+` 行；不是可直接应用的 patch）。上限 8 KB，超出部分以「预览已截断」收尾。
- 行为变化：参数与结果分两条 `message` 到达的引擎按 `toolCallId` 关联，并兼容结果的 `details.resolvedPath` 与 `details.perFileResults[]`。此前这类调用（如 Claude 编辑与 OMP `write`）因结果行缺少 `details.path` 而发 `tool-finished`，成功后现改发 `file-changed`；失败结果（`isError` / `is_error`）与非文件 URI 目标（`proc://`、`xd://`、`agent://` 等）不发 `file-changed`，继续发 `tool-finished`。
- OMP hashline / apply_patch 的路径解析支持含 `]`、`#` 的路径与 `*** … File:` 头；多文件调用按工作区相对路径去重后各发一条 `file-changed`（`eventId` 带 `:file:<index>` 后缀），单文件调用形状不变。没有逐文件 diff 的多文件调用省略 `preview`。
- 该字段走既有 `runtime.events.read` 权限（含文件改动预览文本）；依赖它的插件声明 `sdkVersion: ">=0.3.27"`，旧宿主不会提供该字段。

## 0.3.26 — 2026-11-05

- `ctx.sessions.supportsResume` 标记宿主支持续接已有原生会话；`startRun` 新增可选 `sessionId`。省略或传 `null` 时继续新建会话，依赖续接能力的插件应声明 `sdkVersion: ">=0.3.26"`。
- 续接时严格匹配引擎、会话 ID 与工作区；目标不存在或不匹配时拒绝并返回 `session_not_found`，正在运行或加载时返回 `session_busy`，历史恢复失败时返回 `session_load_failed`，均不创建替代会话。历史恢复成功（含空历史）会清除旧的加载错误。
- 续接沿用会话自己的模型、渠道和推理强度，忽略本轮 `model` / `effort` / `providerId` 覆盖；只有新建轮次接受这些覆盖值。续接会切换用户当前画面并恢复该会话历史，只应在用户主动操作时调用，不用于定时或后台任务。
- `interruptRun` 仅停止本插件启动的在跑轮次；省略 `sessionId` 或传 `null` 时，按轮次实际所在的会话停止该引擎与工作区下的全部属主轮次，提供 ID 时只停止匹配的会话，无匹配时拒绝。
- `host:session` 权限说明明确包含打开已有会话和发送消息的能力。

## 0.3.25 — 2026-10-28

- 新增权限 `usage.read` 与 `ctx.usage`：本机用量统计，由宿主从各 CLI 自己的会话日志增量计算（首批 Claude Code / Codex / Pi / oh-my-pi），只读、不上传。
  - `query({ from, to, bucket? })` 返回按「本地日期（或小时）× 引擎 × 模型 × 会话 cwd」分组的 `UsageStatRow[]`，含输入 / 输出 / 缓存读 / 缓存写 / 推理 tokens、请求数、会话数与按价格表估算的 `cost`（查不到价格时为 `null`，不拿别的模型价格去猜）。日期是宿主本地 `YYYY-MM-DD`，时区由宿主运行时代填；区间上限 3700 天。
  - `sources()` 列出各数据来源的根目录、环境变量覆盖、文件数与状态（`ok` / `missing` / `denied` / `error`）；`refresh()` 增量扫描，`rescan()` 从头重读磁盘上全部日志（已被 CLI 清理的旧日志对应的用量保留，60 秒冷却），进度经 `onScanProgress`，数据变化经 `onChange`（订阅随插件卸载回收）。宿主在插件首次调用后才开始后台扫描，约 10 分钟无调用即停止。
  - `prices()` / `updatePrices()`：内置 LiteLLM 价格快照，`updatePrices` 下载公开价格表（只下载，10 分钟冷却），应只在用户开启自动更新或显式操作时调用。价格匹配只剥离推理强度、`thinking`、`latest` 等同一模型的模式后缀，`-turbo` / `-pro` / `-mini` 这类不同型号查不到就记为未知价格。费用是估算：不区分 1 小时缓存写入与长上下文价格档。
- 新增权限 `limits.read` 与 `ctx.limits.get({ providers?, refresh? })`：Claude / Codex 订阅限额窗口（5 小时、每周、模型级周窗口、额外用量）。宿主只读本机 CLI 的登录状态、只请求厂商官方接口，不刷新、不改写任何凭据，插件拿不到凭据；缓存 60 秒，`refresh` 20 秒内重复调用仍复用上次结果；429 按 1 → 2 → 5 → 10 分钟退避并保留上次数据；只有 401 视为登录过期（Codex 的 403 多为 Cloudflare 质询，报错误而非过期）。
- 两组接口都在 Rust 侧按已安装 manifest 与启用状态再校验一次（`require_grant`）。
- 宿主同步删除了「设置 → 用量」页与记账逻辑；旧 `usage_ledger` 表停写并改名为 `usage_ledger_legacy` 保留（数据可恢复，后续版本再删）。用量界面改由插件（`usage-limits`）提供。
- `contract-check.ts` 补齐新增类型与 `usage` / `limits` 能力组的双向断言与 key 对齐。

## 0.3.24 — 2026-10-28

- `session://activated` 的 payload 增加 `provider` 与 `model`：`provider` 是会话实际使用的渠道 id，引擎使用自身配置（如 pi 的 `auth.json`）时为 `null`——宿主哨兵 `__local_settings_json__` 不会外泄；`model` 是输入框显示的模型（picker 选择器如 `deepseek/deepseek-flash`，或引擎回报的实际模型），CLI 默认且无记录时为 `null`。纯增量字段，旧插件忽略即可。
- 新增 `session://selection-changed`（权限 `events`）：当前会话的 `provider` / `model` 变化时发出，payload 与 `session://activated` 相同。输入框选择、设置页改默认渠道、历史加载出会话模型、其他窗口修改与引擎回报实际模型都会触发；同值不重发，切换会话只发 `session://activated`。`session://activated` 的保留值同步更新，迟加载插件重放到的仍是当前选择。
- 「点新对话」与「新对话拿到正式会话 id」现在也发 `session://activated`，此前插件会一直以为上一个会话仍是活动的；同一次认领只发一次。
- 余额 / 额度、模型切换与用量统计类插件可据此确定当前供应商与模型选择，不再需要读各引擎的本地配置文件猜测。
- 依赖这些字段的插件声明 `sdkVersion: ">=0.3.24"`。0.3.21–0.3.23 已被其他能力占用（`assets.grantFile`、worktree 徽标、文件链接菜单），那些宿主不带 `provider` / `model`。

## 0.3.23 — 2026-10-28

- 新增权限 `ui:file-link-menu` 与 `ctx.ui.registerFileLinkMenuItem(def)`：在聊天文件链接右键菜单里追加插件动作，排在「打开文件」与「在浏览器中打开」（仅 HTML）之后、所选外部编辑器之前；插件项之间按 `order`、再按 scoped id 排序。返回 Disposer，卸载自动移除。同一插件注册多项时各给一个 `key`：省略 `key` 的注册共用 `plugin:<id>`，后注册的会覆盖前一项。
- `FileLinkMenuTarget` 是冻结快照 `{ path, resolvedPath, workspacePath }`：`path` 是消息里的原始链接文本（可能带 `:12` 行号），`workspacePath` 是该消息所在会话的工作区。不可解析的链接（`~/`、`../`）插件项可见但禁用；点击后按「打开文件」同一链路重新解析，只在得到非 null 路径时调用 `run`。解析沿用候选路径回退，不保证文件存在。
- 隔离：`label` / `visible` 抛错，`label` 返回非字符串或空白，`run` 同步抛错或 Promise 拒绝，都只影响该插件项；图标包在 PluginBoundary 内。路径解析期间插件被卸载或同 key 重新注册时，旧回调不再派发。
- `label` / `visible` 在每次打开菜单时求值并收到链接路径与会话工作区路径，用户不点该项插件也能看到被右键的路径，权限说明已写明这一点。web 访问模式下插件项照常显示，动作在宿主机上执行；需要时在 `visible` 里用 `ctx.host.isWeb` 自行隐藏。
- 依赖本接口的插件声明 `sdkVersion: ">=0.3.23"`。0.3.22 已由 1.1.8 发布（worktree 徽标），那一版宿主没有本接口；声明 `>=0.3.22` 会让握手放行，激活时再报错。

## 0.3.22 — 2026-10-26

- 新增权限 `ui:worktree-badge` 与 `ctx.ui.registerWorktreeBadges(def)`：把一块标签推到侧栏「WORKTREES」子行上，返回 `WorktreeBadgeHandle`。
  - `set(workspaceId, badge | null)` / `clear()` 只需 `ui:worktree-badge`；`list()` / `onChange(cb)` 额外需要 `host:workspace`，缺失时抛可读错误（`requires "host:workspace"`）。
  - `list()` 返回 `WorktreeBadgeTarget[]`（`workspaceId` / `parentWorkspaceId` / `path` / `branch` / `prNumber`）；`onChange` 只在 worktree 子行增删或 `branch` / `prNumber` / `path` 变化时回调，回调与 `onClick` 都在插件上下文中执行。`onClick` 的 target 不受 `host:workspace` 门禁（只有 `list` / `onChange` 需要它）。
  - 渲染契约：每行最多 2 个徽标（按 `order`，再按注册先后）；`tone` 取 `"neutral" | "blue" | "cyan" | "green" | "lime" | "yellow" | "rose" | "purple"`，其余按 `neutral`；`label` 去空白后按码点截到 6，空 label 视为不显示；`tooltip` 为纯文本、截到 300；可点徽标不触发行展开。插件抛错只影响自己的徽标。
  - 卸载（或 `handle.dispose()`）清掉该插件的徽标与订阅；宿主快照不可变，插件改返回值动不到宿主。
- `ctx.ui.registerSidebarNav(def)` 新增可选 `badge?: () => string | number | null`：内建侧栏导航项的尾部计数 pill，每次渲染求值，抛错按「无徽标」处理；同一 `key` 重新注册即刷新（Registry upsert）。
- `contract-check.ts` 补齐 `WorktreeBadge` / `WorktreeBadgeHandle` / `WorktreeBadgeTarget` / `WorktreeBadgeTone` 的双向断言，以及 `registerWorktreeBadges` 参数元组与 `registerSidebarNav.badge` 的漂移守卫。
- `ctx.worktrees.create` 的失败分类新增 `repo_open_failed`：仓库存在但打不开（如 libgit2 属主校验拒绝）不再报成 `not_a_repo`，detail 以 `GIT_UNSAFE_REPO:` / `GIT_OPEN_FAILED:` 开头并带原因。按 `not_a_repo` 判断「不是仓库」的插件无需改动，这类失败此前被误归到该类。

## 0.3.21 — 2026-10-22

- 新增 `ctx.assets.grantFile(options?)`、`AssetFileGrant` 与 `AssetFilePickerOptions`：用户选择一个文件后授权其父目录，返回目录 grant、规范父目录与文件名相对路径；沿用 `assets:directory` 权限及目录去重、上限、撤销和逐次读取复核。
- 文件选择取消返回 `null`，不调用授权；原生选择或路径校验失败保持 rejection。桌面复用宿主文件选择器，Web 输入的是宿主绝对文件路径，不上传浏览器文件。
- 文件授权在探测前核验插件状态和权限，拒绝非普通文件、敏感父目录及符号链接 / reparse 路径；公共镜像与可选参数漂移守卫同步。
- 插件作者参考展开命名能力接口及其关联类型；声明代码统一为 LF，避免 Windows CRLF 源码检出触发派生文档漂移。

## 0.3.20 — 2026-10-06（共通兼容线：CCB + Live2D 通用能力，叠加上游 0.3.16–0.3.19）

本条目把两批来源能力收敛为一份自洽的公共契约：CCB 通用层（截至 0.4.2 的会话/回合/切换 hooks、标准化运行时事件、内部提示贡献与 CAS 文档存储）与 Live2D 通用层（0.4.3 的常驻悬浮层、同源资源路由与目录授权）。两批能力叠加上游已发布的 `0.3.16`–`0.3.19`（`ctx.workspaces.list` / `worktrees.create|remove` / `ctx.window` / `ctx.models` / `sessions.startRun`）合并发布为 `0.3.20`：`0.3.17`–`0.3.19` 已被上游占用，本线不再复用；下方 0.4.0–0.4.3 条目是来源演进记录，不是本分支的版本号。CCB 与 Live2D 插件应以 `sdkVersion: ">=0.3.20"` 声明最低版本——`0.3.17`–`0.3.19` 的宿主没有这些能力，声明过低会让握手放行不存在的 API；允许更高版本宿主通过，不要求与宿主精确同版。

来自 Live2D 通用层（0.4.3）：

- 新增 `ctx.ui.registerOverlay` / `ui:overlay`：跨路由非模态视口挂载，空白区域点击穿透，单插件渲染边界与卸载清理。
- 新增 `ctx.assets`：包内、文档根、显式授权目录及受 `network:` 授权的远程二进制资源 URL；桌面与 Web 共用授权、路径和响应策略，相对资源请求保留授权前缀。
- 新增 `assets:bundle`、`assets:directory` 及每插件目录授权管理；卸载清除目录能力，不改变文档保留策略。新增 `ctx.shell.revealPath`，仅可定位本插件已授权范围。
- 新增 `TurnHooks.onTurnStarted`，只需 `runtime.events.read`，不授予提示写入能力；与 `afterTurn` 共享同一 `turnId`。
- 新增 `permission-requested` 运行时事实：只投影引擎结构化工具名和路径，缺失即为 `null`，不携带 message，不保证 CLI 正在等待。
- 资源上限：本地（包内/文档根/授权目录）单文件 64 MiB，远程代理单次 8 MiB 且限时 30 秒；禁止通过远程/目录资源执行脚本。
- 补齐来源行为：文档与资源路径在规范化前拒绝空段、`.`、`..`（包括末尾 `/`）；本地 MP3/WAV/OGG/M4A/MP4/WebM 资源保留音视频 MIME，不再退回通用二进制类型。
- 保留来源的逐次发送取消语义：`beforeSwitch` / `beforeTurn` 准备期间 Stop 后不启动旧回合；迟到启动响应只中断旧 `runId`，不按共享 `sessionId` 误停替代回合。

来自 CCB 通用层（截至 0.4.2，历史条目见下）：会话/回合/切换 hooks、标准化运行时事件 union、内部提示贡献与内部帧 capture/validate、`BeforeTurnResult.isCurrent`、`switchId`/`turnId` 稳定关联、`ctx.workspace.getMetadata`、CAS `documentStorage`（含 `remove` 的 stale 拒绝）。

契约收敛（本兼容线）：

- `contract-check.ts` 补齐 `ExternalSessionRow` 的双向可赋值断言（此前该公共镜像类型缺守卫）；`PluginAssets` / `AssetDirectoryGrant` / `PermissionRequestedEvent` / `NormalizedRuntimeEvent` 的双向断言与 `PluginContext` 各能力组（含 `assets`、`shell`、`documentStorage`、`worktrees`）的 key 对齐均已覆盖。补上 `worktrees` 的 key/形状断言时发现并修复了 `plugin.d.ts` 缺少 `worktrees.remove` 的漂移（0.3.19 宿主已有该接口）。
- 2026-10-06 合并上游 `0.3.16`–`0.3.19`：保留 `ctx.workspaces.list()`（上游按 `host:workspace` 授权、返回 `PluginWorkspaceRow[]`）、`ctx.worktrees.create/remove`、`ctx.window`、`ctx.models`、`ctx.sessions.startRun/interruptRun` 与 `ctx.agent.catalog` 的 `provider`/`efforts` 字段。本线原以 `workspace.metadata.read` 另开了一个 `ctx.workspaces.list()`，与上游 0.3.16 的同名接口重叠，合并后只保留上游实现；`workspace.metadata.read` 现在只覆盖 `ctx.workspace.getMetadata()`。
- 2026-09-25 同步上游 `main`：保留 `ui:conversation-mode`、`ctx.agent.catalog`、agent 请求标识/只读参数与 `genMs` 事件字段；下方 `0.3.12`–`0.3.15` 是上游已发布条目，本兼容线在其之上编号为 `0.3.20`。
- 合并生命周期边界：会话模式禁止关闭时，不派发 `sessionClosed` 或清除提示贡献；历史解析缓存同时按内部帧签名失效并保留上游内存预算。
- IPC 防护兼容只读但可配置的 Tauri 属性；首次未就绪时允许后续安装，成功后不重复包装，并保留单次同步授权和嵌套插件隔离。
- 2026-09-26 修正兼容声明：CCB 与 Live2D 从精确 pin 改为最低版本范围，最低版本保护不变；移除宿主测试中强绑精确版本和注释版本戳的断言，保留精确、caret、tilde 与最低版本范围的行为测试。
- 审查轮收紧：`ctx.sessions.interruptRun` 只停止本插件 `startRun` 起的在跑轮次（无匹配以 rejection 失败，不会误停用户或其他插件的会话）；`ctx.documentStorage.selectLocation('custom')` 与 `ctx.assets.grantDirectory` 在 IPC 边界拒绝敏感根（`$HOME` 本身、文件系统根、`.ssh`/`.aws`/`.gnupg`/`.ccgui-next` 及其祖先）。黑名单是与资产协议 deny 基线对齐的纵深防护，不是选择器同意与提交路径的加密绑定。

## 0.3.19 — 2026-10-06
- 新增权限 `host:window` 与 `ctx.window`：读取主窗口物理像素 bounds/state/DPI、
  在普通态经最小尺寸和多屏可见范围校验后设置 size+position，以及在 Windows
  按 `Weixin.exe` / `WeChat.exe` 可执行名采样微信主窗口。非 Windows 返回
  `Unsupported`，未找到返回 `NotFound`。自动恢复偏好继续存于插件自有 storage，
  不改变宿主默认窗口，也不引入第二套窗口状态所有者。
- 新增权限 `host:models` 与 `ctx.models`：直接复用宿主 `list_engines` 与
  `list_engine_models` 权威实现，公开 engines、逐引擎 catalog 和聚合 catalog；
  保留 provider/contextWindow/authoritative/remote，显式排除 API key、token 与
  完整 provider 配置。模型 API 可经远程宿主执行；窗口 API 保持桌面专属。
- 这些能力需要宿主 `minAppVersion: "1.0.10"`；SDK 契约升至 0.3.19。
- `ctx.models.catalog({ workspace?, refreshProviders? })` 按引擎、来源部分成功，返回
  `engines[].sources[]`、`errors` 与 `refreshedAt`，并标注 CLI、中转渠道、自定义与默认模型来源。
  默认不联网；只有显式 `refreshProviders: true`（必须绑定用户手动动作）才刷新渠道
  模型。单个探针失败只返回脱敏错误，URL、key、响应体和底层错误均不外泄。
- **新增 `ctx.worktrees.remove({ repoPath, worktreePath, branch?, deleteBranch? })`**
  （权限 `host:worktree`）：走宿主侧栏「删除 Worktree」同一条流程——`git
  worktree remove`（可选删本地分支）+ 终端会话清理 + 侧栏登记注销；目录已
  成孤儿（git 里没登记）时宿主会自行删目录并 prune。resolve
  `{ orphanDirectory, branchKeptReason }`（分支被别处检出等原因保留时为
  `"checked_out_elsewhere" | "unknown"`），失败以 `"<errorKind>: <detail>"`
  reject（`invalid_args` / `remove_failed`）。宿主侧带 `silent` 语义：插件
  调用不会同时弹宿主的错误横幅。
## 0.3.18 — 2026-10-06
- **新增 `ctx.sessions.startRun(def)` / `ctx.sessions.interruptRun(def)`**（权限
  `host:session`）：把一个 AI 轮次跑成**宿主聊天会话**——会话立即进侧栏
  （带运行中状态，无需手动同步）、打开即实时流式输出、聊天里的停止按钮
  照常可用。`model` / `effort` / `providerId` 只覆盖这一轮（per-tab 覆盖），
  不动用户的全局默认。spawn 成功后 resolve `{ runId, sessionId }`；终态经
  `plugin-run://<pluginId>` 事件回执（`kind: "done" | "error"`）。
  与 `ctx.agent.start` 分工：后者仍是插件自有后台轮次（事件只回插件、
  不进聊天）；用户需要看见/接管的轮次用 `startRun`。
- `ctx.agent.catalog()` 条目补充：`models[].provider` / `models[].description`
  （插件可像宿主选择器一样按渠道分组）与 `efforts: string[]`（该引擎支持的
  推理强度档位，空数组 = 不支持），便于插件做完整的三件套选择。

## 0.3.17 — 2026-10-05
- **新增能力 `host:worktree`**：`ctx.worktrees.create({ repoPath, parentWorkspaceId,
  branch, baseRef?, prNumber?, prTitle?, prUrl?, existingBranch? })` 经宿主
  「新建 Worktree」管线（validate → fetch → add → register）创建 worktree，
  进度行、取消/重试、失败分类与侧栏注册全部复用宿主实现；成功 resolve
  `{ worktreePath }`，失败/取消按 `errorKind: message` reject。`existingBranch`
  复用宿主既有语义（检出已存在的本地分支）。路径缺省按宿主默认布局
  `<仓库同级>/<仓库名>-worktrees/<branch>` 计算。
- `ctx.workspaces.list()` 的工作区行新增只读 `worktree?` 投影
  （`{ branch, prNumber? }`，来自 `meta.worktree`）——插件读得到 worktree
  子行的分支与来源 PR，仍看不到 `meta` 里的其它私有载荷（如 wsl）。

## 0.3.16 — 2026-10-05
- `ctx.workspaces.list()`（沿用 `host:workspace` 权限）返回侧栏工作区快照：
  `{ id, path, name, kind?, groupId, parentId?, lastOpenedAt }`。给插件做「按本机
  工作区解析仓库 / 路径」这类只读用途（如 git-tasks 的仓库选择器只列用户
  自己的工作区，而不是全部 GitHub 仓库）。刻意不含 `meta`（宿主与其它插件
  写入的私有载荷）与分组定义；是快照而非订阅，需要跟随变更时重新调用。

## 0.4.2 — 2026-09-17

- `RuntimeSwitchEvent` 新增必填 `switchId`：同一次启动的 `beforeSwitch` 与 `afterSwitch` 共享身份，插件可拒绝停用前或已被后续切换替代的迟到完成。
- `PromptContribution.onAccepted` 保证先于该回合的 `afterTurn`；终态事件早于启动响应时延后结算，失败启动仍不确认接纳。
- `BeforeTurnResult.isCurrent` 同时约束内部帧解析与异步投递；原所有者失效后不再隐藏或交付新帧，撤销队列超限也覆盖本次发送前刚停用的所有者。
- 修正运行时事件的 `turnId`，使其与 `beforeTurn`、`afterTurn` 一致；启动后的 `runId` 重绑定不再改变回合身份。

## 0.4.1 — 2026-09-17

- 新增 `ctx.ui.registerWorkspaceMenuItem` 与 `ui:workspace-menu` 权限：按右键目标工作区提供菜单项，支持动态标签、可见性和卸载撤销；不改变活动工作区。
- 新增 `BeforeTurnResult.isCurrent` 同步生命周期守卫：插件可在不卸载其他工作区功能的情况下撤销已返回的提示和捕获声明；宿主在收集、再次注入及接纳时检查，失效结果不会消费交接。
- 宿主缓存提示绑定原注册生命周期，复用贡献对象或重新注册不能复活旧提示。停用后下一次发送携带一次性旧指令撤销，启动失败时保留重试，超出所有者记账容量时保留通用撤销覆盖。
- 受权限控制的 SDK 操作可从插件回调调用；桥命令先固定最终 JSON 载荷，再校验授权并绑定插件身份，序列化钩子不能替换已检查请求。
- 合并保留上游 0.3.5 的会话右键菜单（`ctx.ui.registerSessionMenuItem`、`ui:session-menu`）与 0.3.6 的设置页深链（`ctx.ui.openSettings`、`ui:settings-section`）；对应历史条目及原始日期保留如下。

## 0.4.0 — 2026-09-13

- 新增通用 session/turn/runtime-switch hooks、标准化运行时事件、内部提示贡献与消息捕获、稳定 workspace metadata，以及 opaque-version CAS 文档存储契约。
- 新增六项细粒度权限：`session.lifecycle.read`、`runtime.events.read`、`runtime.switch.observe`、`prompt.contribute.internal`、`workspace.metadata.read`、`plugin.storage`。
- **`documentStorage.remove` 支持条件删除**：新增可选 `expectedVersion`，与 `writeTextAtomic` 一样走 CAS——传入最近一次读取的 opaque 版本即条件删除，版本过期抛 `DOCUMENT_STORAGE_CONFLICT` 并保留新文件；省略/传 `null` 为无条件删除。
- **`InternalMessageCapture.validate`**：新增可选**同步**谓词 `(payload: unknown) => boolean`，宿主在同一帧解析处调用以决定是否隐藏该帧并投递插件；拒绝或抛错则保留可见。**非权威**——payload 仍不可信，插件须在 `onInternalMessage` 再校验。
- **提示接纳与 VCS 元数据**：`PromptContribution.onAccepted` 在贡献通过字节预算且引擎启动成功后由宿主同步、仅调用一次；启动失败不会调用（回调异常隔离且不撤销已接受的启动）。`WorkspaceMetadata` 新增可选 `gitBranch`、`gitHead`、`dirty`，仅由宿主为 Git 工作区提供。
- **失败回合结算**：引擎启动失败同样派发一次 `afterTurn(status: "failed")`，保留 `beforeTurn` 的稳定 `turnId`，使插件可回收临时状态；`runId` 可在启动成功后重绑定，不能用作跨 hook 的稳定关联键。
- **插件 ID 语法与 Rust 逐字节对齐**：总长（字节）`2..=64`，点分段每段 `[a-z0-9][a-z0-9-]*`（此前 SDK 允许单字符 id 且拒绝段尾连字符，与 Rust 的安装期校验分歧）。向量 `pluginIdShapes` 入 `spec/permissions.json`，TS/Rust 共享。
- **spec 单一事实源**：`KNOWN_PERMISSIONS` 改为从包内 `spec/permissions.json` 生成；
  授权形状/放行测试向量由 TS、Rust（include_str!）、模板校验脚本三方共享，漂移在 CI 暴露。
- **模块拆分**：`src/index.ts` 拆为 manifest / permissions / version / registry / context
  五个关注点模块，index.ts 变为纯 re-export barrel（导出集合不变）；manifest/permissions/version
  零运行时依赖，Node 校验脚本可直接 import。
- **新增导出**：`scopedPluginId` / `pluginIdFromRegistryKey` / `compareByOrder`
  （注册表条目 id 构造/逆运算与 order 排序比较器）。
- **修复**：`satisfiesSdkRange("^0.0", "0.0.0")` 此前误判 false——`^0.0` 省略 patch
  现在正确地匹配任意 0.0.x（与文档化的 `^0.2` 省略语义一致）。
- **修复**：`compareVersions` 遇到非数字段（"0.a.1"/"latest"）现在抛出明确的 Error，
  不再静默返回 NaN 使比较失真。
- **修复**：`parseNetworkGrant` 拒绝把 `none` 当作授权 host——`network:none` 是基座权限
  （声明无网络），永远不是授权；此前 `network:none` 会被解析成放行主机 "none" 的 grant
  （与 Rust 侧行为对齐，spec networkAllow 向量覆盖）。
- `plugin_exec_spawn` 桥命令成功时 resolve 为 void（Rust 返回 ()），文档同步更正。
- 新增 `src/contract-check.ts`：类型层面把守 plugin.d.ts 与 src/* 的双向漂移
  （纯数据类型双向可赋值；PluginContext 各能力组 key 完全对齐）。

## 0.3.15 — 2026-09-23
- **payload 增强**：引擎事件 wire payload 新增 `genMs`（宿主实测生成窗口毫秒数）——只出现在 `usage` / `done` 事件上，计量该报告对应的模型
  真实生成时间：从响应流打开（引擎 message_start，或首个文本/思考 delta）
  到流关闭，工具执行、用户等待与轮间隔全部排除。插件用它算 tok/s
  （output token ÷ 生成窗口）即得不含工具等待的生成速度；字段缺失时
  回退旧的相邻报告 `ts` 间隔。首个消费者：token-meter 插件。

## 0.3.14 — 2026-09-23
- `ui:conversation-mode` / `ctx.ui.registerConversationMode({ key?, label, component })`
  注册当前会话内的替代界面。`PluginConversationProps` 提供稳定的 `conversationId`、
  `workspacePath`、`language` 与 `onExit`；普通会话发送中或队列非空时不可进入。
- `PluginConversationProps.setExitBlocked?(blocked)` 供插件在 layout effect 中报告
  忙碌/恢复状态；锁定时宿主禁用退出按钮且拒绝 `onExit()`。锁按会话挂载隔离，
  切换会话后旧回调不能退出新界面；空闲状态下仍可从崩溃边界返回普通对话。
- `ctx.agent.catalog(workspacePath)`（`agent` 权限）只返回引擎可用性、只读能力、
  渠道与模型的 ID/显示名，不返回配置、认证或环境变量。模型探测不可用时为 `[]`，
  引擎与配置读取失败仍会 reject。禁用的引擎不出现在列表中。
- `ctx.agent.start` 新增可选 `readOnly`；只读能力以 native 实现为准，目前仅 Pi
  支持隔离只读调用；Codex 不宣称支持。未提供时保留既有行为。
- `start({ requestId? })` 接受 32 位十六进制请求标识，native 生成
  `pa-{pluginId}-{requestId}`；插件可在启动前持久化预期 run id 来恢复早到事件。
  `interrupt(runId): Promise<boolean>` 保留 native 返回值：`true` 为已路由中断
  （仍需等待终态事件），`false` 为没有匹配的活动 run。
## 0.3.13 — 2026-09-21
- **新增能力 `agent`**：`ctx.agent.start/interrupt` 让插件经宿主引擎管线
  运行 agent 轮次——与聊天发送共用 spawn/reader/registry（渠道注入、进程
  注册、中断），事件走独立的 `plugin-agent://event` 流，前端按 run id
  属主前缀路由到 `agent://<pluginId>` 总线话题。插件 run 不会进 chat
  store，也不被 chat 的 Stop 误杀。桌面专属。
- 权限单一事实源新增 `agent`；通用 bridge 白名单同步放开
  `plugin_agent_start` / `plugin_agent_interrupt`。

## 0.3.12 — 2026-09-21
- **新增扩展点 `ui:sidebar-entry`**：`ctx.ui.registerSidebarNav` 在首页侧栏
  内建「自动化」入口之下注册导航项（label/icon/order/onOpen），经宿主
  `sidebarNavRegistry` 渲染，与内建导航同一 chrome。
- **新增扩展点 `ui:center-tab`**：`ctx.ui.registerCenterTab` 注册中心页签
  定义（title/icon/component），`ctx.ui.openCenterTab(key?)` 打开或聚焦——
  页签与会话/文件/浏览器共享中部页签条，组件渲染在 PluginBoundary 内。
  打开未注册的页签会抛错（失败必须可见）。
- 权限单一事实源 `spec/permissions.json` 新增上述两项；TS/Rust/模板校验
  全部自动派生。

## 0.3.11 — 2026-09-18
- **修复权限漂移**：`registerComposerSlot` 运行时一直校验 `ui:composer`，
  但该字符串在 0.3.9 改名为 `ui:composer-status` 时未同步更新
  （`spec/permissions.json` 的 `knownPermissions` 早已只保留
  `ui:composer-status`），导致 `registerComposerSlot` 自 0.3.9 起对任何
  manifest 声明都必然拒绝——没有任何权限字符串能通过校验。改为校验
  `ui:composer-status`，与 `registerComposerStatusItem` 共享同一权限，
  两个注册点现在都能正常声明使用。

## 0.3.9 — 2026-09-16
- **新增能力**：`ctx.ui.registerComposerStatusItem({ key?, component, order? })`
  （新权限 `ui:composer-status`）——在 composer 状态行（分支/上下文用量那行）
  左组、分支切换器之后渲染 chip。首个消费者：token-meter 指标插件从底部状态栏
  迁至会话工具行。

## 0.3.8 — 2026-09-16
- **新增能力**：`registerStatusBarItem` 的 `zone?: "start" | "end"`——`"start"`
  把 chip 渲染到状态栏左对齐区（内建控件簇左侧），缺省/`"end"` 保持既有槽位
  （同步状态之后、版本号之前）不变。首个消费者：token-meter 指标插件。
- **新增宿主话题**（权限 `events`）：`usage://done`——引擎 done 事件透传
  （payload 同 EngineEventPayload，`data.usage` 携带该轮最终用量；claude/grok
  等只经 Done 上报用量的引擎由此对插件可见）；`session://activated`——活动会话
  切换，payload `{ engine, sessionId }`，pending 标签 sessionId 为 null，无活动
  标签时两者皆 null。
- **payload 增强**：引擎事件 wire payload 新增 `ts`（宿主发射时刻，Unix 毫秒），
  前端 `EngineEventPayload` 同步为 `ts?: number`；插件可用它算吞吐而不受 IPC
  批量/到达抖动影响，旧宿主上缺省回退到达时间。

## 0.3.7 — 2026-09-16
- **新增能力**：`ctx.sessions.refresh()`（复用权限 `host:session`）——请求宿主立即
  刷新会话目录（侧栏/标签页）。插件绕过宿主直写会话数据（sqlite custom_title、
  转录 title 行）后调用，变更即刻可见，不再依赖手动同步或重启。首个消费者：
  auto-title 命名/自愈补写后即时刷新侧栏。

## 0.3.6 — 2026-09-16
- **新增能力**：`ctx.ui.openSettings(key?)`（复用权限 `ui:settings-section`）——跳转到
  本插件的设置页（hash 路由 `#/settings?page=plugin:<id>[:<key>]`），供状态栏 chip、
  面板按钮等做深链入口。首个消费者：auto-title 状态栏 chip 点击改跳设置页。

## 0.3.5 — 2026-09-16
- **新增能力**：`ctx.ui.registerSessionMenuItem({ key?, label, icon?, danger?, run })`（权限
  `ui:session-menu`）——在侧栏会话右键菜单追加一行，`run` 收到打开菜单的会话
  `{ engine, sessionId }`；label 为 thunk，语言切换即时重命名。首个消费者：auto-title
  插件的「重新命名（自动命名）」菜单项。

## 0.3.4 — 2026-09-14
- **新增能力**:`ctx.sessions.registerSource({ id, list })`(权限 `host:session`)——登记
  外部会话源(远程机/容器内 CLI 的会话摘要),宿主在会话目录刷新时调用 `list()` 并把行合并进
  侧栏列表;本机扫描结果优先,行 `workspacePath` 须为已登记工作区 path。配套类型
  `ExternalSessionRow`;返回 Disposer,卸载自动注销。
- **新增权限**:`host:workspace:remote`——`ctx.workspaces.add` 的 meta 携带 `wsl` 键
  (远程工作区,宿主引擎经 ssh 把会话流量导到插件指定主机)时必需;仅 `host:workspace`
  的插件不能再设置远程 meta。等效于出网 + 远程执行导向,故独立于工作区登记授权。
- **修复**:`events` 权限条目在权限 spec 中被误删导致存量插件无法加载的问题,已恢复
  (契约本身无变化)。
- **加固**(宿主侧,契约不变):registerSource 入口校验 def 形状;同步抛错的会话源被
  隔离(不再连累其他源与整轮刷新);外部行字段类型校验 + 单源 500 行上限;
  `selectSession` 的错误统一走 Promise rejection。

## 0.3.3 — 2026-09-13
- **新增能力**:`ctx.workspaces.add(path, meta?)`(权限 `host:workspace`)——把任意路径
  登记为侧栏工作区,不要求本机存在该目录(远程机/WSL 发行版内路径);meta 透传存储,
  如 `{ wsl: { hostId, distro } }`(0.3.4 起携带 `wsl` 键需 `host:workspace:remote`)。
- **新增能力**:`ctx.sessions.selectSession(engine, sessionId, workspacePath)`(权限
  `host:session`)——按引擎 + 会话 id 打开/恢复既有会话;未知组合抛错,不静默。
- 注:0.3.3 未单独发布,上述能力随 0.3.4 首次落地;版本戳保留以标注能力引入序。

## 0.3.2 — 2026-09-12
- **新增能力**：`ctx.composer.setDraft(text)`（权限 `composer:draft`）——写入当前活动会话的
  聊天输入框草稿；替换语义，不触发发送。配合既有 `composer://draft` 事件（host→plugin）构成
  草稿的双向通道；react-doctor 的「一键修复」填入修复提示词即首个消费者。

## 0.3.1 — 2026-09-09

- `plugin_exec_spawn` 新增可选 `lifecycle: "detached" | "plugin"`（缺省 detached，行为不变）；
  `"plugin"` 的子进程由宿主跟踪，插件禁用/卸载时自动 kill。
- 新增 `plugin_exec_kill`：kill 本插件全部 lifecycle="plugin" 子进程（改名重启用；需任意 exec: 授权）。
- 动机：prompt-shield 类插件的附属代理进程需要随插件生命周期回收；tokentracker 类用户级服务保持 detached。
- 加载器修复：`styles.css` 现在对 js 插件也自动注入（此前只有 declarative 注入，js 插件的样式文件产而不装——prompt-shield 设置页"样式丢失"即此因）。样式表属三件套产物，不走 `theme` 运行时权限门；远程引用拒止仍生效。

插件系统契约包的独立版本史。宿主运行时随 app 发版，本包版本表达**契约**的演进；
插件经 manifest `sdkVersion` range 声明兼容区间（VS Code `engines.vscode` 同款模式）。

## 0.3.0 — 2026-09-09（breaking：通用能力出口）

- **breaking**：`cmd:<command>` 逐命令授权机制整体删除（`GRANTABLE_COMMANDS` 移除）；
  `tt_proxy` / `tt_detect_cli` / `tt_server_status` / `tt_install_cli` / `tt_ensure_server`
  五条 usage-stats 专属桥命令随宿主侧 tokentracker.rs 一并退役。
- 新增通用能力出口三条：`plugin_http_request`（域名白名单 HTTP 代理，响应文本上限 8MB）、
  `plugin_exec_run`（二进制白名单进程执行，stdout/stderr 各截 64KB，超时上限 300s）、
  `plugin_exec_spawn`（detached 后台进程）；`pluginId` 由宿主自动注入。
- 新增授权语法：`network:<host>` / `network:<host>:<port>` / `network:<host>:<a>-<b>`
  （host 精确匹配，大小写不敏感，无通配/子域）与 `exec:<bin>`（裸名，禁路径分隔符）。
- 新增导出 `isKnownPermission` / `networkGrantAllows` / `execGrantAllows`
  （宿主 permissions.ts、模板 validate-manifest.mjs、Rust plugins.rs 四处锁步）。
- usage-stats 插件自 1.1.0 起适配本版契约（`sdkVersion: "^0.3"`）。

## 0.2.0 — 2026-09-09（Phase 2）

- 扩展点注册化全部落地：新增 `registerComposerSlot`（ui:composer）、`registerPanelTab`（ui:panel-tab）、
  `registerStatusBarItem`（ui:status-bar）、`registerCommand`（ui:command）、`registerMarkdownRenderer`
  （ui:markdown）、`registerPage`（ui:page）、`registerTimelineRowRenderer`（ui:timeline-row）。
- 新增 `manifest.sdkVersion` 版本握手 + `ctx.host.sdkVersion` + `satisfiesSdkRange`。
- manifest `contributes` 补齐 Tier-0 `statusBarItems` / `commands`。
- 权限全集 14 项；`KNOWN_PERMISSIONS`/`GRANTABLE_COMMANDS` 移入本包作为单一事实源。
- 契约包首次独立成包：类型/Registry/注册表单例/版本常量从 `features/plugins/` 收敛至此。

## 0.1.0 — 2026-09-08（Phase 1，追溯记录）

- 初始契约：`PluginContext`（ui.registerSettingsSection/registerAddMenuRow、theme、i18n、storage、
  events、bridge.invoke、host）、`PluginManifest`、`Registry`/`useRegistry`、分层信任 Tier-0/1/2。
