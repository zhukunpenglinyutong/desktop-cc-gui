# 在终端查找 CC GUI 创建的 Claude 会话

在创建会话的工作区和同一个 Claude Code 环境中运行以下命令。选择器会包含 SDK 会话，可按标题或原提示搜索，然后按 Enter 打开。

## macOS、Linux 或 WSL

```sh
CLAUDE_CODE_ENTRYPOINT=sdk-cli claude --resume
```

## Windows PowerShell

```powershell
$previousEntrypoint = $env:CLAUDE_CODE_ENTRYPOINT
try {
    $env:CLAUDE_CODE_ENTRYPOINT = 'sdk-cli'
    claude --resume
} finally {
    $env:CLAUDE_CODE_ENTRYPOINT = $previousEntrypoint
}
```

这个命令使用 Claude Code 的内部入口设置，适用于已验证的 macOS Claude Code 2.1.333。它会扩大本次选择器范围，可能同时列出其他 SDK 或自动化会话。入口设置也随本次 Claude 进程保留，因此不建议将它加入全局环境配置。PowerShell 写法会在 Claude 退出后恢复调用终端的原值，尚未在 Windows 实机验证。

如果当前版本不支持这种方式，在侧栏会话右键选「复制 Claude 续接命令」，回到该会话的工作区目录粘贴执行 `claude --resume <UUID>`。在其他目录执行也能打开这段对话，但 Claude 会以当前目录继续读写文件（macOS Claude Code 2.1.334 实测）。**裸 `claude --resume` 的默认可见性仍未修复**，受支持的长期方案需要 Claude Code 提供筛选开关。 [Claude Code 会话文档](https://code.claude.com/docs/en/sessions#where-the-session-picker-looks) · [Claude Code 上游需求 #84421](https://github.com/anthropics/claude-code/issues/84421)
