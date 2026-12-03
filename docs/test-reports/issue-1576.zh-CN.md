# #1576 Claude 会话终端续接回归报告

| 项目 | 内容 |
| --- | --- |
| 验收日期 | 2026-12-02 |
| 关联问题 | [#1576](https://github.com/zhukunpenglinyutong/desktop-cc-gui/issues/1576) |
| 验证基线 | 上游 `v1.2.8`，`be798aaec`，叠加本次补丁 |
| 测试环境 | macOS arm64，Node.js 26.12.0，pnpm 10.29.3，Claude Code 2.1.333 |
| 整体验收 | 本 PR 交付范围通过，包含按 ID 续接和终端按需发现 |

## 验收范围

Claude 会话侧栏菜单可以复制 `claude --resume <UUID>`。在原工作区和同一个 Claude Code 环境执行，可按原生 ID 打开会话。Claude Code 自身的交互式选择器仍过滤 `sdk-cli` 会话。

## 原问题的验收标准

在 CC GUI 已关闭、用户不知道会话 UUID 的情况下，从原工作区启动裸 `claude --resume`，能通过原生选择器找到同一会话并打开原记录。**裸 `claude --resume` 的默认可见性仍未修复**，受支持的长期方案需要 Claude Code 提供筛选开关。本 PR 交付按 ID 续接及终端单次扩大选择器范围的操作说明。

Claude Code 将 `-p` 和 Agent SDK 会话排除在原生选择器之外，这是其官方文档记录的行为。现有对照也表明，在 macOS Claude Code 2.1.333 上，首个标记为 `sdk-cli` 的记录即使随后有 `cli` 记录也仍被过滤。根因是 Claude Code 的发现策略无法区分面向用户的第三方客户端会话与自动化会话。让这类会话在原生选择器中可见，需要 Claude Code 提供受支持的可见性声明或过滤开关。 [Claude Code 会话文档](https://code.claude.com/docs/en/sessions#where-the-session-picker-looks) · [Claude Code 上游需求 #84421](https://github.com/anthropics/claude-code/issues/84421)

## 回归结果

| 检查项 | 预期与实测结果 |
| --- | --- |
| 会话菜单 | Claude 原生 UUID 会话显示复制入口，选中后向对应会话派发操作。非 Claude 会话隐藏该入口，草稿菜单保留原有操作 |
| 命令与输入 | 复制内容为 `claude --resume <UUID>`。拒绝其他引擎及包含尾随换行的非法 ID |
| 剪贴板反馈 | 成功复制时无错误，剪贴板失败时显示本地化全局错误。剪贴板测试覆盖现代接口及传统回退 |
| 相邻操作 | 重命名、复制 ID、复制文件路径、归档、删除、会话状态及分屏相关回归通过 |
| 交互式终端 | 在临时工作区和独立配置目录放入两条合成记录。一条标记为 `cli`，另一条标记为 `sdk-cli`。裸 `claude --resume` 只显示普通 CLI 记录。执行 `claude --resume <SDK 会话 UUID>` 后，交互终端显示该会话的原消息 |
| `pnpm test` | Node 测试 52 项通过。Vitest 324 个文件通过，2921 项通过，0 项失败 |
| `pnpm build` | 前端类型检查与生产构建通过 |
| `git diff --check` | 通过 |

## 终端按需发现验证

在隔离的 macOS Claude Code 2.1.333 环境中使用两条合成会话，分别标记为 `cli` 和 `sdk-cli`。测试直接提取并执行[终端选择器说明](../claude-terminal-session-picker.zh-CN.md)中的 shell 命令。

| 场景 | 实测结果 |
| --- | --- |
| 首次裸 `claude --resume` | 普通 CLI 会话可见，SDK 会话被过滤 |
| 单次使用 `CLAUDE_CODE_ENTRYPOINT=sdk-cli claude --resume` | 在原生选择器搜索并选中 SDK 会话，交互式终端显示原消息 |
| 退出后再次运行裸 `claude --resume` | 恢复默认筛选，普通 CLI 会话仍可见 |
| 原始记录与文档 | 两条测试会话的原始记录均完整保留。交互规范的相对链接有效，差异检查通过 |

未发送续聊请求。Windows PowerShell、Linux 和 WSL 写法未实机验证。

## 终审与覆盖边界

- 菜单与操作层复用同一命令校验，复制内容仅包含固定命令和原生 UUID。路径、会话标题和其他展示数据均不参与命令拼接。
- 新入口只写剪贴板。历史文件和索引由现有路径管理，Claude Code 子进程仍使用现有流式协议和工具审批。已有会话可直接使用命令。
- Vitest 跳过 2 个文件共 11 项外部插件冒烟测试，原因是隔离工作区缺少 Git 任务与用量限制插件的相邻仓库。Node 用例无跳过。
- Windows x64 和问题原报的 Claude Code 2.1.330 未实测。终端对照验证了历史加载，未向模型发送续聊请求。未连接远端主机实测。
