# fnm_multishells 扫描阻塞 CLI 启动：修复计划

> 评审后的修改见 [CLI 查找：评审问题修复计划](2026-12-29-cli-lookup-review-fixes.md)。查找顺序、缓存、停止发送和引擎列表状态以新计划为准。

日期：2026-12-25。对应 [Issue #1678](https://github.com/zhukunpenglinyutong/desktop-cc-gui/issues/1678)。基线：`v1.3.2`（`da9cad417`）。

## 问题

Windows 上发送消息前，`engine::resolve::cli_search_path()` 会同步遍历 `%LOCALAPPDATA%\fnm_multishells`，扫描结束才创建 CLI 进程。fnm 每开一个终端就在这里留下一个目录联接，且不会清理。该目录积累到 36 万个条目时，会话长时间停在“响应中”。

| 原因 | 证据 |
| --- | --- |
| 对每个链接做 `is_dir()`，每次都要跟随到目标 | 抽样约 1.6 ms / 个；仅枚举 363,672 个条目，首次 35.6 s，有系统缓存时 1.7 s |
| 去重时逐条线性比较，整体 O(n²) | 等价 C# 小样本：1000 / 2000 / 4000 条为 26 / 109 / 425 ms |
| 缓存命中后仍重新检查目录并去重 | `build_seed_search_paths` 在每次调用时执行 |
| 并发请求各自扫描；锁被占用时，即使缓存有效也会重扫 | `cached_extra_search_paths` 使用 `try_lock`，计算过程不在锁内 |
| 全部链接拼入子进程 `PATH` | `PATH` 为 32,660 字符时 `claude --version` 正常，32,985 字符时以 `0xC06D007E` 退出 |

最后一条说明扫描即使完成，CLI 也无法启动。

另外，原实现只识别 `%LOCALAPPDATA%\fnm`，不识别 `FNM_DIR` 和 fnm 的默认目录 `%APPDATA%\fnm`，这些用户只能靠 `fnm_multishells` 找到 CLI。因此不能只删除扫描。

## 方案

1. **先查真实安装目录。** 依次读取 `FNM_MULTISHELL_PATH`、各 fnm 根目录的 `aliases/default` 与 `node-versions/*/installation`。根目录包括 `FNM_DIR`、`%APPDATA%\fnm`、`%LOCALAPPDATA%\fnm`、`%USERPROFILE%\.fnm`。
2. **后台完整扫描 `fnm_multishells`。** 不限条数，不因超时提前结束。只读取链接指向，不进入目标；按目标去重后，每个目标只检查一次。
3. **没找到时等待完整扫描。** 已知目录里没有目标 CLI（或子进程需要的 Node）时，等扫描完成再查一次，然后才能得出“找不到”的结论。等待时让出异步工作线程，不影响其他会话。
4. **增量复用。** 每次仍枚举全部条目，只重新读取新增或修改过的链接。读取失败的链接不缓存，记录数量，下次重试。
5. **引擎列表不等待扫描。** `list_engines` 先返回已知结果；扫描发现新目录后发送 `engine://search-paths-changed`，`ipc.ts` 转成现有的 `ccgui:cli-config-changed`，复用原有刷新流程。
6. **去重改用哈希集合，搜索目录缓存改为单次计算。** 保持原有顺序和 Windows 大小写规则。
7. **去掉重复的 `PATH` 查找。** 搜索路径已包含进程 `PATH`，未命中后不再重查一遍。

## 必须成立的条件

- `fnm_multishells` 中任一有效链接指向的目录，在扫描完成后都能被搜索到，与条目数量和位置无关。
- 完整扫描结束前，不返回“找不到 CLI”。
- 同一时刻最多一个扫描；并发等待者共用同一次结果。
- 已知目录能找到 CLI 时，启动不等待扫描。
- 链接改指向、失效、被删除或读取失败，都不会让后续扫描漏掉有效目录。

## 改动范围

- `src-tauri/src/engine/resolve.rs`、`src-tauri/src/engine/resolve/fnm.rs`（新增）
- `src-tauri/src/engine/mod.rs`、`src-tauri/src/lib.rs`、`src-tauri/src/event_sink.rs`
- `src/lib/ipc.ts`
- `docs/ui-ux-spec.zh-CN.md`

不改 IPC 命令签名、插件 SDK、数据库、用户配置和第三方依赖。

## 不在本次范围

- CLI 查找顺序：Windows 上仍先查已知目录，再查 `PATH`，避免用户启动到另一个版本。
- `npm config get prefix` 探测耗时：另行处理。
- 清理用户的 `fnm_multishells`：由 fnm 或用户处理，应用不删除。

## 验证

环境：Windows 11，fnm 使用自定义 `FNM_DIR`，`fnm_multishells` 约 36.4 万个条目。Rust 为调试构建。

| 项目 | 修复前 | 修复后 |
| --- | --- | --- |
| 冷启动查找 Claude 并生成子进程 `PATH` | 80 s 内未完成（`send_path` 测试停在启动前） | 约 2.1 s，其中计算搜索目录 2.0 s（含 `npm config get prefix`） |
| 子进程 `PATH` 长度 | 随链接数增长 | 2,541 字符 |
| `list_engines` 测试（10 s 上限） | 超时 | 通过，整项 7.3 s |
| 后台首次完整扫描 | — | 363,782 个链接全部读取，得到 7 个目录，454 s（同时在编译，CPU 占满） |
| 后台增量扫描 | — | 11.2 s（同上） |

自动化测试覆盖：大量链接中只有最后一个指向独有目录、并发单次扫描、已知目录不等待而未命中必须等待、链接改指向 / 失效 / 删除、根目录读取失败、fnm 安装目录顺序、去重顺序与大小写、等待时让出异步线程，以及前端刷新事件。

## 已知限制

- CLI 只存在于 `fnm_multishells` 指向的特殊位置时，首次查找仍要等完整扫描，条目很多时可能需要几分钟。
- `npm config get prefix` 仍会在缓存过期后重新执行，本机每次约 1.2–1.4 s。
- `send_path` 的假 CLI 是 POSIX shell 脚本，在 Windows 上不能用来验证发送链路。
