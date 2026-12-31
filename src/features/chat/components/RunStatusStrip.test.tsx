import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { useChatStore } from "../store";
import { useGitStore } from "@/features/git/store";
import { RunStatusStrip } from "./RunStatusStrip";
import { deriveTodoList } from "./agent-task-steps";
import { AGENT_STATUS_ROLE, ipc, type Message, type TodosPayload } from "@/lib/ipc";

// React's act() environment flag — a well-known global the runtime can't
// validate, so a named cast with no narrowing is the right boundary.
const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

const KEY = "test-session";
const WS = "/ws";

function msg(seq: number, role: string, text: string, path?: string): Message {
  return { seq, role, text, path: path ?? null, ts: null };
}
function todoMsg(seq: number, todos: TodosPayload): Message {
  return { seq, role: "tool", text: "todo", ts: null, todos };
}

/** Turn with one active subagent spawn and one edit to /ws/src/a.ts. */
const TURN: Message[] = [
  msg(1, "user", "fix the tests"),
  msg(2, "tool", "task · Dispatching 10 parallel fix agents"),
  msg(3, "tool", "edit_file", "/ws/src/a.ts"),
];

function seed(messages: Message[], streaming: boolean) {
  useChatStore.setState({
    bySession: { [KEY]: { messages, streaming } as never },
  });
}

let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  localStorage.clear();
  await i18n.changeLanguage("zh");
  useChatStore.setState({ bySession: {} });
  useGitStore.setState({
    statusByWorkspace: {
      [WS]: {
        branch: "main",
        staged: [],
        unstaged: [{ path: "src/a.ts", status: "M", additions: 10, deletions: 2 }],
        untracked: [],
      },
    },
    // Strip must not hit IPC in tests.
    refresh: async () => {},
  });
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

async function renderStrip() {
  await act(async () => {
    root.render(<RunStatusStrip sessionKey={KEY} engine="pi" workspacePath={WS} />);
  });
}

async function click(el: Element) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

function pill(label: string): Element {
  const found = [...container.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find(
    (el) => el.textContent?.includes(label),
  );
  expect(found, `pill ${label}`).toBeTruthy();
  return found!;
}

describe("RunStatusStrip", () => {
  it("opens compact sections in order and closes outside without collapsing the strip", async () => {
    seed(TURN, true);
    await renderStrip();
    const files = pill("文件变更");
    expect(files.getAttribute("title")).toBe("已编辑 1 个文件");
    expect(files).toBe(container.querySelector('[role="tab"]'));
    expect(files.getAttribute("aria-expanded")).toBe("false");
    await click(files);
    expect(files.getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelector('[role="tabpanel"]')?.id).toBe(files.getAttribute("aria-controls"));
    await act(async () => {
      document.body.dispatchEvent(new MouseEvent("pointerdown", { bubbles: true }));
    });
    expect(files.getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelector('[role="tabpanel"]')).toBeNull();
    await click(files);
    await click(container.querySelector('[aria-label="关闭"]')!);
    expect(document.activeElement).toBe(files);
  });

  it("sorts by changed lines without losing the selection and navigates back one layer per Escape", async () => {
    seed([
      msg(1, "tool", "edit_file", "/ws/src/a.ts"),
      { ...msg(2, "tool", "edit_file", "/ws/other/a.ts"), args: { content: "x\n".repeat(20) }, result: "ok" },
      msg(3, "tool", "edit_file", "/ws/no-stats.ts"),
    ], false);
    await renderStrip();
    const files = pill("文件变更");
    await click(files);
    const paths = () => [...container.querySelectorAll("[data-run-file]")].map(row => row.getAttribute("data-run-file"));
    expect(paths()).toEqual(["src/a.ts", "other/a.ts", "no-stats.ts"]);
    expect(container.querySelector('[data-run-file="src/a.ts"]')?.textContent).toContain("src/");
    expect(container.querySelector('[data-run-file="other/a.ts"]')?.textContent).toContain("other/");
    await click(container.querySelector("[aria-label='文件选项']")!);
    await click(container.querySelector("[aria-pressed='false']")!);
    expect(paths()).toEqual(["other/a.ts", "src/a.ts", "no-stats.ts"]);
    await click(container.querySelector("[data-run-file]")!);
    expect(container.querySelector('[data-testid="run-file-detail"]')?.textContent).toContain("other/a.ts");
    await click(container.querySelector("[aria-label='下一项']")!);
    expect(container.querySelector('[data-testid="run-file-detail"]')?.textContent).toContain("src/a.ts");
    expect(container.textContent).toContain("此会话没有可预览的文件差异");
    const escape = async (isComposing = false) => {
      await act(async () => {
        window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", isComposing, cancelable: true }));
      });
    };
    await escape(true);
    expect(container.querySelector('[data-testid="run-file-detail"]')).not.toBeNull();
    await escape();
    expect(document.activeElement?.getAttribute("data-run-file")).toBe("src/a.ts");
    await escape();
    expect(document.activeElement).toBe(files);
    expect(container.querySelector('[role="tabpanel"]')).toBeNull();
    await click(files);
    expect(paths()).toEqual(["other/a.ts", "src/a.ts", "no-stats.ts"]);
  });

  it("moves from the summary into the list, and leaves no hidden menu in the Escape stack", async () => {
    seed(TURN, true);
    await renderStrip();
    const files = pill("文件变更") as HTMLButtonElement;
    files.focus();
    await click(files);
    const press = (key: string) => act(async () => {
      document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
    });
    await press("ArrowDown");
    const row = container.querySelector<HTMLButtonElement>("[data-run-file]")!;
    expect(document.activeElement).toBe(row);
    const options = container.querySelector<HTMLButtonElement>("[aria-label='文件选项']")!;
    options.focus();
    await click(options);
    expect(options.getAttribute("aria-expanded")).toBe("true");
    await act(async () => row.focus());
    expect(options.getAttribute("aria-expanded")).toBe("false");
    await click(row);
    await press("Escape");
    expect(document.activeElement?.getAttribute("data-run-file")).toBe("src/a.ts");
  });

  it("keeps a file open across temporary clipboard focus and closes on tabbing outside", async () => {
    seed(TURN, false);
    await renderStrip();
    await click(pill("文件变更"));
    await click(container.querySelector("[data-run-file]")!);
    const back = document.activeElement as HTMLElement;
    const external = document.body.appendChild(document.createElement("textarea"));
    try {
      await act(async () => { external.focus(); back.focus(); });
      expect(container.querySelector("[data-testid='run-file-detail']")).not.toBeNull();
      await act(async () => external.focus());
      expect(container.querySelector("[role='tabpanel']")).toBeNull();
    } finally {
      external.remove();
    }
  });

  it("keeps duplicate task names distinct within and across phases", async () => {
    seed([todoMsg(1, { replace: true, items: [
      { content: "测试", phase: "客户端", detail: "检查视图" },
      { content: "测试", phase: "服务端", detail: "检查 API" },
      { content: "测试", phase: "服务端", detail: "检查数据库" },
    ] })], true);
    await renderStrip();
    await click(pill("任务"));
    await click(container.querySelectorAll("[data-todo-item-key]")[1]);
    const detail = () => container.querySelector("[data-testid='todo-detail-overlay']")?.textContent;
    expect(detail()).toContain("检查 API");
    await click(container.querySelector('[aria-label="下一项"]')!);
    expect(detail()).toContain("检查数据库");
    await click(container.querySelector('[aria-label="返回任务列表"]')!);
    expect(document.activeElement).toBe(container.querySelectorAll("[data-todo-item-key]")[2]);
  });

  it("does not count an explicitly failed standalone agent as a successful task", async () => {
    seed([{ ...msg(1, "tool", "Agent"), result: { isError: true } }], false);
    await renderStrip();
    const agents = pill("子代理");
    expect(agents.textContent).toContain("0/1");
    await click(agents);
    expect(container.querySelector("[data-agent-step-key]")?.textContent).toContain("失败");
    expect(container.textContent).not.toContain("全部完成");
  });

  it("keeps terminal errors distinct from success and only uses individual duration in the list", async () => {
    seed([
      { ...msg(1, "tool", "task"), args: { tasks: [
        { name: "review", agent: "gpt-6.3-astra", task: "检查测试" },
        { name: "titles", agent: "gpt-6.3-astra", task: "检查命名" },
      ] }, durationMs: 90_000 },
      { ...msg(2, AGENT_STATUS_ROLE, ""), result: { details: { jobs: [
        { id: "review", status: "timed_out", durationMs: 12000 }, { id: "titles", status: "completed" },
      ] } } },
    ], false);
    await renderStrip();
    const agents = pill("子代理");
    expect(agents.textContent).toContain("1/2");
    await click(agents);
    const rows = container.querySelectorAll("[data-agent-step-key]");
    expect(rows[0].textContent).toContain("超时");
    expect(rows[0].textContent).not.toContain("已完成");
    expect(rows[0].textContent).toContain("12.0s");
    expect(rows[1].querySelector("time")).toBeNull();
    await click(rows[0]);
    const detail = container.querySelector("[data-testid='subagent-detail-overlay']");
    expect(detail?.textContent).toContain("gpt-6.3-astra");
    expect(detail?.textContent).toContain("检查测试");
  });

  it("does not carry an open detail into another session with an identical file path", async () => {
    seed(TURN, true);
    await renderStrip();
    await click(pill("文件变更"));
    await click(container.querySelector("[data-run-file]")!);
    await act(async () => {
      useChatStore.setState({ bySession: { other: { messages: TURN, streaming: false } as never } });
      root.render(<RunStatusStrip sessionKey="other" engine="pi" workspacePath={WS} />);
    });
    expect(pill("文件变更").getAttribute("aria-expanded")).toBe("false");
    expect(container.querySelector("[data-testid='run-file-detail']")).toBeNull();
  });

  it("does not reread a completed edit payload when assistant text grows", async () => {
    const readContent = vi.fn(() => "one\ntwo");
    const tool: Message = {
      ...msg(1, "tool", "edit_file", "/ws/src/a.ts"),
      args: { get content() { return readContent(); } },
    };
    seed([tool], true);
    await renderStrip();
    const reads = readContent.mock.calls.length;
    expect(reads).toBeGreaterThan(0);
    await act(async () => seed([tool, msg(2, "assistant", "more text")], true));
    expect(readContent).toHaveBeenCalledTimes(reads);
    await act(async () => seed([tool, msg(2, "assistant", "more text still arriving")], true));
    expect(readContent).toHaveBeenCalledTimes(reads);
  });

  it("restores older subagents with their session after switching and reopening", async () => {
    const brief = "# Target\nReview relay recovery.\n# Acceptance\nReconnect without toggling.";
    const history: Message[] = [
      msg(1, "user", "Review the relay"),
      {
        ...msg(2, "tool", "task · Reviewing relay"),
        args: { tasks: [{ name: "SavedReviewer", agent: "reviewer", task: brief }] },
      },
      {
        ...msg(3, "tool", "hub · Waiting for review"),
        args: { op: "wait" },
        result: { details: { jobs: [{ id: "SavedReviewer", status: "completed" }] } },
      },
    ];
    const savedPage = {
      messages: [msg(201, "user", "Continue later"), msg(202, "assistant", "Ready")],
      nextBefore: 201,
      subagentHistory: history,
    };
    vi.spyOn(ipc, "loadSessionPage").mockImplementation(async (_engine, id, _limit, before) =>
      structuredClone(id === "saved" ? before ? {
        messages: history,
        nextBefore: null,
        subagentHistory: [],
      } : savedPage : {
        messages: [msg(1, "user", "Unrelated session")],
        nextBefore: null,
        subagentHistory: [],
      }),
    );
    // selectSession also reads plan reviews; unmocked it would dial the web
    // bridge and hang whenever something else listens on the test origin.
    vi.spyOn(ipc, "listPlanReviews").mockResolvedValue([]);
    const open = async (id: string) => {
      await act(async () => {
        await useChatStore.getState().selectSession("omp", id, WS);
        root.render(<RunStatusStrip key={id} sessionKey={`omp/${id}`} engine="omp" workspacePath={WS} />);
      });
    };

    await open("saved");
    await click(pill("子代理"));
    const row = container.querySelector<HTMLButtonElement>("[data-agent-step-key]")!;
    expect(row.textContent).toContain("SavedReviewer");
    expect(row.textContent).toContain("reviewer");
    expect(row.textContent).toContain("已完成");
    await click(row);
    expect(container.querySelector("[data-testid='subagent-detail-overlay'] pre")?.textContent).toBe(brief);

    await open("other");
    expect(container.querySelector("[data-testid='run-status-strip']")).toBeNull();
    await open("saved");
    expect(pill("子代理").textContent).toContain("1/1");

    // Drop all frontend session state: reopening must reconstruct from history.
    await act(async () => {
      root.unmount();
      useChatStore.setState({ bySession: {}, active: null });
    });
    root = createRoot(container);
    await open("saved");
    await click(pill("子代理"));
    const restored = container.querySelector<HTMLButtonElement>("[data-agent-step-key]")!;
    expect(restored.textContent).toContain("SavedReviewer");
    expect(restored.textContent).toContain("已完成");
    await click(restored);
    expect(container.querySelector("[data-testid='subagent-detail-overlay'] pre")?.textContent).toBe(brief);

    await act(async () => {
      await useChatStore.getState().loadEarlier();
    });
    await click(container.querySelector("[aria-label='返回子代理列表']")!);
    expect(pill("子代理").textContent).toContain("1/1");
    expect(container.querySelectorAll("[data-agent-step-key]")).toHaveLength(1);
    await act(async () => {
      useChatStore.setState((state) => {
        const session = state.bySession["omp/saved"];
        return {
          bySession: {
            ...state.bySession,
            "omp/saved": {
              ...session,
              streaming: true,
              messages: [...session.messages, {
                ...msg(203, "tool", "hub · Resuming saved reviewer"),
                args: { op: "wait" },
                result: { details: { jobs: [{ id: "SavedReviewer", status: "running" }] } },
              }],
            },
          },
        };
      });
    });
    // The strip coalesces its session-wide folds; a structural row lands on
    // the trailing edge, at most one refresh window later.
    await act(async () => {
      const { promise, resolve } = Promise.withResolvers<void>();
      setTimeout(resolve, 260);
      await promise;
    });
    expect(container.querySelector("[data-agent-step-key]")?.textContent).toContain("运行中");
    expect(pill("子代理").textContent).toContain("0/1");
  });

  it("moves focus into the subagent detail and back to its row", async () => {
    seed(TURN, true);
    await renderStrip();
    await click(pill("子代理"));

    const row = container.querySelector<HTMLButtonElement>("[data-agent-step-key]")!;
    await click(row);
    const back = container.querySelector<HTMLButtonElement>("[aria-label='返回子代理列表']");
    expect(document.activeElement).toBe(back);

    await click(back!);
    const restored = container.querySelector<HTMLButtonElement>(
      `[data-agent-step-key="${row.dataset.agentStepKey}"]`,
    );
    expect(document.activeElement).toBe(restored);
  });

  it("renders subagent count and edited git stats as pills", async () => {
    seed(TURN, true);
    await renderStrip();
    expect(pill("子代理").textContent).toContain("0/1");
    // The +/− numbers render as odometer digit columns, so the pill's text
    // content is the 0-9 strip: read the semantic value instead.
    const edited = pill("文件变更");
    const additions = edited.querySelector("[data-testid='run-status-edit-additions']");
    const deletions = edited.querySelector("[data-testid='run-status-edit-deletions']");
    expect(additions?.getAttribute("aria-label")).toBe("+10");
    expect(additions?.getAttribute("data-value")).toBe("10");
    expect(deletions?.getAttribute("aria-label")).toBe("−2");
    expect(deletions?.getAttribute("data-value")).toBe("2");
  });

  it("does not add Git's fallback to a settled diff on an alias of the same file", async () => {
    seed([{
      ...msg(1, "tool", "edit", "src/a.ts"),
      result: { details: { perFileResults: [
        { path: "src/a.ts" }, { path: "/ws/src/a.ts", diff: "+one" },
      ] } },
    }], false);
    await renderStrip();
    const edited = pill("文件变更");
    expect(edited.querySelector("[data-testid='run-status-edit-additions']")?.getAttribute("data-value")).toBe("1");
    await click(edited);
    expect(container.querySelectorAll("[data-testid='run-status-files'] li")).toHaveLength(1);
  });

  it("opens panels single-open above the strip and closes on Esc", async () => {
    seed(TURN, true);
    await renderStrip();

    await click(pill("子代理"));
    expect(container.querySelector("[data-testid='run-status-subagents']")?.textContent).toContain(
      "运行中",
    );

    // Single-open: switching pills swaps the panel.
    await click(pill("文件变更"));
    expect(container.querySelector("[data-testid='run-status-subagents']")).toBeNull();
    expect(container.querySelector("[data-testid='run-status-files']")?.textContent).toContain(
      "a.ts",
    );

    // Same pill toggles closed…
    await click(pill("文件变更"));
    expect(container.querySelector("[data-testid='run-status-files']")).toBeNull();

    // …and Esc collapses an open panel.
    await click(pill("子代理"));
    expect(container.querySelector("[data-testid='run-status-subagents']")).not.toBeNull();
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(container.querySelector("[data-testid='run-status-subagents']")).toBeNull();
  });

  it("chrome toggle hides the pill row and persists across remounts", async () => {
    seed(TURN, true);
    await renderStrip();
    await click(container.querySelector("[aria-label='收起运行状态']")!);
    expect(container.querySelector('[role="tab"]')).toBeNull();
    expect(localStorage.getItem("ccgui.chat.runStatusChromeOpen")).toBe("0");

    await act(async () => root.unmount());
    root = createRoot(container);
    await renderStrip();
    expect(container.querySelector('[role="tab"]')).toBeNull();
    expect(container.querySelector("[aria-label='展开运行状态']")).not.toBeNull();
  });

  it("freezes counts and shows 已完成 once the turn settles", async () => {
    seed(TURN, true);
    await renderStrip();
    await act(async () => {
      seed(TURN, false);
    });
    expect(pill("子代理").textContent).toContain("1/1");
    await click(pill("子代理"));
    expect(container.querySelector("[data-testid='run-status-subagents']")?.textContent).toContain(
      "已完成",
    );
    expect(container.querySelector("[data-testid='run-status-subagents']")?.textContent).not.toContain(
      "运行中",
    );
  });

  it("settles a running subagent pill from a hidden transcript status delivery", async () => {
    const messages: Message[] = [
      msg(1, "user", "run worker"),
      {
        ...msg(2, "tool", "task · Dispatching worker"),
        args: { tasks: [{ name: "Worker", agent: "task", task: "Write tests" }] },
      },
    ];
    const runningDelivery: Message = {
      seq: 3,
      role: AGENT_STATUS_ROLE,
      text: "",
      ts: null,
      result: { details: { jobs: [{ jobId: "Worker", status: "running" }] } },
    };
    const completedDelivery: Message = {
      ...runningDelivery,
      seq: 4,
      result: { details: { jobs: [{ jobId: "Worker", status: "completed" }] } },
    };
    seed([...messages, runningDelivery], true);
    await renderStrip();
    expect(pill("子代理").textContent).toContain("0/1");

    await act(async () => seed([...messages, runningDelivery, completedDelivery], true));
    expect(pill("子代理").textContent).toContain("1/1");
    await click(pill("子代理"));
    const panel = container.querySelector("[data-testid='run-status-subagents']")?.textContent;
    expect(panel).toContain("已完成");
    expect(panel).not.toContain("运行中");
  });

  it("renders nothing when the turn has no subagents or edits", async () => {
    seed([msg(1, "user", "hi"), msg(2, "assistant", "hello")], false);
    await renderStrip();
    expect(container.querySelector("[data-testid='run-status-strip']")).toBeNull();
  });
  it("ignores write-tool rows targeting device endpoints, not files", async () => {
    seed(
      [msg(1, "user", "hi"), msg(2, "tool", "write", "xd://browser"), msg(3, "tool", "edit_file", "/ws/src/a.ts")],
      false,
    );
    await renderStrip();
    await click(pill("文件变更"));
    const files = container.querySelector("[data-testid='run-status-files']");
    expect(files?.textContent).toContain("a.ts");
    expect(files?.textContent).not.toContain("browser");
  });
  it("keeps files edited in earlier turns (session-scoped, no expiry)", async () => {
    seed(
      [
        msg(1, "user", "first turn"),
        msg(2, "tool", "edit_file", "/ws/src/old.ts"),
        msg(3, "assistant", "done"),
        msg(4, "user", "second turn"),
        msg(5, "assistant", "no edits this turn"),
      ],
      false,
    );
    await renderStrip();
    await click(pill("文件变更"));
    expect(container.querySelector("[data-testid='run-status-files']")?.textContent).toContain(
      "old.ts",
    );
  });
  it("folds todo snapshots and patches into the 任务 pill", async () => {
    seed(
      [
        msg(1, "user", "do work"),
        todoMsg(2, {
          replace: true,
          items: [
            { content: "定位根因", status: "pending" },
            { content: "修复", status: "pending" },
            { content: "回归验证", status: "pending" },
          ],
        }),
        todoMsg(3, { replace: false, items: [{ content: "定位根因", status: "complete" }] }),
        todoMsg(4, { replace: false, items: [{ content: "修复", status: "active" }] }),
      ],
      true,
    );
    await renderStrip();
    expect(pill("任务").textContent).toContain("1/3");
    await click(pill("任务"));
    const panel = container.querySelector("[data-testid='run-status-todos']")?.textContent;
    expect(panel).toContain("定位根因");
    expect(panel).toContain("已完成");
    expect(panel).toContain("运行中");
    expect(panel).toContain("待处理");
  });

  it("a later replace snapshot resets the list; dropped patches remove items", async () => {
    const folded = deriveTodoList([
      todoMsg(1, {
        replace: true,
        items: [
          { content: "a", status: "pending" },
          { content: "b", status: "pending" },
        ],
      }),
      todoMsg(2, { replace: false, items: [{ content: "a", status: "dropped" }] }),
      todoMsg(3, { replace: true, items: [{ content: "c", status: "complete" }] }),
    ]);
    expect(folded).toEqual([{ content: "c", status: "complete" }]);
  });

  it("extracts subagent type and description with breathing light indicator", async () => {
    const subagentTurn: Message[] = [
      msg(1, "user", "run architecture analysis"),
      {
        seq: 2,
        role: "tool",
        text: "Agent",
        ts: null,
        args: {
          subagent_type: "architect",
          description: "分析系统设计与模块划分",
        },
      },
    ];

    seed(subagentTurn, true);
    await renderStrip();

    expect(pill("子代理").textContent).toContain("0/1");
    // In running state, breathing light animation is rendered
    expect(container.querySelector(".animate-ping")).not.toBeNull();

    await click(pill("子代理"));
    const panel = container.querySelector("[data-testid='run-status-subagents']")?.textContent;
    expect(panel).toContain("architect");
    expect(panel).toContain("分析系统设计与模块划分");
    expect(panel).toContain("运行中");
  });

  it("opens a subagent's full assignment inside the existing panel", async () => {
    const assignment = "# Target\nOwn relay.rs only.\n# Acceptance\nOutages recover without toggling.";
    seed([
      msg(1, "user", "delegate"),
      {
        seq: 2,
        role: "tool",
        text: "task · Dispatching relay worker",
        ts: null,
        args: { tasks: [{ agent: "task", name: "RelayRecovery", task: assignment }] },
      },
    ], true);
    await renderStrip();
    await click(pill("子代理"));
    await click(container.querySelector("[data-agent-step-key]")!);

    const panel = container.querySelector("[data-testid='run-status-subagents']");
    expect(panel?.textContent).toContain("RelayRecovery");
    expect(panel?.textContent).toContain("Own relay.rs only.");
    expect(panel?.textContent).toContain("Outages recover without toggling.");
    expect(panel?.querySelector("[data-testid='subagent-detail-overlay']")).not.toBeNull();
  });

  it("keeps subagents from earlier turns visible in completed state", async () => {
    const multiTurn: Message[] = [
      msg(1, "user", "turn 1: run subagent"),
      {
        seq: 2,
        role: "tool",
        text: "Agent",
        ts: null,
        args: {
          subagent_type: "code-reviewer",
          description: "检查代码安全漏洞",
        },
      },
      msg(3, "assistant", "turn 1 finished"),
      msg(4, "user", "turn 2: ordinary message"),
      msg(5, "assistant", "no subagents here"),
    ];

    seed(multiTurn, false);
    await renderStrip();

    // The subagent pill survives cross-turn in completed state
    expect(pill("子代理").textContent).toContain("1/1");
    expect(container.querySelector(".animate-ping")).toBeNull();

    await click(pill("子代理"));
    const panel = container.querySelector("[data-testid='run-status-subagents']")?.textContent;
    expect(panel).toContain("code-reviewer");
    expect(panel).toContain("检查代码安全漏洞");
    expect(panel).toContain("已完成");
  });

  it("correctly maps TaskCreate and subsequent TaskUpdate by taskId to complete status", async () => {
    const taskTurn: Message[] = [
      msg(1, "user", "create and complete task"),
      {
        seq: 2,
        role: "tool",
        text: "TaskCreate",
        ts: null,
        args: {
          subject: "在输入框上方模块增加子代理任务信息与呼吸灯",
        },
        result: "Task #13 created successfully",
        todos: {
          replace: false,
          items: [
            {
              id: "13",
              content: "在输入框上方模块增加子代理任务信息与呼吸灯",
              status: "pending",
            },
          ],
        },
      },
      {
        seq: 3,
        role: "tool",
        text: "TaskUpdate",
        ts: null,
        args: {
          taskId: "13",
          status: "completed",
        },
        todos: {
          replace: false,
          items: [
            {
              id: "13",
              content: "",
              status: "complete",
            },
          ],
        },
      },
    ];

    seed(taskTurn, false);
    await renderStrip();

    expect(pill("任务").textContent).toContain("1/1");
    await click(pill("任务"));
    const panel = container.querySelector("[data-testid='run-status-todos']")?.textContent;
    expect(panel).toContain("在输入框上方模块增加子代理任务信息与呼吸灯");
    expect(panel).toContain("已完成");
    expect(panel).not.toContain("待处理");
  });

  it("turns off breathing dots on both 任务 and 子代理 pills when streaming is false", async () => {
    const messages: Message[] = [
      msg(1, "user", "run tasks"),
      {
        seq: 2,
        role: "tool",
        text: "task · Dispatching 4 agents",
        ts: null,
        args: {
          tasks: [
            { name: "A", task: "Task A" },
            { name: "B", task: "Task B" },
            { name: "C", task: "Task C" },
            { name: "D", task: "Task D" },
          ],
        },
      },
      {
        seq: 3,
        role: "tool",
        text: "hub · Waiting for agents",
        ts: null,
        args: { op: "wait" },
        result: {
          details: {
            jobs: [
              { id: "A", status: "completed" },
              { id: "B", status: "completed" },
              { id: "C", status: "completed" },
              { id: "D", status: "running" },
            ],
          },
        },
      },
      todoMsg(4, {
        replace: true,
        items: [{ content: "单一任务", status: "active" }],
      }),
      msg(5, "assistant", "Turn finished."),
    ];

    // While streaming: both pills show breathing light
    seed(messages, true);
    await renderStrip();
    expect(pill("任务").textContent).toContain("0/1");
    expect(pill("子代理").textContent).toContain("3/4");
    expect(container.querySelectorAll(".animate-ping").length).toBeGreaterThanOrEqual(2);

    // When turn ends (streaming: false): breathing lights MUST turn off.
    // (animate-ping is gated on `streaming`, not on per-agent state, so it
    // correctly turns off the instant the host stops speaking.)
    await act(async () => seed(messages, false));
    expect(pill("任务").textContent).toContain("0/1");
    // Subagent D was explicitly reported as "running" by the hub snapshot.
    // Settling the parent turn must NOT promote it to complete — it stays
    // 3/4 until the hub reports a real completion. (Without this fix the
    // pill would show 4/4 with the green tick the moment streaming flipped.)
    expect(pill("子代理").textContent).toContain("3/4");
    expect(container.querySelector(".animate-ping")).toBeNull();

    // Inside panel: when not live, active item displays 待处理 instead of 运行中
    await click(pill("任务"));
    const todoPanel = container.querySelector("[data-testid='run-status-todos']")?.textContent;
    expect(todoPanel).toContain("待处理");
    expect(todoPanel).not.toContain("运行中");
  });

  it("reads completed todo snapshot from message.result without pre-set message.todos", async () => {
    const messages: Message[] = [
      msg(1, "user", "complete todo"),
      {
        seq: 2,
        role: "tool",
        text: "todo",
        ts: null,
        args: { op: "init" },
        result: {
          details: {
            phases: [
              {
                name: "phase1",
                tasks: [{ content: "修复状态问题", status: "completed" }],
              },
            ],
          },
        },
      },
      msg(3, "assistant", "done"),
    ];

    seed(messages, false);
    await renderStrip();
    expect(pill("任务").textContent).toContain("1/1");
    expect(container.querySelector(".animate-ping")).toBeNull();
  });

  it("drills down into task detail and execution status on click, and returns on back", async () => {
    const messages: Message[] = [
      msg(1, "user", "create task"),
      {
        seq: 2,
        role: "tool",
        text: "todo",
        ts: null,
        args: { op: "init" },
        result: {
          details: {
            phases: [
              {
                name: "Diagnose",
                tasks: [
                  {
                    content: "定位页面查询零条数原因",
                    status: "completed",
                    detail: "排查数据库连接池与实体映射",
                  },
                ],
              },
            ],
          },
        },
      },
      msg(3, "assistant", "done"),
    ];

    seed(messages, false);
    await renderStrip();
    await click(pill("任务"));

    // Find the task row button and click it to drill down
    const row = container.querySelector<HTMLButtonElement>("[data-todo-item-key]")!;
    expect(row).not.toBeNull();
    expect(row.textContent).toContain("定位页面查询零条数原因");
    await click(row);

    // Overlay is open
    const overlay = container.querySelector("[data-testid='todo-detail-overlay']");
    expect(overlay).not.toBeNull();
    expect(overlay?.textContent).toContain("定位页面查询零条数原因");
    expect(overlay?.textContent).toContain("Diagnose");
    expect(overlay?.textContent).toContain("已完成");
    expect(overlay?.textContent).toContain("排查数据库连接池与实体映射");

    // Focus moved to back button
    const back = container.querySelector<HTMLButtonElement>("[aria-label='返回任务列表']");
    expect(document.activeElement).toBe(back);

    // Click back to return to the task list
    await click(back!);
    expect(container.querySelector("[data-testid='todo-detail-overlay']")).toBeNull();
    expect(container.querySelectorAll("[data-todo-item-key]")).toHaveLength(1);
    expect(document.activeElement?.getAttribute("data-todo-item-key")).toBe(row.getAttribute("data-todo-item-key"));
    expect(document.activeElement?.textContent).toContain("定位页面查询零条数原因");
  });
});

describe("RunStatusStrip session switch", () => {
  it("never shows the previous session's summary after a switch", async () => {
    const edited = [msg(1, "user", "a"), msg(2, "tool", "edit_file", "/ws/src/a.ts")];
    useChatStore.setState({
      bySession: {
        A: { messages: edited, streaming: true } as never,
        B: { messages: [msg(1, "user", "b")], streaming: false } as never,
      },
    });
    await act(async () => {
      root.render(<RunStatusStrip sessionKey="A" engine="pi" workspacePath={WS} />);
    });
    // A new tool row in A publishes on the leading edge and opens a window.
    await act(async () => {
      useChatStore.setState((s) => ({
        bySession: {
          ...s.bySession,
          A: {
            messages: [...edited, msg(3, "tool", "edit_file", "/ws/src/b.ts")],
            streaming: true,
          } as never,
        },
      }));
    });
    expect(container.querySelector('[data-testid="run-status-strip"]')).not.toBeNull();

    // Session B has nothing to summarize: the strip is gone in the same render.
    await act(async () => {
      root.render(<RunStatusStrip sessionKey="B" engine="pi" workspacePath={WS} />);
    });
    expect(container.querySelector('[data-testid="run-status-strip"]')).toBeNull();
  });

  it("keeps git refresh on TTL across tab switches and force-refreshes only when a turn settles", async () => {
    const refresh = vi.fn(async () => {});
    useGitStore.setState({ refresh });
    useChatStore.setState({
      bySession: {
        A: {
          messages: [msg(1, "user", "a"), msg(2, "tool", "edit_file", "/ws/src/a.ts")],
          streaming: false,
        } as never,
        B: {
          messages: [
            msg(1, "user", "b"),
            msg(2, "tool", "edit_file", "/ws/src/a.ts"),
            msg(3, "tool", "edit_file", "/ws/src/b.ts"),
          ],
          streaming: false,
        } as never,
      },
    });

    await act(async () => {
      root.render(<RunStatusStrip sessionKey="A" engine="pi" workspacePath={WS} />);
    });
    expect(refresh).toHaveBeenCalledWith(WS, false);
    refresh.mockClear();

    // Switching to another settled session in the same workspace with a
    // different edited file count must not bypass the 30s TTL.
    await act(async () => {
      root.render(<RunStatusStrip sessionKey="B" engine="pi" workspacePath={WS} />);
    });
    expect(refresh).toHaveBeenCalledWith(WS, false);
    refresh.mockClear();

    // A running turn in B settling (streaming: true -> false) force-refreshes.
    await act(async () => {
      useChatStore.setState((s) => ({
        bySession: { ...s.bySession, B: { ...s.bySession.B, streaming: true } },
      }));
    });
    refresh.mockClear();
    await act(async () => {
      useChatStore.setState((s) => ({
        bySession: { ...s.bySession, B: { ...s.bySession.B, streaming: false } },
      }));
    });
    expect(refresh).toHaveBeenCalledWith(WS, true);
  });
});
