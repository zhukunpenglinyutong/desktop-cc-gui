<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/illustrations/01-hero-en-dark.webp" />
  <img alt="The atlas project sidebar shows sessions by engine next to the CLI picker and Claude Code’s model and effort controls" src="./assets/illustrations/01-hero-en-light.webp" />
</picture>

---

<div align="center">

<img src="./public/app-icon.png" width="120" alt="CC GUI logo" />

# CC GUI

<a href="https://trendshift.io/repositories/25546"><img src="https://trendshift.io/api/badge/repositories/25546" alt="CC GUI on Trendshift" width="250" height="55"/></a>
<a href="https://atomgit.com/zhukunpenglinyutong/desktop-cc-gui"><img src="https://atomgit.com/zhukunpenglinyutong/desktop-cc-gui/star/new_badge.svg" alt="AtomGit G-Star" width="250" height="54"/></a>

**Run Claude Code, Codex and other coding CLIs in one desktop app. Follow the conversation, inspect files and review Git diffs side by side.**

**English** · [简体中文](./README.zh-CN.md)

[![Latest release](https://img.shields.io/github/v/release/zhukunpenglinyutong/desktop-cc-gui?style=flat-square&label=release)][download] ![macOS, Windows and Linux](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-5865f2?style=flat-square) [![MIT license](https://img.shields.io/badge/license-MIT-24885e?style=flat-square)](./LICENSE) [![GitHub stars](https://img.shields.io/github/stars/zhukunpenglinyutong/desktop-cc-gui?style=flat-square)](#star-history)

[**Download**][download] · [Getting started](#getting-started) · [Features](#features) · [Supported engines](#supported-engines) · [Development](#development) · [Feedback][issues]

</div>

## Getting started

Download CC GUI from [GitHub Releases][download] or the [AtomGit mirror][mirror]. You only need one coding CLI to get started.

| Platform | Installer |
| --- | --- |
| macOS | `_aarch64.dmg` for Apple silicon, `_x86_64.dmg` for Intel |
| Windows | `_x64-setup.exe`, or `_arm64-setup.exe` for Windows on Arm |
| Linux x86_64 | `.AppImage` or `.rpm` (requires rpm 4.14 or later) |

1. **Connect an engine.** Install a [supported CLI](#supported-engines). Sign in through the CLI or configure a supported provider under **Settings → CLI Management**.
2. **Open a project.** Select **Add workspace** in the sidebar, choose a project folder and click **New session**.
3. **Ask your first question.** Pick an engine and model below the message box. Type `@` to select a file, then try “What does this file do? Show me where it’s called. Leave the code unchanged for now.”

> Missing an engine? The local picker shows enabled CLIs that CC GUI can find. Check the engine switch and executable path under **Settings → CLI Management**.

## Sponsors

<table>
<tr>
<td width="210" align="center"><a href="https://hunyuan.tencent.com/"><picture><source media="(prefers-color-scheme: dark)" srcset="./docs/images/sponsors/hunyuan-dark.svg" /><img src="./docs/images/sponsors/hunyuan-light.svg" alt="Tencent Hunyuan" width="184" /></picture></a></td>
<td><a href="https://hunyuan.tencent.com/"><b>Tencent Hunyuan</b></a> is Tencent's in-house family of large models, with strong Chinese writing, reasoning over complex context and reliable task execution, covering text, image, video and 3D generation.</td>
</tr>
<tr>
<td width="210" align="center"><a href="https://klingai.com/"><picture><source media="(prefers-color-scheme: dark)" srcset="./docs/images/sponsors/kling-dark.svg" /><img src="./docs/images/sponsors/kling-light.svg" alt="Kling AI" width="184" /></picture></a></td>
<td><a href="https://klingai.com/"><b>Kling AI</b></a> is Kuaishou's AI creative platform, offering native 4K video generation, motion control, start and end frame control, image generation and more.</td>
</tr>
</table>

> Want to appear here? For sponsorship, contact [kz298@nau.edu](mailto:kz298@nau.edu?subject=CC%20GUI%20Sponsorship)

## Features

### Inspect tool calls in the conversation

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/illustrations/02-chat-en-dark.webp" />
  <img alt="A request for case-insensitive search leads to four tool calls. The expanded shell command shows three passing tests." src="./assets/illustrations/02-chat-en-light.webp" />
</picture>

Ask the agent to fix search, then expand its tool calls to see which files it read, what it edited and the exact output of the test command. While a reply is in progress, you can queue another message or stop the current task.

<details>
<summary>Sessions, attachments and history</summary>

- The sidebar groups sessions by workspace. Each tab can use its own model and reasoning effort, depending on the engine.
- Type `@` to reference project files, paste an image as an attachment or type `/` to browse available commands and skills.
- Reopen a project to resume a previous session. With Claude Code, Codex or DeepSeek Harness in a local workspace, you can also fork from an earlier message and keep the original conversation.

</details>

### Review changes before committing

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/illustrations/03-git-en-dark.webp" />
  <img alt="Two of four changed files are staged. The diff for src/search.ts shows whitespace trimming and case normalization." src="./assets/illustrations/03-git-en-light.webp" />
</picture>

Four files changed, but only the search fix and its tests belong in this commit. Open `src/search.ts` to check the diff, then select it and `src/search.test.ts`. Leave the other edits for later. You can also open files in the editor and rerun tests in the built-in terminal before committing from the Git panel.

### Extend your workspace with plugins

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="./assets/illustrations/04-plugins-en-dark.webp" />
  <img alt="The marketplace lists Auto Title, React Doctor and Token Meter next to the five permissions requested by React Doctor." src="./assets/illustrations/04-plugins-en-light.webp" />
</picture>

Browse **Plugins → Marketplace** and open a listing to check its author and permissions. For example, React Doctor adds a panel for code checks and requests permission to run `npx` and `node`. Only install plugins you trust.

Have an idea for a plugin? Open a workspace and click **Create plugin** to describe it in a new conversation. You can also build with the [plugin SDK](./packages/plugin-sdk), follow the [development guide (中文)](./docs/plugin-development-guide.zh-CN.md) or explore the [plugin catalog](https://github.com/zhukunpenglinyutong/ccgui-plugins).

## Supported engines

[Claude Code](https://code.claude.com/docs/en/cli-reference) · [Codex CLI](https://github.com/openai/codex) · [Kimi CLI](https://www.kimi.com/code/docs/en/) · [Grok CLI](https://x.ai/cli) · [Pi CLI](https://pi.dev/docs/latest/usage) · [OMP CLI](https://omp.sh) · [DeepSeek Harness](https://github.com/deepseek-ai/dsh) · [Antigravity CLI](https://www.antigravity.google/docs/cli/headless/) · [OpenCode](https://opencode.ai/docs/) · [Qoder Global](https://docs.qoder.com/en/cli/using-cli) / [China](https://docs.qoder.com/zh/cli/using-cli) · [MiniMax Code](https://agent.minimax.cn/docs/cli/quick-start) · [CodeBuddy CLI](https://copilot.tencent.com/)

<details>
<summary>Compare permission modes and engine limitations</summary>

These modes apply to local workspaces. Each CLI enforces permissions differently. With “Bypass all”, the engine can act without prompting you.

| Engine | Permission modes |
| --- | --- |
| Claude Code, Codex CLI, MiniMax Code | Auto, Manual, Plan mode, Bypass all |
| Kimi CLI, OMP CLI, Antigravity CLI, OpenCode, CodeBuddy CLI | Auto, Plan mode, Bypass all |
| DeepSeek Harness | Auto, Plan mode |
| Pi CLI | Auto |
| Grok CLI, Qoder (Global and China) | Bypass all |

- **Codex** streams replies and sends questions through its local `app-server`. Fast mode is available for Codex and [select OMP models](./docs/omp-fast-mode.md).
- **Kimi** supports multiple questions and selections from predefined options. Question cards and Plan mode are unavailable in WSL workspaces.
- **DeepSeek Harness** manages models and keys in DSH itself. CC GUI can connect to a running local `dsh web` service or start one for you.
- **MiniMax Code** uses `mcode login` for sign-in and `mcode acp` for local sessions. The agent reads attached images from file paths. WSL supports Auto and Bypass all only.
- Streaming, image understanding, reasoning effort and usage reporting also depend on the CLI version, model and provider.

</details>

<details>
<summary>Configure providers, import from CC Switch or connect API Route</summary>

- Choose an engine and provider under **Settings → CLI Management**. Claude Code, Codex and Grok can import providers from [CC Switch](https://github.com/farion1231/cc-switch). Pi and OMP support API key and OAuth sign-in within Settings.
- For [API Route](https://www.api-route.com), create a key in its dashboard and select the API Route preset. Claude uses the Anthropic-compatible root endpoint. Codex uses `/v1` with the Responses API. Pick a model available to your key using the [setup guide](https://www.api-route.com/docs/quickstart).

</details>

## Data and remote access

Settings and session history are stored locally by default. When you send a message, the selected CLI may send prompts, file contents and tool results to your configured model provider. Check the workspace, provider and permissions before starting a task.

To continue from a phone or another computer, open **Settings → Remote access** on the desktop and follow the pairing instructions. Keep pairing keys, access links and QR codes private.

## Development

Install [Node.js](https://nodejs.org/) 22.13+, [pnpm](https://pnpm.io/) 10.29.3, [stable Rust](https://rustup.rs/) and the [Tauri 2 prerequisites for your OS](https://v2.tauri.app/start/prerequisites/).

```sh
git clone https://github.com/zhukunpenglinyutong/desktop-cc-gui.git
cd desktop-cc-gui
pnpm install
pnpm dev
```

`pnpm dev` starts the desktop app with the frontend dev server on port `1420`. The first launch compiles the Rust backend.

<details>
<summary>Project layout, tests and packaging</summary>

- React and TypeScript features live in [src/features](./src/features), shared UI in [src/components](./src/components), and the Rust backend and engine adapters in [src-tauri/src](./src-tauri/src).
- `pnpm build` checks types and builds the frontend. `pnpm test` runs the Node tests followed by Vitest. Run the Rust tests with `cargo test --manifest-path src-tauri/Cargo.toml`.
- `pnpm build:mac` creates signed macOS installers. See [release.yml](./.github/workflows/release.yml) for all platform builds.

[UI spec (中文)](./docs/ui-ux-spec.zh-CN.md) · [Verification guide (中文)](./docs/invariants.zh-CN.md) · [Browser replays](./tests/browser/README.md)

</details>

Branch from the highest-numbered `vX.Y.Z` development branch and target it in your PR. See [Contributing](./CONTRIBUTING.md) for the workflow. Use [Issues][issues] for bugs and suggestions. Report security issues privately through [SECURITY.md](./SECURITY.md).

## Acknowledgements

<a href="https://github.com/zhukunpenglinyutong/desktop-cc-gui/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=zhukunpenglinyutong/desktop-cc-gui" alt="CC GUI contributors" />
</a>

Thanks to our contributors and the [LINUX DO](https://linux.do/) community for their feedback, and to [AtomGit][mirror] for the mirror in China and G-Star recognition.

CC GUI started from [CodexMonitor](https://github.com/Dimillian/CodexMonitor) and was rewritten from scratch for v1.0.0. [TokenTracker](https://github.com/xiufengsun/tokentracker) informed the usage and subscription limit features. Model pricing comes from [LiteLLM](https://github.com/BerriAI/litellm). See [third-party notices](./THIRD_PARTY_NOTICES.md).

## Star History

[![Star History Chart](https://star-history.dera.page/svg?repos=zhukunpenglinyutong/desktop-cc-gui&type=date&legend=top-left)](https://star-history.dera.page/#zhukunpenglinyutong/desktop-cc-gui&type=date&legend=top-left)

[Back to top ↑](#cc-gui) · [MIT license](./LICENSE)

[download]: https://github.com/zhukunpenglinyutong/desktop-cc-gui/releases/latest
[mirror]: https://atomgit.com/zhukunpenglinyutong/desktop-cc-gui
[issues]: https://github.com/zhukunpenglinyutong/desktop-cc-gui/issues
