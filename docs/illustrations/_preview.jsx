// Screenshot fixtures only. Each section mounts production components with public sample data.
import { createRoot } from "react-dom/client";
import { HashRouter } from "react-router-dom";
import "@/index.css";
import i18n from "@/lib/i18n";
import { ENGINE_IDS } from "@/features/settings/providers";
import { applyTheme } from "@/features/settings/theme";
import { AiChatSidebar } from "@/components/application/ai-chat/ai-chat-sidebar";
import { CliMenu } from "@/components/application/ai-chat/cli-menu";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { MessageTimeline } from "@/features/chat/components/MessageTimeline";
import { EMPTY_SESSION } from "@/features/chat/store/stream";
import { ChangesPanel } from "@/features/git/ChangesPanel";
import { DiffView } from "@/features/git/DiffView";
import { useGitStore } from "@/features/git/store";
import { PluginHub } from "@/features/plugins/hub/PluginHub";
import { useMarketplaceStore } from "@/features/plugins/marketplace/store";
import { usePluginsStore } from "@/features/plugins/manager/usePlugins";

applyTheme("system", { syncNative: false });
const zh = i18n.language === "zh";
const noop = () => {};
const workspacePath = "/projects/atlas";
const file = "src/search.ts";
const oldLine = "  return items.filter(s => s.includes(query));";
const newLines = [
  "  const key = query.trim().toLowerCase();",
  "  return items.filter(s =>",
  "    s.toLowerCase().includes(key)",
  "  );",
];
const status = {
  branch: "fix/search",
  staged: [
    { path: "src/search.test.ts", status: "A", additions: 18, deletions: 0 },
    { path: file, status: "M", additions: newLines.length, deletions: 1 },
  ],
  unstaged: [{ path: "src/SearchBox.tsx", status: "M", additions: 3, deletions: 2 }],
  untracked: [{ path: "docs/search.md", status: "??", additions: 9, deletions: 0 }],
};
window.patch = [
  "@@ -1,5 +1,8 @@",
  " export function search(",
  "   items: string[], query: string",
  " ) {",
  "-" + oldLine,
  ...newLines.map(line => "+" + line),
  " }",
].join("\n");
useGitStore.setState({
  statusByWorkspace: { [workspacePath]: status },
  branchesByWorkspace: { [workspacePath]: [{ name: status.branch }, { name: "main" }] },
  refresh: async () => {}, loadBranches: async () => {},
});

const sessions = [
  ["claude", "修复搜索大小写问题", "Fix case-sensitive search", "2m"],
  ["codex", "补齐空输入测试", "Test empty queries", "8m"],
  ["kimi", "整理发布说明", "Draft release notes", "16m"],
  ["dsh", "检查缓存失效逻辑", "Review cache policy", "24m"],
  ["opencode", "给列表加键盘导航", "Add keyboard shortcuts", "1h"],
];
const repos = [{
  id: "atlas", label: "atlas", defaultOpen: true, threadLimit: sessions.length,
  threads: sessions.map(([engine, cn, en, time]) => ({
    id: engine + "/atlas", engine, label: zh ? cn : en, time,
  })),
}];

// Use the app’s registry order and the first-party aliases from engine/models/claude.rs.
const aliases = ["Default", "Opus", "Fable", "Sonnet", "Haiku"];
function Engines() {
  return <>
    <AiChatSidebar width={308} repos={repos} activeThreadId="claude/atlas" onAddWorkspace={noop}
      onNewSession={noop} onOpenPlugins={noop} onNewSessionInWorkspace={noop} />
    <div style={{ margin: "auto auto 64px 414px" }}>
      <CliMenu value="claude" onChange={noop}
        options={ENGINE_IDS.map(id => ({ id, label: CLI_DISPLAY_NAMES[id], available: true }))}
        modelsByEngine={{ claude: aliases.map(label => ({ label, id: label.toLowerCase() })) }}
        models={{ claude: "sonnet" }} efforts={{ claude: "high" }}
        onModelChange={noop} onEffortChange={noop} />
    </div>
  </>;
}

const messages = [
  { role: "user", text: zh ? "搜索忽略大小写和首尾空格，再补上测试。" : "Ignore case and trim spaces in search. Add tests." },
  { role: "tool", text: "Read", path: file, args: { file_path: file }, result: oldLine },
  { role: "tool", text: "Edit", path: file, args: { file_path: file, old_string: oldLine, new_string: newLines.join("\n") }, result: "Updated src/search.ts" },
  { role: "tool", text: "Write", path: "src/search.test.ts", result: "Created src/search.test.ts" },
  { role: "tool", text: "Bash", args: { command: "pnpm test search" }, result: "✓ src/search.test.ts (3 tests)\nTests  3 passed (3)" },
  { role: "assistant", text: zh
    ? "现在搜 ` Atlas ` 和 `atlas` 会得到相同的结果。\n\n**3 项测试全部通过**，覆盖大小写、首尾空格和空查询。"
    : "Searching for ` Atlas ` now finds the same results as `atlas`.\n\n**All 3 tests passed** for mixed case, extra spaces and empty queries." },
].map((message, seq) => ({ ...message, seq: seq + 1, ts: null }));

function Review() {
  return <>
    <div className="flex" style={{ width: 636 }}>
      <MessageTimeline session={{ ...EMPTY_SESSION, messages }} workspacePath={workspacePath}
        streaming={false} onLoadEarlier={noop} />
    </div>
    <div className="flex flex-col" style={{ width: 464 }}>
      <div className="flex" style={{ height: 512, width: 400 }}>
        <ChangesPanel workspacePath={workspacePath} className="flex-1" />
      </div>
      <DiffView workspacePath={workspacePath} target={{ file, staged: true }} status={status} onBack={noop} />
    </div>
  </>;
}

// Public ccgui-plugins entries, with short localized summaries for the demo catalog.
const entries = [
  ["token-meter", "0.1.3", zh ? "Token 速度表" : "Token Meter",
    zh ? "在输入框下方查看输出速度和缓存命中率。" : "See token speed and cache hits.",
    ["events", "ui:composer-status", "storage"]],
  ["react-doctor", "0.3.1", "React Doctor",
    zh ? "按文件查看 React 项目的问题和修复建议。" : "Review React issues by file.",
    ["ui:panel-tab", "storage", "composer:draft", "exec:npx", "exec:node"]],
  ["auto-title", "0.7.1", zh ? "会话自动命名" : "Auto Title",
    zh ? "自动生成会话标题，保留手动命名。" : "Name new chats automatically."],
].map(([id, version, name, description, permissions = []]) => ({
  id, name, version, description, permissions, tier: "js", author: "zhukunpenglinyutong",
  repo: "zhukunpenglinyutong/ccgui-plugin-" + id, screenshots: [], icon: "/artifacts/readme/icons/" + id + ".png",
}));
useMarketplaceStore.setState({ entries, loaded: true, fetchIndex: async () => {}, checkUpdates: async () => {} });
usePluginsStore.setState({ installed: [], refresh: async () => {} });

const view = new URLSearchParams(location.search).get("view");
createRoot(document.getElementById("root")).render(
  <HashRouter>
    <main className="flex h-dvh bg-background-primary-default text-text-primary">
      {view === "engines" ? <Engines /> : view === "review" ? <Review /> :
        <div className="flex" style={{ width: 1040 }}><PluginHub onCreatePluginChat={noop} /></div>}
    </main>
  </HashRouter>
);
