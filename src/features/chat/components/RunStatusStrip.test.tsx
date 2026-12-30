import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { useChatStore } from "../store";
import { EMPTY_SESSION } from "../store/stream";
import { resetSubagentWorkbenchStore, useSubagentWorkbenchStore } from "@/features/subagents/store";
import { laneStepId } from "@/features/subagents/overview";
import { useLayoutPanels } from "../use-layout-panels";
import { RunStatusStrip, runStatusAnchorId } from "./RunStatusStrip";
import type { ComponentProps } from "react";
import { deriveTodoList } from "./agent-task-steps";
import { AGENT_STATUS_ROLE, type Message, type TodosPayload } from "@/lib/ipc";

// Settings and bot stores subscribe/refresh on module load or locale changes.
// Keep this UI suite independent of the desktop bridge's reconnect timer.
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/transport")>(),
  listen: vi.fn(async () => () => {}),
  invoke: vi.fn(async (command: string) => {
    if (command === "bot_list") return [];
    if (command === "list_built_in_agents") return { agents: [], divisions: [] };
    throw new Error(`Unexpected IPC call: ${command}`);
  }),
}));

const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

const KEY = "pi/test-session";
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

function seed(messages: Message[], streaming: boolean, subagentHistory: Message[] = []) {
  useChatStore.setState({
    bySession: { [KEY]: { ...EMPTY_SESSION, messages, subagentHistory, streaming } },
  });
}

let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  localStorage.clear();
  await i18n.changeLanguage("zh");
  useChatStore.setState({
    active: null,
    bySession: {},
    openTabs: [{ engine: "pi", sessionId: "test-session", workspacePath: WS }],
  });
  resetSubagentWorkbenchStore();
  localStorage.setItem("ccgui-next.panelCollapsed", "1");
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

function StripWithLayout(props: ComponentProps<typeof RunStatusStrip>) {
  const layout = useLayoutPanels();
  return <div data-panel-collapsed={layout.panelCollapsed}>
    <span role="tab" aria-selected>{layout.panelTab}</span>
    <RunStatusStrip {...props} />
  </div>;
}

async function renderStrip(integrated = false, props?: Partial<ComponentProps<typeof RunStatusStrip>>) {
  await act(async () => {
    root.render(<StripWithLayout sessionKey={KEY} engine="pi" workspacePath={WS} integrated={integrated} {...props} />);
  });
}

function portalButton(text: string): HTMLButtonElement {
  const button = [...container.querySelectorAll("button")].find((item) => item.textContent?.trim() === text);
  expect(button, text).toBeTruthy();
  return button!;
}

async function click(el: Element) {
  await act(async () => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

function sectionButton(label: string): Element {
  const found = [...container.querySelectorAll<HTMLButtonElement>("button[aria-controls][aria-expanded]")].find(
    (el) => el.textContent?.includes(label),
  );
  expect(found, `section button ${label}`).toBeTruthy();
  return found!;
}

describe("RunStatusStrip", () => {
  it("drops an answered grant while the same turn is still streaming", async () => {
    const grant = { ...msg(3, "grant", "allow"), grant: { status: "pending" as const } };
    seed([...TURN.slice(0, 2), grant], true);
    await renderStrip(true);
    const status = () => container.querySelector('[role="status"]')?.textContent;
    expect(status()).toContain(i18n.t("chat.runAwaitingApproval"));
    await act(async () => seed([...TURN.slice(0, 2), { ...grant, grant: { status: "declined" } }], true));
    expect(status()).not.toContain(i18n.t("chat.runAwaitingApproval"));
  });

  it("clears the previous strip immediately on a tab switch or an observed launch", async () => {
    seed(TURN, true);
    await renderStrip(true);
    const strip = () => container.querySelector('[data-testid="run-status-strip"]');
    expect(strip()).not.toBeNull();
    const next = "pi/second";
    await act(async () => {
      useChatStore.setState({ bySession: {
        [KEY]: { ...EMPTY_SESSION, streaming: true, messages: TURN, observedTurn: 2 },
        [next]: { ...EMPTY_SESSION, streaming: true },
      } });
    });
    expect(strip()).toBeNull();
    await act(async () => {
      useChatStore.setState({ bySession: {
        [KEY]: { ...EMPTY_SESSION, streaming: true, messages: TURN },
        [next]: { ...EMPTY_SESSION, streaming: true, messages: [msg(1, "user", "hi")] },
      } });
    });
    expect(strip()).not.toBeNull();
    await renderStrip(true, { sessionKey: next });
    expect(strip()).toBeNull();
  });

  it("opens the integrated strip by default and can minimize and restore it", async () => {
    seed([todoMsg(1, { replace: true, items: [{ content: "Check", status: "active" }] }), msg(2, "tool", "Read")], true);
    await renderStrip(true);

    const collapse = () => container.querySelector(`[aria-label="${i18n.t("chat.runStatusCollapse")}"]`);
    const expand = () => container.querySelector(`[aria-label="${i18n.t("chat.runStatusExpand")}"]`);
    expect(collapse()?.getAttribute("aria-expanded")).toBe("true");
    expect(collapse()?.previousElementSibling?.getAttribute("aria-label")).toBe(i18n.t("chat.openSwimlane"));
    expect(expand()).toBeNull();

    await click(sectionButton("待办"));
    expect(container.querySelector("[data-testid='run-status-todos']")).not.toBeNull();
    await click(collapse()!);
    expect(container.querySelector("[data-testid='run-status-todos']")).toBeNull();
    expect(collapse()).toBeNull();
    expect(expand()?.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(expand());

    await click(expand()!);
    expect(sectionButton("待办").getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(collapse());
    expect(expand()).toBeNull();
  });

  it("renders nothing for plain-text streaming or idle chat without tools/subagents/bg/todos/files", async () => {
    const messages = [msg(1, "user", "hello"), msg(2, "assistant", "working")];
    seed(messages, true);
    await renderStrip(true);
    expect(container.querySelector('[data-testid="run-status-strip"]')).toBeNull();
    expect(container.querySelector('[role="progressbar"]')).toBeNull();

    await act(async () => seed(messages, false));
    expect(container.querySelector('[data-testid="run-status-strip"]')).toBeNull();
  });

  it("opens Changes and Swimlane directly and shows only one running focus", async () => {
    const bgTool: Message = {
      ...msg(2, "tool", "Bash"),
      ts: "2026-12-07T06:00:00.000Z",
      args: { command: "cargo test --lib", run_in_background: true, task_id: "bg-1" },
      result: "Command running in background with ID: bg-1",
    };
    const edit: Message = { ...msg(3, "tool", "edit_file", "/ws/src/a.ts"), args: { new_string: "x\ny", old_string: "z" } };
    seed([msg(1, "user", "run tests"), bgTool, edit, { ...TURN[1], seq: 4 }], true);
    await renderStrip(true);

    expect(container.querySelectorAll('[role="status"]')).toHaveLength(1);
    expect(container.querySelector('[role="status"]')?.textContent).toContain("正在运行 cargo test");
    expect(container.querySelector("[data-testid='run-status-edit-additions']")?.getAttribute("aria-label")).toBe("+2");
    expect(container.querySelector("[data-testid='run-status-edit-deletions']")?.getAttribute("aria-label")).toBe("−1");

    await click(container.querySelector(`[aria-label="${i18n.t("chat.runOpenChanges")}"]`)!);
    expect(container.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toBe("changes");
    expect(container.querySelector('[data-panel-collapsed="false"]')).not.toBeNull();
    expect(container.querySelector('[role="region"]')).toBeNull();

    await click(portalButton("后台 1"));
    expect(container.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toBe("swimlane");
    await click(portalButton("并行 1"));
    await click(container.querySelector('[aria-label="打开泳道"]')!);
    expect(container.querySelector('[role="region"]')).toBeNull();
  });

  it("exposes a keyboard and hover stop for the running turn", async () => {
    const onStop = vi.fn();
    seed([msg(1, "user", "check"), msg(2, "tool", "Bash")], true);
    await renderStrip(true, { onStop });
    const button = container.querySelector<HTMLButtonElement>(`[aria-label="${i18n.t("chat.stop")}"]`)!;
    expect(button.className).toContain("group-hover/run-status:opacity-100");
    expect(button.className).toContain("focus-visible:opacity-100");
    await click(button);
    expect(onStop).toHaveBeenCalledOnce();
  });

  it("prioritizes a permission request and jumps to its control", async () => {
    const focus = vi.fn();
    const error = { ...msg(2, "tool", "Bash"), args: { command: "cargo test" }, result: { exitCode: 1 } };
    seed([msg(1, "user", "check"), error], true);
    await renderStrip(true, { awaiting: "permission" });
    const anchor = document.createElement("div");
    anchor.id = runStatusAnchorId(KEY, "approval");
    anchor.focus = focus;
    container.appendChild(anchor);
    await click(container.querySelector('[role="status"] button')!);
    expect(focus).toHaveBeenCalledOnce();
    expect(container.querySelector('[role="status"]')?.textContent).toMatch(/等待/);
    expect(container.querySelector('[role="status"]')?.textContent).not.toContain("cargo test");
    anchor.remove();

    await renderStrip(true);
    expect(container.querySelector('[role="status"]')?.textContent).toBe("cargo test 失败");
    const jumpButton = container.querySelector<HTMLButtonElement>('[role="status"] button')!;
    expect(jumpButton.className).toContain("flex-1");
    await click(jumpButton);
    expect(useSubagentWorkbenchStore.getState().selectedKey).toBe(laneStepId(KEY, "main:2"));
  });

  it("shows an elapsed completion and only displays edits from the current turn", async () => {
    const start = "2026-12-07T06:00:00.000Z";
    seed([
      { ...msg(1, "user", "edit"), ts: start },
      { ...msg(2, "tool", "Edit", "/ws/src/a.ts"), ts: start, args: { new_string: "a" } },
      { ...msg(3, "assistant", "done"), ts: "2026-12-07T06:00:02.000Z", durationMs: 24500 },
    ], false);
    await renderStrip();
    expect(container.querySelector('[role="status"]')?.textContent).toContain("本轮已完成");
    expect(container.querySelector('[role="status"]')?.textContent).toContain("24.5s");
    expect(container.querySelector(`[aria-label="${i18n.t("chat.runOpenChanges")}"]`)).not.toBeNull();
    await act(async () => seed([...useChatStore.getState().bySession[KEY].messages,
      msg(4, "user", "hi"), msg(5, "assistant", "hello")], false));
    expect(container.querySelector('[data-testid="run-status-strip"]')).toBeNull();
  });

  it("settles a background agent through its hidden transcript result", async () => {
    const dispatch = { ...TURN[1], args: { tasks: [{ name: "Worker" }] } };
    seed([msg(1, "user", "review"), dispatch], true);
    await renderStrip();
    expect(container.querySelector('[role="status"]')?.textContent).toContain("Worker");
    await act(async () => seed([msg(1, "user", "review"), dispatch, {
      ...msg(4, AGENT_STATUS_ROLE, ""), result: { details: { jobs: [{ id: "Worker", status: "completed" }] } },
    }], false));
    expect(container.querySelector('[role="status"]')?.textContent).toContain("本轮已完成");
    expect(portalButton("并行 1")).not.toBeNull();
  });

  it("leaves only the permanent-service focus after the turn settles", async () => {
    seed([msg(1, "user", "serve"), {
      ...msg(2, "tool", "Bash"), args: { command: "pnpm tauri dev", run_in_background: true },
      result: { status: "running" },
    }], false);
    await renderStrip();
    expect(container.querySelector('[role="status"]')?.textContent).toContain("tauri dev 运行中");
    expect(portalButton("后台 1")).not.toBeNull();
  });

  it("closes the Todo popover on Escape and on an outside pointer press", async () => {
    seed([todoMsg(1, { replace: true, items: [{ content: "Check", status: "active" }] })], true);
    await renderStrip(true);
    await click(sectionButton("待办"));
    await act(async () => window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })));
    expect(container.querySelector('[role="region"]')).toBeNull();
    expect(document.activeElement).toBe(sectionButton("待办"));
    await click(sectionButton("待办"));
    await act(async () => document.body.dispatchEvent(new Event("pointerdown", { bubbles: true })));
    expect(container.querySelector('[role="region"]')).toBeNull();
  });

  it("excludes tool writes to device endpoints from change counts", async () => {
    seed([msg(1, "user", "device"), msg(2, "tool", "write", "device://serial/service")], false);
    await renderStrip();
    expect(container.querySelector(`[aria-label="${i18n.t("chat.runOpenChanges")}"]`)).toBeNull();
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

  it("keeps earlier page todos and applies the latest page's patches in order", async () => {
    seed([
      msg(3, "user", "continue"),
      todoMsg(4, { replace: false, items: [{ id: "check", content: "", status: "complete" }] }),
    ], false, [
      msg(1, "user", "plan"),
      todoMsg(2, { replace: true, items: [
        { id: "check", content: "检查分页", status: "pending" },
        { id: "review", content: "回归验证", status: "pending" },
      ] }),
    ]);
    await renderStrip();

    const button = sectionButton("待办");
    expect(button.textContent).toContain("1/2");
    await click(button);
    const panel = container.querySelector("[data-testid='run-status-todos']");
    expect(panel?.textContent).toContain("检查分页");
    expect(panel?.textContent).toContain("回归验证");
  });

  it("keeps a completed todo from an earlier page when its turn is still the current one", async () => {
    seed([msg(3, "assistant", "done")], false, [
      msg(1, "user", "plan"),
      todoMsg(2, { replace: true, items: [{ content: "检查分页", status: "complete" }] }),
    ]);
    await renderStrip();
    expect(sectionButton("待办").textContent).toContain("1/1");
  });

  it.each([
    [1, "本轮已完成"],
    [2, "搜索代码 失败"],
  ])("shows the correct finished status after Codex rg exits %s", async (exitCode, headline) => {
    seed([
      msg(1, "user", "search"),
      { ...msg(2, "tool", "shell"), args: { command: "rg nonexistent src" }, result: { exitCode, status: "failed" } },
    ], false);
    await renderStrip(false, { engine: "codex" });
    expect(container.querySelector('[role="status"]')?.textContent).toContain(headline);
  });

  it("folds todo snapshots and patches into the 待办 button", async () => {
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
    expect(sectionButton("待办").textContent).toContain("1/3");
    expect(container.querySelector('[role="status"]')?.textContent).toContain("修复");
    await click(sectionButton("待办"));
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

  it("correctly maps TaskCreate and subsequent TaskUpdate by taskId to complete status", async () => {
    seed(
      [
        msg(1, "user", "create and complete task"),
        {
          seq: 2,
          role: "tool",
          text: "TaskCreate",
          ts: null,
          args: { subject: "在输入框上方模块增加子代理任务信息与呼吸灯" },
          result: "Task #13 created successfully",
          todos: { replace: false, items: [{ id: "13", content: "在输入框上方模块增加子代理任务信息与呼吸灯", status: "pending" }] },
        },
        {
          seq: 3,
          role: "tool",
          text: "TaskUpdate",
          ts: null,
          args: { taskId: "13", status: "completed" },
          todos: { replace: false, items: [{ id: "13", content: "", status: "complete" }] },
        },
      ],
      false,
    );
    await renderStrip();

    expect(sectionButton("待办").textContent).toContain("1/1");
    await click(sectionButton("待办"));
    const panel = container.querySelector("[data-testid='run-status-todos']")?.textContent;
    expect(panel).toContain("在输入框上方模块增加子代理任务信息与呼吸灯");
    expect(panel).toContain("已完成");
    expect(panel).not.toContain("待处理");
  });

  it("reads completed todo snapshot from message.result without pre-set message.todos", async () => {
    seed(
      [
        msg(1, "user", "complete todo"),
        {
          seq: 2,
          role: "tool",
          text: "todo",
          ts: null,
          args: { op: "init" },
          result: { details: { phases: [{ name: "phase1", tasks: [{ content: "修复状态问题", status: "completed" }] }] } },
        },
        msg(3, "assistant", "done"),
      ],
      false,
    );
    await renderStrip();
    expect(sectionButton("待办").textContent).toContain("1/1");
    expect(container.querySelector("[class~='motion-safe:animate-ping']")).toBeNull();
  });

  it("drills down into task detail and execution status on click, and returns on back", async () => {
    seed(
      [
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
                  tasks: [{ content: "定位页面查询零条数原因", status: "completed", detail: "排查数据库连接池与实体映射" }],
                },
              ],
            },
          },
        },
        msg(3, "assistant", "done"),
      ],
      false,
    );
    await renderStrip();
    await click(sectionButton("待办"));

    const row = container.querySelector<HTMLButtonElement>("[data-todo-item-key]")!;
    expect(row.textContent).toContain("定位页面查询零条数原因");
    await click(row);

    const overlay = container.querySelector("[data-testid='todo-detail-overlay']");
    expect(overlay?.textContent).toContain("Diagnose");
    expect(overlay?.textContent).toContain("排查数据库连接池与实体映射");

    const back = container.querySelector<HTMLButtonElement>("[aria-label='返回任务列表']")!;
    expect(document.activeElement).toBe(back);
    await click(back);
    expect(container.querySelector("[data-testid='todo-detail-overlay']")).toBeNull();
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
    expect(container.querySelector('[data-testid="run-status-strip"]')).not.toBeNull();

    await act(async () => {
      root.render(<RunStatusStrip sessionKey="B" engine="pi" workspacePath={WS} />);
    });
    expect(container.querySelector('[data-testid="run-status-strip"]')).toBeNull();
  });


});
