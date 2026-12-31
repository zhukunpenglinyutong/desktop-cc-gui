# CC GUI v1.3.4 · 2026-12-31

## 中文

📂 文件与对话
- **在对话旁查看和编辑文件**。从文件树、文件页签或编辑器选择「在右侧分栏打开」，也可把文件或文件页签拖到对话区的左、右边缘。两栏可以调整宽度或交换位置。切换会话时文件仍在原处，引用选区后也能继续对照原文。
- **从文件树把文件或目录拖进输入框**，即可在光标处插入路径引用。分屏时，引用只会插入松手位置对应的会话，不会自动发送。
- 在聊天顶栏的「更多」菜单中，可以隐藏或恢复「导出为 Markdown」按钮。隐藏后仍可从菜单导出，应用会记住你的选择。
- 修复部分略小于 1 MB 的图片大小显示为「1024.0 KB」的问题（#1695）。

🗂️ 工作区与侧栏
- **新建会话直接沿用当前工作区**。从侧栏、页签栏「＋」或快捷键新建时，当前工作区不可用就使用侧栏首个可用工作区。要在其他目录新建，点击对应工作区或 Worktree 行的「＋」。
- **右键点击分组**可以移入已有工作区、重命名或删除分组。删除分组后，工作区移回「未分组」，文件和会话都会保留。桌面端还可以在空分组里添加目录并直接新建会话。
- 在侧栏或「设置 → 工作区」新建分组时，输入有效名称后点击空白处即可保存，留空则取消。侧栏里，组内工作区与未分组工作区左对齐，空分组展开后只占一行。
- **会话可按「创建时间」或「最后更新」正序或倒序排列**。按创建时间排序时，续聊不会改变会话的位置。所有工作区共用排序偏好，同一菜单还可筛选引擎或按引擎分组。
- 一键收起所有工作区和 Worktree，再点一次恢复之前展开的项目。「已归档」固定在侧栏底部的「设置」上方，支持拖入工作区归档。返回列表时保留已加载的会话和滚动位置。
- **Worktree 被锁定、分支已切换或状态不明时，仍可确认删除目录**。强制删除保留本地分支，但会丢弃未提交的改动。如果没有分支或标签保留当前的分离提交，应用会在删除前提示该提交可能无法找回。已添加的 Worktree 可选「仅移除登记」来保留目录。

💬 会话与任务进度
- 侧栏「进行中」的会话标题统一显示为一行，悬停可查看完整标题。只有当前会话展开显示引擎、状态和工作区。其他会话仍显示待处理提示，收起列表后也能看到待处理数量。
- **文件变更、子代理和任务集中在输入框上方**。点击可在浮层中查看详情，用方向键浏览，按 Esc 逐层返回。子代理的「失败」「超时」「已停止」状态分别显示，均不计入成功数。
- 文件可按累计增删行数排序。点开文件可预览本次会话中最近一次已确认的编辑，列表中的行数仍统计该文件的全部改动。

🖥️ 桌面与设置
- **关闭主窗口后，会话和终端继续运行**。在 macOS 上点程序坞图标恢复，在 Windows 和 Linux 上从系统托盘恢复。托盘不可用时，窗口会最小化到任务栏。要完全退出，可在命令面板（⌘K / Ctrl+K）或托盘菜单选择「退出 CC GUI」并确认。
- 点击侧栏底部的太阳或月亮按钮，即可切换并保存浅色或深色主题。要恢复「跟随系统」，请前往「设置 → 通用 → 外观」。
- **自动性能诊断默认关闭**，升级时保留已保存的选择。关闭后停止采样和状态栏轮询，并清空诊断记录。如需保留记录，请先导出。

## English

📂 Files and chat
- **View and edit files alongside a conversation.** Choose “Open to the right of chat” from the file tree, a file tab or the editor, or drag a file or file tab to either edge of the chat area. Resize the panes or swap sides. The file stays open when you switch chats, and quoted text stays selected for reference.
- **Drag a file or folder from the file tree into the message box** to insert a path reference at the cursor. In split view, only the chat you drop it into gets the reference. Nothing is sent automatically.
- Hide or restore the “Export as Markdown” button from the chat header’s “More” menu. CC GUI remembers your choice, and you can still export from the menu when the button is hidden.
- Fixed an issue where some images just under 1 MB appeared as “1024.0 KB” (#1695).

🗂️ Workspaces and sidebar
- **New chats open in your current workspace** from the sidebar, the tab bar’s + button or the keyboard shortcut. If the current workspace is unavailable, CC GUI uses the first available one in the sidebar. To start elsewhere, click + next to a workspace or worktree.
- **Right-click a group** to move existing workspaces into it, rename it or delete it. Deleting a group moves its workspaces to “Ungrouped” and keeps files and conversations intact. On desktop, you can also add a folder to an empty group and start a chat there in one step.
- When creating a group in the sidebar or Settings → Workspaces, enter a valid name and click outside the field to save. Leave it blank to cancel. Grouped and ungrouped workspaces now line up, and expanded empty groups show just one row.
- **Sort conversations by creation time or last update**, newest or oldest first. Sorting by creation time keeps chats in place when you resume them. All workspaces share the sort order. The same menu lets you filter or group chats by engine.
- Collapse all workspaces and worktrees with one click, then click again to restore the ones you had open. “Archived” now sits just above Settings at the bottom of the sidebar. Drag a workspace there to archive it. Returning to the list preserves loaded conversations and your scroll position.
- **You can now confirm worktree removal** even if the worktree is locked, the branch has changed or Git can’t verify its state. Forced removal keeps local branches but discards uncommitted changes in the folder. If no branch or tag contains the detached HEAD commit, CC GUI warns you about the risk of losing it before asking you to confirm. For registered worktrees, choose “Remove registration only” to keep the folder.

💬 Conversations and task progress
- Titles in the sidebar’s “Active” list fit on one line. Hover to see the full title. Only the selected chat expands to show its engine, status and workspace. Other chats still show pending actions, and the pending count stays visible when you collapse the list.
- **Review file changes, subagents and tasks above the message box.** Click to open a panel, use the arrow keys to browse and press Esc to go back one level. Failed, timed-out and stopped subagents have distinct labels and no longer count as successful.
- Sort files by total lines added and removed. Open a file’s details to preview its latest confirmed edit in this chat. The line counts cover all changes to that file in the chat.

🖥️ Desktop and settings
- **Closing the main window keeps chats and terminals running.** Reopen it from the Dock on macOS or the system tray on Windows and Linux. If the tray is unavailable, the window minimizes to the taskbar. To exit completely, choose “Quit CC GUI” in the command palette (⌘K / Ctrl+K) or tray menu and confirm.
- Click the sun or moon at the bottom of the sidebar to switch and save your light or dark theme. To follow the system again, choose “System” in Settings → General → Appearance.
- **Automatic performance diagnostics are off by default.** Upgrades preserve your saved preference. Turning diagnostics off stops sampling and status bar polling and clears the diagnostic history. Export any records you need first.
