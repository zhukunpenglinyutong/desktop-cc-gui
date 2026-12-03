# #1575 Claude 会话终端标题回归测试报告

## 范围与环境

- 关联 [Issue #1575](https://github.com/zhukunpenglinyutong/desktop-cc-gui/issues/1575)。
- 交付基线为上游 `v1.2.8` 的 `be798aaec8e9631130d88b5347fb39f6a6c80ae1`。
- 自动化环境为 macOS arm64。报告中的终端环境为 Windows x64 和 Claude Code `2.1.330`。
- 修复前在本地开发分支运行新增的标题断言，测试因缺少 `agent-name` 失败。上游基线源码也仅追加 `custom-title`。修复后的结果来自本报告对应的上游交付分支。

## 测试用例

| 编号 | 操作与验收标准 | 结果 |
| --- | --- | --- |
| R01 | 对无末尾换行的会话改写中文和 emoji 标题，再清空。校验布置的消息内容、两类标题记录、会话 ID 和标题副本。 | 通过 |
| R02 | 在第二条 JSONL 记录部分写入后注入失败。校验原转录本和标题副本逐字节恢复。 | macOS 通过，Windows 未验证 |
| R03 | 模拟不属于本次写入的尾部内容、标题副本写入失败和外部标题更新。校验错误报告和原数据保留。 | macOS 通过 |
| R04 | 在 Windows 上保持另一写入句柄并尝试写标题，释放句柄后重试。校验冲突时文件未更改且可重试。 | 已实现 Windows 专用测试，未执行 |
| R05 | 从已命名的 Claude 会话分叉。校验文件末尾 `agent-name` 使用分叉名称和分叉 ID，重扫和数据库保留分叉标题。 | 通过 |
| R06 | 测试 CLI 记录回读、改名互斥、删除、旧库迁移、损坏元数据、扫描缓存及其他引擎的邻近用例。 | 通过 |
| R07 | Windows x64 上用 Claude Code `2.1.330`，依次实测改名、清空、分叉、按 ID 和名称恢复，以及 CLI 再次改名。 | 未执行 |

## 执行记录

```sh
cargo test --manifest-path src-tauri/Cargo.toml --lib -- \
  history::claude_sessions::tests history::reader::tests \
  history::scanner::tests engine::fork::tests
git diff --check
```

- 138 项通过，0 项失败，1 项忽略，1,501 项在筛选范围之外。原有忽略项为 `measure_real_session_payload`，用于手工载荷测量。
- 差异检查通过。文件级格式检查仅提示上游已有的一处断言换行，本次修改未涉及该断言。

## 终审与验收边界

Windows 写入使用同一可写句柄进行定位、写入和回滚。句柄存续期间仅共享读取，避免文件另开、替换或并行写入导致截断到其他内容。现有路径防护和回滚前长度复核保留。历史扫描继续使用原有标题来源，分叉仍使用同一写入函数。本次无新增子进程、网络访问或凭据读取。

自动化通过范围以执行记录为准。Windows 专用测试和目标版本终端显示需要在对应环境补验。若需回滚 Windows 文件共享策略，可单独撤销句柄修改并保留双记录写入。
