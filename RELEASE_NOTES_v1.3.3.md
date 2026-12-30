# CC GUI v1.3.3 · 2026-12-27

## 中文

⚡ 历史搜索与长对话
- **搜索常见短词时，优先查找最近更新的会话**，结果不足时继续搜索全部历史。在 macOS 上用 10 万条模拟消息搜索「代码」并取前 20 项，本次优化将后端耗时中位数从 83.5 毫秒降至 2.7 毫秒，不含前端等待和通信时间。
- 长对话连续调用工具时，减少对旧消息的反复检查。侧栏更新回复、重试和未读状态时，沿用已有的会话分组和排序。

💬 会话与引擎
- **会话可以复制或保存为 Markdown**。从侧栏、会话页签、聊天标题栏或命令面板打开导出弹窗，可选择是否包含思考和工具调用。检测到问答记录损坏时会停止导出并提示。
- **本地 Codex 旧会话需要其他供应商时，可用当前渠道创建分支续聊**。原会话保留，由你确认后手动发送。插件使用默认渠道续聊时也会核对供应商。
- 修复 Codex 续聊时 Fast 档位未生效的问题。WSL 新会话首次同步历史、Codex 历史解压或 Windows 上 Antigravity 纠正项目目录后，可以继续发送。
- **选择文件期间切换会话，文件引用会追加到原会话的草稿**，不会打断你在当前会话里的输入。
- **连续点击「压缩」只执行一次**。切换会话后可以单独压缩另一段对话。关闭原会话后，续接消息不会误发到当前会话。
- 修复本地 Codex 收到上一轮的结束通知时提前结束本轮回复或压缩的问题。OpenCode 加载配置或等待连接时点击停止，本轮消息不会再发出。
- 远端会话缺少路径时，不再读取或删除本机同一 ID 的历史。永久删除归档会话前，如果另一窗口已恢复该会话，原删除确认会自动失效。

🗂️ 文件、Git 与终端
- 可右键删除侧栏中待添加的 Worktree。已登记目录的链接路径不会重复列出。删除前会提示未合并的提交，Git 拒绝删除分支时会保留分支。
- 勾选提交时，如果文件被意外删除，应用会停止提交并保留暂存内容。撤销更改只处理指定文件，跳过嵌套仓库。
- **重命名文件或上级目录时保留未保存的修改**。目标已存在时会提示冲突，保留两边的内容。保存期间继续输入的文字也会留在编辑器里。
- **「变更」面板为同一工作区的每个 Git 仓库分别保留提交草稿**。切换仓库时，尚未确认的「撤销更改」会自动取消。提交完成后，新输入的草稿仍会保留。
- 创建 Worktree 时立即显示进度行，准备期间也可以取消。取消后，迟到的进度通知不会再把任务标为成功。
- 修复内置终端快速连按相同按键时漏字的问题。关闭终端页签后，尚未发送的启动脚本不会再执行。

⚙️ 设置、技能与 Web 访问
- **同一窗口里连续修改多项设置时，改动按顺序保存**，避免互相覆盖。渠道保存失败后，弹窗保留草稿和错误提示，可直接重试。
- Pi 和 OMP 在你返回相应引擎的认证页时核对登出结果，取消了登出后的定时凭据检查。
- 更新托管技能时，如果替换文件失败，应用会尝试恢复原版本，无法恢复时会提示备份位置。卸载时如果无法移入回收站，技能会保留在原处。
- **修改端口或访问凭证后，单击一次即可启动或重启 Web 访问**。应用会先保存设置，保存失败时提示重试。重启时旧服务一旦停止，旧地址和二维码就会收起。

## English

⚡ History search and long conversations
- **Searches for common short terms check recently updated conversations first**, then search the full history if needed. In a macOS benchmark with 100,000 synthetic messages, the median time the backend took to find the first 20 results for “代码” fell from 83.5 ms to 2.7 ms. This excludes frontend delays and communication time.
- Consecutive tool calls in long conversations require fewer scans of earlier messages. The sidebar reuses existing groups and sort order when reply, retry or unread status changes.

💬 Conversations and engines
- **Copy or save a conversation as Markdown** from the sidebar, chat tab, title bar or command palette. Choose whether to include reasoning and tool calls. Export stops with a warning if a question or answer is damaged.
- **Resume a local Codex conversation on a different provider by creating a branch.** The original stays intact and you decide when to send. Plugins using the default channel also check the provider on resume.
- Codex now applies your Fast setting when resuming a conversation. You can keep sending messages after the first WSL history sync, Codex history decompression or a project path correction in Antigravity on Windows.
- **File references go into the original draft even if you switch chats** while choosing a file. You can keep typing in the current chat without interruption.
- **Clicking Compact repeatedly starts just one compaction.** You can still compact another conversation independently. If you close the original chat, CC GUI won’t send its follow-up to another conversation.
- In local Codex sessions, a late completion notice from a previous turn no longer cuts short the current reply or compaction. Stopping OpenCode while it loads settings or waits to connect prevents the prompt from being sent.
- A remote session with a missing path can no longer read or delete local history with the same ID. Restoring an archived session in another window cancels any pending confirmation to delete it permanently.

🗂️ Files, Git and the terminal
- Right-click a worktree in the sidebar to delete it before adding it. Linked paths to a registered checkout no longer create duplicate entries. CC GUI warns about unmerged commits and keeps the branch if Git refuses deletion.
- If a selected file disappears during commit preparation, CC GUI stops and preserves the staged changes. Discarding changes targets exact filenames and skips nested repositories.
- **Renaming a file or its parent folder preserves unsaved edits.** If the destination already exists, CC GUI reports the conflict and keeps both copies. Text typed during a save stays in the editor.
- **The Changes panel keeps a separate commit draft for each Git repository in a workspace.** Switching repositories cancels pending discard confirmations. Finishing a commit leaves any new draft intact.
- Worktree creation shows a progress row immediately. You can cancel during setup, and late progress updates no longer mark a canceled task as successful.
- Fixed dropped characters when pressing the same key in quick succession in the integrated terminal. Closing a terminal tab cancels any launch script still waiting to be sent.

⚙️ Settings, skills and web access
- **Settings changes in the same window now save in order** so they don’t overwrite one another. If a channel fails to save, the dialog keeps your draft and shows the error so you can retry.
- Pi and OMP now verify sign-out when you return to the engine’s authentication settings. CC GUI no longer polls credentials after a sign-out request.
- If CC GUI can’t replace a managed skill’s files during an update, it tries to restore the previous version and shows the backup location if recovery fails. The skill stays installed if it can’t be moved to the trash during removal.
- **After editing the port or access token, click once to start or restart web access.** CC GUI saves the settings first and prompts you to retry if saving fails. During a restart, the old address and QR code disappear as soon as the old service stops.
