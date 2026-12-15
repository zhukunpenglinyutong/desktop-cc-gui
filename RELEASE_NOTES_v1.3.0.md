# CC GUI v1.3.0 · 2026-12-15

## 中文

✨ 对话与阅读
- **新增「始终显示回复明细」**（#1622）。在「设置 → 通用」开启后，每条已完成回复下方都会显示时间、耗时、用量和模型。默认仍在悬停时显示。下一轮开始后，之前的回复明细也能继续查看。
- **Markdown 预览记住每个文件的阅读位置**（#1638）。切回已打开的页签，或进入编辑模式后未改动就返回预览，都可以接着读。手动滚动或查找定位后，图片加载不会再把你拉回旧位置。

🗂️ 上下文压缩与会话历史
- **本地 Codex 使用原生压缩命令**（#1628）。点击「压缩」或触发自动压缩时，应用直接调用 Codex App Server。停止时会请求中断当前压缩，给 Codex 时间保存记录。重开会话后，已识别的压缩摘要显示为「已压缩上下文」，最后一条真实回复仍保留明细和分支入口。
- **Pi 和 OMP 的压缩记录显示为一行灰色提示**（#1620）。即使摘要为空也能看到压缩发生的位置。升级后会更新相关旧会话的侧栏计数和搜索索引，保留自定义标题。已隐藏的插件内容不会因摘要原样引用而重新出现在搜索结果中。
- **跨端查看正在进行的对话时，保留完整回复**。历史页晚到时，同一段回复只显示一次。即使新回复开头与压缩前的回答相同，后续文字也能接上原来的开头。

🛠️ 工具调用与文件改动
- **同名工具并发执行时，结果按调用编号配对**（#1625）。从另一台设备中途加入也能看到对应的成功或失败结果。重开 Pi 和 OMP 会话后，失败的编辑仍保留错误信息。
- **编辑部分失败时，只统计确认写入的文件**。「已编辑」按文件显示可用的增删行数，插件通知在有对应差异时附上预览。同一次调用里的相对路径和绝对路径指向同一文件时只计一次，多次编辑的增删行数仍会累加。
- **修复暂存状态变化后差异预览空白**。变更列表里仍有记录但文本差异为空时，会再核对一次仓库状态并跟随文件所在的分组。部分暂存时保留所选分组，区分「没有变更」「读取失败」和「暂时无法显示差异」，点击文件可以重试。

🪟 Windows 修复
- **Antigravity 旧会话保留原工作区**（#1640）。新建会话、续聊或撤销附加目录授权时，避免旧会话被移到其他项目。单条损坏的归属记录也不会中断其他会话的扫描。
- **修复内置终端启动时报「参数错误」**（#1627）。系统环境变量包含多段值时，启动终端前会先处理其中的空字符，避免出现系统错误 87。

## English

✨ Chat and reading
- **Always show reply details** (#1622). Enable this in Settings → General to keep the time, duration, token usage and model visible under each completed reply. Hover remains the default. Details for earlier replies stay available while the next reply streams.
- **Markdown previews remember your place in each open file** (#1638). Pick up where you left off when switching tabs or returning from edit mode without making changes. Once you scroll or jump to a search result, loading images won't pull you back to the old position.

🗂️ Context compaction and history
- **Local Codex sessions use native compaction** (#1628). Manual and automatic compaction now go through Codex App Server. Stop requests an interrupt and gives Codex time to save the turn. When you reopen a session, recognized summaries appear as compaction markers. Reply details and the fork action stay with the last actual reply.
- **Pi and OMP show each compaction as a single gray line** (#1620), even when the summary is empty. Upgrading refreshes sidebar counts and search indexes for affected sessions while preserving custom titles. Hidden plugin content stays out of search results when a summary quotes it verbatim.
- **Follow a live conversation from another device without losing the start of a reply**. Late history loads show overlapping text once and preserve the full new reply even if it begins with the same words as the answer before compaction.

🛠️ Tool calls and file changes
- **Parallel calls to the same tool match results by call ID** (#1625), including when you join from another device while a tool is running. Failed edits retain their error details when you reopen a Pi or OMP session.
- **Partial edits count only confirmed writes**. The edited files list shows line counts per file when available. Plugin notifications include a preview when the tool reports a diff for that file. Relative and absolute paths to the same file count once per call. Line counts still add up across separate edits.
- **Fixed a blank diff preview after the staging state changes**. When a file is still listed but its text diff is empty, CC GUI re-checks the repository state and follows the file's group. With partial staging the selected group stays, and “No changes”, a load error and “diff unavailable” are shown as distinct messages. Click the file to try again.

🪟 Windows fixes
- **Antigravity sessions stay in their original workspace** (#1640) when you start or resume a conversation or revoke access to an additional directory. A damaged workspace record no longer stops other sessions from being scanned.
- **Fixed “The parameter is incorrect” when opening the integrated terminal** (#1627). CC GUI handles embedded null characters in multi-value environment variables before starting the terminal, preventing Windows error 87.
