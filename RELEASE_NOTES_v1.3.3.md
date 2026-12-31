# CC GUI v1.3.3 · 2026-12-30

## 中文

✨ 会话导出与续聊
- **会话可以复制或保存为 Markdown**（#1672）。右键点击侧栏会话或页签，选择「导出为 Markdown」，也可从聊天标题栏或命令面板导出。导出保留代码缩进。思考内容和工具调用默认不包含，可按需勾选。记录损坏或问答顺序不明时会停止导出并提示。
- **本地 Codex 支持跨供应商续聊**。遇到供应商不匹配的提示时，选择「用当前渠道续聊」并确认创建分支。原会话保留，新渠道只在你从分支手动发送消息时收到历史。插件通过默认渠道续聊时也会核对供应商。
- **Codex 续聊时遵循当前的 Fast 设置**（#1687）。关闭 Fast 后，旧会话不再沿用优先档位。WSL 旧会话也支持开启 Fast。
- 修复 WSL 新会话首次同步历史、Codex 历史解压或 Windows 上 Antigravity 校正项目目录后无法继续发送的问题。

🔎 搜索与长对话
- **搜索常见短词时优先查最近更新的会话**，结果不足再查全部历史。在 macOS 上用 10 万条模拟消息搜索「代码」并取前 20 项，后端耗时中位数从 83.5 毫秒降至 2.7 毫秒，不含前端等待和通信时间。
- 在对话和 Markdown 预览中忽略大小写查找时，「İ」等字符不再导致高亮错位或重复（#1691）。
- 侧栏和搜索结果中的会话时间不再一直显示「刚刚」。记录时间晚于本机时钟时，显示本地时刻或日期。
- 长对话连续调用工具时，减少对旧消息的重复扫描。侧栏更新回复、重试和未读状态时，复用已有分组和排序。
- 连续点击「压缩」只执行一次，其他会话仍可独立压缩。本地 Codex 收到上一轮的结束通知时，不会再打断本轮回复或压缩。

🌿 Git 与 Worktree
- **暂存、提交或切换分支后，「变更」面板及时刷新**（#1692）。刷新后，手动取消勾选的文件仍保持未选中。各仓库分别保留提交草稿。
- **提交前再次核对分支和勾选的文件**。如果分支已切换、文件意外被删或提交范围与勾选不符，应用会停止提交并保留原有暂存内容。
- 已暂存的删除和同名未跟踪文件分开显示。撤销更改只匹配指定路径，不会递归删除嵌套仓库。
- 修复插件读取大型仓库的 Git 信息时界面卡住的问题。重复的查询会在后台合并处理（#1689）。
- **可在侧栏右键删除待添加的 Worktree**。确认框会提示未合并的提交，默认保留本地分支。即使勾选「同时删除本地分支」，Git 拒绝删除时也会保留分支。
- 创建 Worktree 时立即显示进度，准备期间也能取消。已登记的目录不会因链接路径重复列出。侧栏较窄时，中文任务状态自动缩写。

📝 会话操作、文件与终端
- **选择文件时切换会话，文件引用仍会追加到原会话的草稿**，不会打断你在当前会话里的输入。
- 远端会话缺少路径时，不会读取或删除本机同一 ID 的历史。在另一窗口恢复归档会话后，原窗口的永久删除确认会失效。
- **重命名文件或上级目录会保留未保存的修改**。重名时提示冲突，保留两边的内容。保存期间继续输入的文字也会留在编辑器里。
- OpenCode 加载配置或等待连接时点击停止，本轮消息不会发出。电脑操控期间切换页签后，仍可按 Esc 急停本窗口发起的操控任务。
- 修复内置终端快速连按相同按键时漏字的问题。关闭页签后，尚未发送的启动脚本不会再执行。

⚙️ 设置、技能与 Web 访问
- **编辑 CLI 官方配置前，桌面端会列出文件路径，确认后才读取**。文件被其他程序修改时，保存会提示冲突并保留草稿。Pi 和 OMP 在返回认证页时核对登出结果，不再定时检查凭据。
- 同一窗口的设置按顺序保存。渠道保存失败时保留草稿，方便重试。切换渠道后，较早发起的刷新不会覆盖新选择。
- 更新托管技能失败时，应用会尝试恢复原版本，若无法恢复则提示备份位置。卸载时如果无法移入回收站，技能会保留在原处。
- **修改端口或访问凭证后，单击一次即可启动或重启 Web 访问**。保存失败时会提示重试。旧服务停止后，旧地址和二维码会立即收起。

## English

✨ Exporting and resuming conversations
- **Copy or save a conversation as Markdown** (#1672). Right-click a conversation in the sidebar or a chat tab and choose “Export as Markdown”. You can also use the chat title bar or command palette. Exports preserve code indentation. Reasoning and tool calls are optional and off by default. Export stops with a warning if records are damaged or the order of questions and answers is unclear.
- **Keep your local Codex history when switching providers.** If you see a provider mismatch, choose “Continue on this channel” and confirm “Create branch”. The original chat stays intact. The new channel receives the history only when you manually send a message in the new branch. Plugins using the default channel also check the provider on resume.
- **Codex respects your Fast setting when resuming a chat** (#1687). With Fast off, resumed chats no longer use a previous priority setting. You can also enable Fast when resuming a WSL session.
- Fixed failures to send after the first history sync of a new WSL session, decompression of Codex history or a project path correction in Antigravity on Windows.

🔎 Search and long conversations
- **Searches for common short terms check recent conversations first**, then search the full history if needed. In a macOS benchmark with 100,000 synthetic messages, median backend time for the first 20 results for “代码” fell from 83.5 ms to 2.7 ms. This excludes frontend and communication delays.
- Fixed misplaced or duplicate highlights around characters such as “İ” in case-insensitive searches in chats and Markdown previews (#1691).
- Conversation timestamps in the sidebar and search results no longer get stuck on “just now”. Entries ahead of the local clock show a local time or date.
- Consecutive tool calls in long chats require fewer scans of old messages. The sidebar reuses its groups and sort order when reply, retry or unread status changes.
- Clicking Compact repeatedly starts just one compaction. You can still compact another chat independently. In local Codex sessions, late completion notices from a previous turn no longer cut short a reply or compaction.

🌿 Git and worktrees
- **The Changes panel refreshes after staging, committing or switching branches** (#1692). Files you unchecked stay unchecked after a refresh. Each repository keeps its own commit draft.
- **CC GUI rechecks the branch and selected files before committing.** If the branch changes, a file disappears unexpectedly or the files no longer match your selection, the commit stops and staged changes stay intact.
- Staged deletions and untracked files with the same name appear separately. Discarding changes targets exact paths and skips nested repositories.
- When plugins request Git information for a workspace, CC GUI combines duplicate queries in the background. This fixes a UI freeze when scanning large repositories (#1689).
- **Right-click a worktree in the sidebar to delete it before adding it.** CC GUI warns about unmerged commits and keeps the local branch by default. If you opt to delete the branch and Git refuses, CC GUI won’t force deletion.
- Worktree creation shows progress immediately and can be canceled during setup. Linked paths no longer duplicate registered worktrees. Chinese task labels shorten to fit narrow sidebars.

📝 Chats, files and the terminal
- **File references go into the original draft even if you switch chats** while choosing a file. You can keep typing in the current chat without interruption.
- A remote session with no path can no longer read or delete local history with the same ID. Restoring an archived chat in another window cancels a pending confirmation to delete it permanently.
- **Renaming a file or its parent folder preserves unsaved edits.** If the destination exists, CC GUI reports the conflict and keeps both copies. Text typed during a save stays in the editor.
- Stopping OpenCode while it loads settings or waits to connect prevents the prompt from being sent. After switching tabs, you can still press Esc to stop computer use tasks started in that window.
- Fixed dropped characters when pressing the same key rapidly in the integrated terminal. Closing a tab cancels any launch script still waiting to be sent.

⚙️ Settings, skills and web access
- **On desktop, the CLI configuration editor shows file paths and asks before reading the files.** If another app changes a file, CC GUI flags the conflict when you save and keeps your draft. Pi and OMP verify sign-out when you return to authentication settings without polling credentials.
- Settings in the same window save in order. If saving a channel fails, you can retry with your draft intact. A refresh started before a channel switch can no longer undo it.
- If a managed skill update fails, CC GUI tries to restore the previous version and shows the backup location if recovery fails. If a skill can’t be moved to the trash during removal, it stays installed.
- **After editing the port or access token, start or restart web access with one click.** If saving fails, CC GUI prompts you to retry. The old address and QR code disappear as soon as the old service stops.
