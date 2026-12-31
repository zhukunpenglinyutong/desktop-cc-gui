// Open /tests/browser/run-status-strip.html with the Vite dev server running.
// Visual fixture for the chat run-status strip: seeded chat/git stores, no
// IPC, no saved conversation. Buttons replay a live turn and its settlement.
import { useState } from "react";
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import i18n from "../../src/lib/i18n";
import { useChatStore } from "../../src/features/chat/store";
import { useGitStore } from "../../src/features/git/store";
import { RunStatusStrip } from "../../src/features/chat/components/RunStatusStrip";
import { AGENT_STATUS_ROLE, type Message, type TodosPayload } from "../../src/lib/ipc";

const KEY = "run-status-fixture";
const WS = "/ws";

function msg(seq: number, role: string, text: string, path?: string): Message {
  return { seq, role, text, path: path ?? null, ts: null };
}
function todoMsg(seq: number, todos: TodosPayload): Message {
  return { seq, role: "tool", text: "todo", ts: null, todos };
}

/** One settled spawn (a later assistant row exists), one still running, two
 * edited files — the mid-turn shape. */
const TURN: Message[] = [
  msg(1, "user", "帮我修复这些 failing tests"),
  todoMsg(7, {
    replace: true,
    items: [
      { content: "复现失败用例", status: "complete" },
      { content: "定位根因", status: "complete" },
      { content: "派发并行修复", status: "active" },
      { content: "回归验证", status: "pending" },
      { content: "更新快照", status: "blocked" },
    ],
  }),
  {
    ...msg(2, "tool", "task · Fix auth token refresh tests"),
    args: {
      tasks: [{ name: "AuthFix", description: "Fix auth token refresh tests", agent: "task", task: "Fix auth token refresh tests" }],
    },
  },
  msg(3, "tool", "edit_file", "/ws/src/features/auth/auth.ts"),
  msg(4, "assistant", "第一个子代理已回传，继续等待其余结果。"),
  {
    ...msg(5, "tool", "task · Dispatching 10 parallel fix agents"),
    args: {
      tasks: [{ name: "RateLimiter", description: "Fix rate limiter", agent: "task", task: "Fix rate limiter" }],
    },
  },
  msg(6, "tool", "edit_file", "/ws/src/lib/rate-limiter.ts"),
];

const ASYNC_COMPLETION: Message = {
  seq: 8,
  role: AGENT_STATUS_ROLE,
  text: "",
  ts: null,
  result: { details: { jobs: [{ jobId: "RateLimiter", status: "completed" }] } },
};

const FILES = [
  { path: "package.json", additions: 1, deletions: 1 },
  { path: "src/types/ccgui-plugin.d.ts", additions: 2, deletions: 1 },
  { path: "src/main.tsx", additions: 9, deletions: 5 },
  { path: "src/lib/naming.ts", additions: 83, deletions: 41 },
  { path: "src/lib/helper.ts", additions: 104, deletions: 30 },
  { path: "src/features/plugins/runtime/events.test.ts", additions: 27, deletions: 0 },
  { path: "scripts/test-helper-encoding.mjs", additions: 7, deletions: 1 },
];
const AGENTS = [
  { name: "event_path", description: "追踪插件事件", task: "跟踪对话从收到回复到触发自动命名的过程。", durationMs: 28_000 },
  { name: "titles", description: "修复标题生成逻辑", task: "保留手动设置的标题，忽略空回复。", durationMs: 72_000 },
  { name: "helper_tests", description: "补充编码回归测试", task: "检查不同位置切开的 UTF-8 字节还原后是否保留原文。", durationMs: 54_000 },
  { name: "review", description: "审查代码变更", task: "核对命名触发条件、事件订阅清理和测试覆盖。", durationMs: 36_000 },
];
const COMPACT: Message[] = [
  msg(1, "user", "修复插件会话标题并补充回归测试"),
  {
    ...msg(2, "tool", "task · Dispatching 4 agents"),
    args: { tasks: AGENTS.map(({ name, description, task }) => ({ name, description, task, agent: "gpt-6.3-astra" })) },
  },
  {
    ...msg(3, "tool", "edit_file", "/ws/package.json"),
    args: {
      old_string: '  "test": "vitest run"',
      new_string: '  "test": "node scripts/test-helper-encoding.mjs && vitest run"',
    },
    result: "ok",
  },
  // The remaining rows deliberately exercise Git fallback without edit payloads.
  ...FILES.slice(1).map(({ path }, index) => msg(index + 4, "tool", "edit_file", WS + "/" + path)),
  {
    ...msg(10, AGENT_STATUS_ROLE, ""),
    result: { details: { jobs: AGENTS.map(({ name, durationMs }) => ({ id: name, status: "completed", durationMs })) } },
  },
  msg(11, "assistant", "已修复会话标题生成逻辑，并补充编码回归测试。"),
];

void i18n.changeLanguage("zh");
document.body.style.background = "var(--color-background-secondary-default)";
try {
  // A collapsed strip from a previous visit would hide the pills this fixture
  // asserts on.
  localStorage.removeItem("ccgui.chat.runStatusChromeOpen");
} catch {
  // storage unavailable: the strip defaults to open anyway
}

type Scenario = "turn" | "done" | "complete" | "compact";
function seed(scenario: Scenario) {
  useChatStore.setState({
    bySession: {
      [KEY]: {
        messages: scenario === "complete" ? [...TURN, ASYNC_COMPLETION] : TURN,
        streaming: scenario !== "done",
      } as never,
      compact: { messages: COMPACT, streaming: false } as never,
    },
  });
}

useGitStore.setState({
  statusByWorkspace: {
    [WS]: {
      branch: "main",
      staged: [],
      unstaged: [
        { path: "src/features/auth/auth.ts", status: "M", additions: 64, deletions: 12 },
        { path: "src/lib/rate-limiter.ts", status: "M", additions: 38, deletions: 20 },
        ...FILES.map(file => ({ ...file, status: "M" })),
      ],
      untracked: [],
    },
  },
  // The fixture never touches IPC.
  refresh: async () => {},
});

seed("turn");

function Fixture() {
  const [scenario, setScenario] = useState<Scenario>("turn");
  const controls = { turn: "进行中", done: "回合结束", complete: "后台任务完成", compact: "紧凑浮层" };
  const border = "1px solid var(--color-separator-border)";
  return (
    <div style={{ maxWidth: 832, margin: "24px auto", padding: "0 16px", color: "var(--color-text-primary)" }}>
      <div style={{ marginBottom: 16, display: "flex", flexWrap: "wrap", gap: 8, fontSize: 13 }}>
        {(Object.keys(controls) as Scenario[]).map(key => (
          <button
            key={key}
            data-fixture={key}
            aria-pressed={scenario === key}
            style={{ border, borderRadius: 6, padding: "4px 8px", cursor: "pointer",
              background: scenario === key ? "var(--color-background-tertiary-default)" : undefined }}
            onClick={() => { seed(key); setScenario(key); }}
          >
            {controls[key]}
          </button>
        ))}
        <button data-fixture="theme" style={{ marginLeft: "auto", cursor: "pointer" }}
          onClick={() => document.documentElement.classList.toggle("dark")}>
          切换明暗
        </button>
      </div>
      <div style={{ background: "var(--color-background-primary-default)", border, borderRadius: 12, padding: 16 }}>
        <div style={{ height: 380 }} />
        <RunStatusStrip sessionKey={scenario === "compact" ? "compact" : KEY} engine="pi" workspacePath={WS} />
        <div data-fixture="composer" style={{ border, marginTop: 8, borderRadius: 12, padding: "10px 12px", color: "var(--color-text-secondary)", fontSize: 13 }}>
          发消息给 Agent…
        </div>
      </div>
      <pre id="result" style={{ marginTop: 16, fontSize: 12, whiteSpace: "pre-wrap" }} />
    </div>
  );
}

createRoot(document.getElementById("fixture")!).render(<Fixture />);

const checks: string[] = [];
// Wait for the observed React commit, including the 250ms summary coalescing window.
async function check(description: string, predicate: () => boolean) {
  const deadline = performance.now() + 3000;
  while (!predicate()) {
    if (performance.now() > deadline) throw new Error(description);
    await new Promise(requestAnimationFrame);
  }
  checks.push(description);
}
const tab = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="tab"]')]
  .find(element => element.textContent?.includes(label));
const panel = () => document.querySelector<HTMLElement>('[role="tabpanel"]');
const escape = () => document.activeElement!.dispatchEvent(
  new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
);
async function run() {
  await check("a settled and a running subagent start at 1/2",
    () => !!tab("子代理")?.textContent?.includes("1/2"));
  document.querySelector<HTMLButtonElement>('[data-fixture="complete"]')!.click();
  await check("the hidden completion settles the running subagent",
    () => !!tab("子代理")?.textContent?.includes("2/2"));
  tab("子代理")!.click();
  await check("the detail panel reports both subagents as completed", () => {
    const text = document.querySelector('[data-testid="run-status-subagents"]')?.textContent ?? "";
    return text.includes("已完成") && !text.includes("运行中");
  });

  document.querySelector<HTMLButtonElement>('[data-fixture="compact"]')!.click();
  await check("compact session shows 4/4 agents and +233 −79", () =>
    !!tab("子代理")?.textContent?.includes("4/4") &&
    document.querySelector('[data-testid="run-status-edit-additions"]')?.getAttribute("data-value") === "233" &&
    document.querySelector('[data-testid="run-status-edit-deletions"]')?.getAttribute("data-value") === "79");
  const composer = document.querySelector<HTMLElement>('[data-fixture="composer"]')!;
  const top = composer.getBoundingClientRect().top;
  const files = tab("文件变更")!;
  files.focus({ preventScroll: true });
  files.click();
  await check("seven files float above the unmoved composer", () =>
    panel()?.querySelectorAll("button[data-run-file]").length === 7 &&
    panel()!.getBoundingClientRect().bottom <= top && composer.getBoundingClientRect().top === top);
  const row = panel()!.querySelector<HTMLButtonElement>('button[data-run-file="package.json"]')!;
  row.focus({ preventScroll: true });
  row.click();
  await check("file detail contains the session edit", () =>
    !!document.querySelector('[data-testid="run-file-detail"]')?.textContent?.includes("test-helper-encoding.mjs"));
  escape();
  await check("Esc restores focus to the selected file", () =>
    !document.querySelector('[data-testid="run-file-detail"]') &&
    document.activeElement?.getAttribute("data-run-file") === "package.json");
  escape();
  await check("Esc closes the panel and focuses its tab", () => !panel() && document.activeElement === files);
  files.click();
  await check("file tab reopens the panel", () => !!panel());
  composer.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
  await check("outside press dismisses the panel", () => !panel());
  document.getElementById("result")!.textContent =
    JSON.stringify({ status: "PASS", checks }, null, 2);
}
run().catch((error) => {
  document.getElementById("result")!.textContent =
    JSON.stringify({ status: "FAIL", error: String(error) }, null, 2);
});
