<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/illustrations/01-hero-zh-dark.webp" />
  <img alt="atlas 项目的侧栏按会话显示引擎图标，右侧展开了引擎列表和 Claude Code 的模型与推理强度菜单" src="./assets/illustrations/01-hero-zh-light.webp" />
</picture>

---

<div align="center">

<img src="./public/app-icon.png" width="120" alt="CC GUI 图标" />

# CC GUI

<a href="https://trendshift.io/repositories/25546"><img src="https://trendshift.io/api/badge/repositories/25546" alt="CC GUI on Trendshift" width="250" height="55"/></a>
<a href="https://atomgit.com/zhukunpenglinyutong/desktop-cc-gui"><img src="https://atomgit.com/zhukunpenglinyutong/desktop-cc-gui/star/new_badge.svg" alt="AtomGit G-Star" width="250" height="54"/></a>

**把 Claude Code、Codex 等编程 CLI 放在同一个桌面窗口里，边聊需求，边看代码和 Git 差异。**

[English](./README.md) · **简体中文**

[![最新版本](https://img.shields.io/github/v/release/zhukunpenglinyutong/desktop-cc-gui?style=flat-square&label=release)][download] ![macOS、Windows 和 Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-5865f2?style=flat-square) [![MIT 许可证](https://img.shields.io/badge/license-MIT-24885e?style=flat-square)](./LICENSE) [![GitHub 星标](https://img.shields.io/github/stars/zhukunpenglinyutong/desktop-cc-gui?style=flat-square)](#star-history)

[**下载桌面版**][download] · [快速开始](#快速开始) · [功能介绍](#功能介绍) · [支持的引擎](#支持的引擎) · [开发与贡献](#开发与贡献) · [反馈][issues]

</div>

## 快速开始

在 [GitHub Releases][download] 或 [AtomGit 镜像][mirror] 下载 CC GUI。只需准备一个你想用的编程 CLI。

| 系统 | 选择安装包 |
| --- | --- |
| macOS | Apple 芯片选 `_aarch64.dmg`，Intel 芯片选 `_x86_64.dmg` |
| Windows | x64 选 `_x64-setup.exe`，Arm64 选 `_arm64-setup.exe` |
| Linux x86_64 | `.AppImage` 或 `.rpm`（需要 rpm 4.14 及以上） |

1. **连接引擎。** 安装一个[支持的 CLI](#支持的引擎)，按它的说明登录，或在 **设置 → CLI 管理** 中配置可用的供应商渠道。
2. **打开项目。** 点击侧栏的 **添加工作区**，选择项目文件夹，再点 **新建会话**。
3. **发出第一条消息。** 在输入框下方选择引擎和模型。输入 `@` 选中项目里的文件，试试「这个文件负责什么？请指出调用它的地方，先别改代码。」

> 找不到某个引擎？本地会话的菜单只列出已启用、且应用能找到的 CLI。打开 **设置 → CLI 管理**，检查它的开关和可执行文件路径。

## 赞助商

<table>
<tr>
<td width="210" align="center"><a href="https://hunyuan.tencent.com/"><picture><source media="(prefers-color-scheme: dark)" srcset="./docs/images/sponsors/hunyuan-dark.svg" /><img src="./docs/images/sponsors/hunyuan-light.svg" alt="腾讯混元" width="184" /></picture></a></td>
<td><a href="https://hunyuan.tencent.com/"><b>腾讯混元（Tencent Hunyuan）</b></a>是腾讯自研的大模型，具备强大的中文创作、复杂语境下的逻辑推理和可靠的任务执行能力，覆盖生文、生图、生视频和生 3D 等多模态能力。</td>
</tr>
<tr>
<td width="210" align="center"><a href="https://klingai.com/"><picture><source media="(prefers-color-scheme: dark)" srcset="./docs/images/sponsors/kling-dark.svg" /><img src="./docs/images/sponsors/kling-light.svg" alt="可灵 AI" width="184" /></picture></a></td>
<td><a href="https://klingai.com/"><b>可灵 AI</b></a> 是快手推出的 AI 创意生产力平台，提供原生 4K 视频生成、动作控制、首尾帧、图片生成等 AI 创作能力，助力灵感成真。</td>
</tr>
</table>

> 想出现在这里？赞助合作请联系 [kz298@nau.edu](mailto:kz298@nau.edu?subject=CC%20GUI%20Sponsorship)

## 功能介绍

### 在对话里查看工具调用

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/illustrations/02-chat-zh-dark.webp" />
  <img alt="用户要求搜索忽略大小写和首尾空格。展开的工具调用显示读取、编辑、写入和运行测试的过程，三项测试通过" src="./assets/illustrations/02-chat-zh-light.webp" />
</picture>

让 AI 修复搜索时，展开工具调用就能看到它读了哪些文件、改了什么，以及测试命令的原始输出。回复还在生成时，可以把下一条消息加入队列，也可以中断当前任务。

<details>
<summary>多会话、附件与历史记录</summary>

- 侧栏按工作区整理会话。不同标签页可以分别选择模型和推理强度，具体选项取决于引擎。
- 用 `@` 引用项目文件，粘贴图片作为附件。输入 `/` 可以查看当前引擎可用的命令和技能。
- 重新打开项目后可以从历史记录继续。在 Claude Code、Codex 和 DeepSeek Harness 的本地会话里，还可以从旧消息分叉，保留原来的对话。

</details>

### 在提交前核对代码

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/illustrations/03-git-zh-dark.webp" />
  <img alt="Git 面板中四个文件有改动，搜索实现和测试已暂存。差异视图显示新增的去空格和小写转换逻辑" src="./assets/illustrations/03-git-zh-light.webp" />
</picture>

这里有四个文件改动，这次只想提交搜索逻辑和测试。点开 `src/search.ts` 核对增删行，勾选它和 `src/search.test.ts`，其余改动留到下次。也可以从文件树打开编辑器，在内置终端重跑测试，再回到 Git 面板提交。

### 用插件扩展工作区

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/illustrations/04-plugins-zh-dark.webp" />
  <img alt="插件市场列出会话自动命名、React Doctor 和 Token 速度表，旁边展开了 React Doctor 声明的五项权限" src="./assets/illustrations/04-plugins-zh-light.webp" />
</picture>

在 **插件 → 市场** 中查找工具，打开详情查看作者和权限。例如，React Doctor 可以在右侧面板展示检查结果，还会请求运行 `npx` 和 `node`。只安装你信任的插件。

有自己的想法？打开工作区，点 **创建插件**，在新会话里描述需要的功能。也可以直接使用 [插件 SDK](./packages/plugin-sdk)，参考[开发指南](./docs/plugin-development-guide.zh-CN.md)和[插件目录](https://github.com/zhukunpenglinyutong/ccgui-plugins)。

## 支持的引擎

[Claude Code](https://code.claude.com/docs/en/cli-reference) · [Codex CLI](https://github.com/openai/codex) · [Kimi CLI](https://www.kimi.com/code/docs/en/) · [Grok CLI](https://x.ai/cli) · [Pi CLI](https://pi.dev/docs/latest/usage) · [OMP CLI](https://omp.sh) · [DeepSeek Harness](https://github.com/deepseek-ai/dsh) · [Antigravity CLI](https://www.antigravity.google/docs/cli/headless/) · [OpenCode](https://opencode.ai/docs/) · [Qoder 全球版](https://docs.qoder.com/en/cli/using-cli) / [国内版](https://docs.qoder.com/zh/cli/using-cli) · [MiniMax Code](https://agent.minimax.cn/docs/cli/quick-start) · [CodeBuddy CLI](https://copilot.tencent.com/)

<details>
<summary>对照各引擎的权限模式和使用限制</summary>

下表列出本地工作区可选的权限模式。不同 CLI 对同一模式的处理可能不同。选择「全部跳过」时，引擎可能直接执行操作。

| 引擎 | 权限模式 |
| --- | --- |
| Claude Code、Codex CLI、MiniMax Code | 自动、手动、计划模式、全部跳过 |
| Kimi CLI、OMP CLI、Antigravity CLI、OpenCode、CodeBuddy CLI | 自动、计划模式、全部跳过 |
| DeepSeek Harness | 自动、计划模式 |
| Pi CLI | 自动 |
| Grok CLI、Qoder（全球版和国内版） | 全部跳过 |

- **Codex** 在本地通过 `app-server` 接收增量回复和提问。Codex 和部分 [OMP 模型](./docs/omp-fast-mode.md)可开启 Fast 模式。
- **Kimi** 的本地提问卡支持多题、多选，答案限于给定选项。WSL 工作区不支持提问卡和计划模式。
- **DeepSeek Harness** 在 DSH 中配置模型和密钥。CC GUI 可连接本机的 `dsh web` 服务或自动启动它。
- **MiniMax Code** 用 `mcode login` 登录。本地使用 `mcode acp`，图片通过文件路径交给引擎读取。WSL 下只支持自动和全部跳过。
- 流式输出、图片理解、推理强度和用量显示还取决于 CLI 版本、所选模型及供应商。

</details>

<details>
<summary>配置供应商渠道、导入 CC Switch 或接入 API Route</summary>

- 在 **设置 → CLI 管理** 里选择引擎和渠道。Claude Code、Codex 和 Grok 支持从 [CC Switch](https://github.com/farion1231/cc-switch) 导入渠道。Pi 和 OMP 支持在设置中使用 API Key 或 OAuth 登录。
- 使用 [API Route](https://www.api-route.com) 时，在控制台创建密钥，选择同名预设。Claude 使用兼容 Anthropic 的根地址，Codex 使用 `/v1` 和 Responses 协议。按密钥可用范围选择模型，详见[接入指南](https://www.api-route.com/zh/docs/quickstart)。

</details>

## 数据与远程访问

设置和会话记录默认保存在本机。发送消息时，所选 CLI 会按你的配置将提示词、文件内容或工具结果等上下文发送给模型服务。请先检查工作区、渠道和权限。

需要从手机或另一台电脑继续时，在桌面端打开 **设置 → 远程访问**，按提示连接设备。请妥善保管配对密钥，避免公开访问链接或二维码。

## 开发与贡献

准备 [Node.js](https://nodejs.org/) 22.13+、[pnpm](https://pnpm.io/) 10.29.3、[Rust](https://rustup.rs/) stable 和 [Tauri 2 平台依赖](https://v2.tauri.app/start/prerequisites/)。

```sh
git clone https://github.com/zhukunpenglinyutong/desktop-cc-gui.git
cd desktop-cc-gui
pnpm install
pnpm dev
```

`pnpm dev` 启动完整桌面应用，前端开发服务器使用 `1420` 端口。首次运行需要编译 Rust 后端。

<details>
<summary>项目结构、验证与打包</summary>

- React 和 TypeScript 功能模块在 [src/features](./src/features)，通用组件在 [src/components](./src/components)，Rust 后端和引擎适配器在 [src-tauri/src](./src-tauri/src)。
- `pnpm build` 检查类型并构建前端。`pnpm test` 依次运行 Node 和 Vitest 测试。Rust 测试用 `cargo test --manifest-path src-tauri/Cargo.toml`。
- `pnpm build:mac` 构建签名的 macOS 安装包。各平台发布流程见 [release.yml](./.github/workflows/release.yml)。

[界面与交互规范](./docs/ui-ux-spec.zh-CN.md) · [工程验证指南](./docs/invariants.zh-CN.md) · [浏览器回放测试](./tests/browser/README.md)

</details>

提交 PR 请从版本号最高的 `vX.Y.Z` 开发分支切出，并以该分支为目标。详见[贡献指南](./CONTRIBUTING.md)。问题和建议欢迎提交至 [Issues][issues]，安全问题请按 [SECURITY.md](./SECURITY.md) 私密报告。

## 致谢

<a href="https://github.com/zhukunpenglinyutong/desktop-cc-gui/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=zhukunpenglinyutong/desktop-cc-gui" alt="CC GUI 贡献者" />
</a>

感谢所有贡献者和 [LINUX DO](https://linux.do/) 社区的反馈，以及 [AtomGit][mirror] 提供的国内镜像和 G-Star 认证。

本项目最初源自 [CodexMonitor](https://github.com/Dimillian/CodexMonitor)，自 v1.0.0 起已完全重写。用量统计与限额查询参考了 [TokenTracker](https://github.com/xiufengsun/tokentracker)，模型价格表来自 [LiteLLM](https://github.com/BerriAI/litellm)。详见[第三方声明](./THIRD_PARTY_NOTICES.md)。

## Star History

[![Star History Chart](https://star-history.dera.page/svg?repos=zhukunpenglinyutong/desktop-cc-gui&type=date&legend=top-left)](https://star-history.dera.page/#zhukunpenglinyutong/desktop-cc-gui&type=date&legend=top-left)

[返回顶部 ↑](#cc-gui) · [MIT 许可证](./LICENSE)

[download]: https://github.com/zhukunpenglinyutong/desktop-cc-gui/releases/latest
[mirror]: https://atomgit.com/zhukunpenglinyutong/desktop-cc-gui
[issues]: https://github.com/zhukunpenglinyutong/desktop-cc-gui/issues
