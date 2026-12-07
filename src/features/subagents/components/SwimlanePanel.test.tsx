import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { useChatStore } from "@/features/chat/store";
import { sessionKey } from "@/features/chat/store/persistence";
import { applyStreamParts, EMPTY_SESSION } from "@/features/chat/store/stream";
import { useGitStore } from "@/features/git/store";
import { AGENT_STATUS_ROLE, ipc, type Message } from "@/lib/ipc";
import { resetSubagentWorkbenchStore } from "../store";
import * as runSteps from "@/features/chat/components/agent-task-steps";
import { SwimlanePanel } from "./SwimlanePanel";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;

beforeEach(async () => {
  await i18n.changeLanguage("zh");
  resetSubagentWorkbenchStore();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

function renderPanel(workspacePath = "/repo") {
  act(() => {
    root.render(<SwimlanePanel workspacePath={workspacePath} />);
  });
}

describe("SwimlanePanel", () => {
  it("renders empty placeholder when session has no tools, subagents, or background tasks", () => {
    const active = { engine: "claude", sessionId: "s-empty", workspacePath: "/repo" };
    useChatStore.setState({
      active,
      bySession: {
        [sessionKey("claude", "s-empty", "/repo")]: {
          ...EMPTY_SESSION,
          messages: [
            { seq: 1, role: "user", text: "hi", ts: null },
            { seq: 2, role: "assistant", text: "hello", ts: null },
          ],
          streaming: true,
        },
      },
    });
    renderPanel();
    expect(container.querySelector('[data-testid="swimlane-panel"]')).toBeNull();
    expect(container.textContent).toContain("当前会话暂无任务流");
  });

  it("shows task types for PowerShell and MCP with full details on selection", () => {
    const active = { engine: "codex", sessionId: "s-command", workspacePath: "/repo" };
    const command = String.raw`"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe" -Command "rg status src"`;
    const messages: Message[] = [
      { seq: 1, role: "user", text: "inspect", ts: null },
      {
        seq: 2, role: "tool", text: command, ts: null,
        args: { command, cwd: "C:/repo" }, result: { aggregatedOutput: "found a match", exitCode: 0 },
      },
      {
        seq: 3, role: "tool", text: "minecraft_status", ts: null,
        args: { server: "minecraft", tool: "minecraft_status", arguments: { world: "creative" } },
        result: { content: [{ type: "text", text: "world ready" }] },
      },
    ];
    useChatStore.setState({
      active,
      bySession: { [sessionKey(active.engine, active.sessionId, active.workspacePath)]: { ...EMPTY_SESSION, messages } },
    });
    renderPanel();

    const shell = container.querySelector('[data-swimlane-node="main:2"]')!;
    const mcp = container.querySelector('[data-swimlane-node="main:3"]')!;
    expect(shell.textContent).toContain("搜索代码");
    expect(shell.textContent).not.toContain("powershell.exe");
    expect(mcp.textContent).toContain("查询状态");
    expect(mcp.textContent).not.toContain("minecraft_status");

    const inspector = () => container.querySelector('[data-testid="swimlane-node-detail"]')?.textContent;
    act(() => shell.dispatchEvent(new MouseEvent("click", { bubbles: true })));
    expect(inspector()).toContain(command);
    expect(inspector()).toContain("C:/repo");
    expect(inspector()).toContain("found a match");
    act(() => mcp.dispatchEvent(new MouseEvent("click", { bubbles: true })));
    expect(inspector()).toContain("minecraft_status");
    expect(inspector()).toContain('"world": "creative"');
    expect(inspector()).toContain("world ready");
  });

  it("opens a forty percent drawer with every grouped operation and sends edits to Changes", async () => {
    const active = { engine: "codex", sessionId: "phase-detail", workspacePath: "/repo" };
    const ts = (sec: number) => new Date(sec * 1000).toISOString();
    const messages: Message[] = [
      { seq: 1, role: "user", text: "Keep this out of the diagram", ts: ts(1) },
      { seq: 2, role: "tool", text: "Read", path: "/repo/a.ts", ts: ts(2), result: "contents" },
      { seq: 3, role: "tool", text: "Grep", args: { pattern: "needle" }, ts: ts(3), result: "match" },
      { seq: 4, role: "tool", text: "Edit", path: "/repo/a.ts", ts: ts(5), result: "saved" },
      { seq: 5, role: "tool", text: "Write", path: "/repo/b.ts", ts: ts(7), result: "saved" },
      { seq: 6, role: "assistant", text: "Keep the answer out too", ts: ts(8) },
    ];
    useChatStore.setState({ active, bySession: { "codex/phase-detail": { ...EMPTY_SESSION, messages } } });
    renderPanel();

    const track = container.querySelector('[data-testid="swimlane-track"]')!;
    const read = track.querySelector('[data-swimlane-node="main:2"]')!;
    const edit = track.querySelector('[data-swimlane-node="main:4"]')!;
    expect(track.querySelectorAll("[data-swimlane-node]")).toHaveLength(2);
    expect(track.textContent).not.toContain("needle");
    expect(track.textContent).not.toContain("Keep");
    act(() => read.dispatchEvent(new MouseEvent("click", { bubbles: true })));
    const drawer = () => container.querySelector('[data-testid="swimlane-node-detail"]');
    expect(drawer()?.classList.contains("h-[40%]")).toBe(true);
    expect(drawer()?.textContent).toContain("/repo/a.ts");
    expect(drawer()?.textContent).toContain("needle");
    expect(drawer()?.textContent).toContain("1.0s");
    expect(drawer()?.textContent).toContain("2.0s");
    expect(track.querySelector('[data-swimlane-node="main:2"]')).toBe(read);

    act(() => edit.dispatchEvent(new MouseEvent("click", { bubbles: true })));
    const changes = [...drawer()!.querySelectorAll("button")].filter((button) => button.textContent === i18n.t("chat.runOpenChanges"));
    expect(changes).toHaveLength(2);
    act(() => changes[1].click());
    expect(useGitStore.getState().changesTarget).toEqual({ workspacePath: "/repo", path: "/repo/b.ts" });
    act(() => edit.dispatchEvent(new MouseEvent("click", { bubbles: true })));
    expect(edit.getAttribute("aria-pressed")).toBe("false");
  });

  it("reads live command output and stops the exact Claude background task and assistant", async () => {
    const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({ output: "live stdout" });
    try {
      const active = { engine: "claude", sessionId: "live", workspacePath: "/repo" };
      const report = (seq: number, id: string, toolUseId: string, status: string): Message => ({
        seq, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id, tool_use_id: toolUseId, status, last_tool_name: "Read" } },
      });
      const messages: Message[] = [
        { seq: 1, role: "user", text: "run checks", ts: null },
        { seq: 2, role: "tool", text: "Bash", toolCallId: "call-bash", ts: null,
          args: { command: "cargo test --lib", run_in_background: true }, result: { stderr: "compiler warning" } },
        report(3, "native-bash", "call-bash", "running"),
        { seq: 4, role: "tool", text: "Agent", toolCallId: "call-agent", ts: null,
          args: { description: "Review", prompt: "Read changed files and report findings in full" } },
        report(5, "native-agent", "call-agent", "running"),
      ];
      useChatStore.setState({ active, bySession: { "claude/live": { ...EMPTY_SESSION, messages } } });
      renderPanel();

      const drawer = () => container.querySelector('[data-testid="swimlane-node-detail"]');
      await act(async () => (container.querySelector('[data-swimlane-node="bg:2"]') as HTMLButtonElement).click());
      expect(control).toHaveBeenCalledWith("live", "native-bash", false);
      expect(drawer()?.textContent).toContain("cargo test --lib");
      expect(drawer()?.textContent).toContain("live stdout");
      expect(drawer()?.textContent).toContain("compiler warning");

      const stop = () => [...drawer()!.querySelectorAll("button")].find((button) => button.textContent?.includes(i18n.t("subagents.stopAction")))!;
      await act(async () => stop().click());
      expect(control).toHaveBeenCalledWith("live", "native-bash", true);
      const agent = [...container.querySelectorAll<HTMLButtonElement>("[data-swimlane-node]")].find((node) => node.textContent?.includes("Review"))!;
      await act(async () => agent.click());
      expect(drawer()?.textContent).toContain("Read changed files and report findings in full");
      expect(drawer()?.textContent).toContain("Read");
      await act(async () => stop().click());
      expect(control).toHaveBeenCalledWith("live", "native-agent", true);
    } finally {
      control.mockRestore();
    }
  });

  it("renders 2 columns (Main + Background) for single-model run with background tasks", () => {
    const active = { engine: "codex", sessionId: "s-single", workspacePath: "/repo" };
    const messages: Message[] = [
      { seq: 1, role: "user", text: "run tests", ts: "2026-12-07T06:00:00.000Z" },
      { seq: 2, role: "tool", text: "read_file", path: "/repo/src/a.ts", ts: "2026-12-07T06:00:01.000Z", result: "ok" },
      {
        seq: 3,
        role: "tool",
        text: "Bash",
        ts: "2026-12-07T06:00:03.000Z",
        args: { command: "pnpm tauri dev", run_in_background: true, task_id: "bg-dev" },
        result: "running in background",
      },
      {
        seq: 4,
        role: "tool",
        text: "Bash",
        ts: "2026-12-07T06:00:04.000Z",
        args: { command: "cargo test", run_in_background: true, task_id: "bg-test" },
        result: "Command running in background with ID: bg-test",
      },
    ];
    useChatStore.setState({
      active,
      bySession: {
        [sessionKey("codex", "s-single", "/repo")]: { ...EMPTY_SESSION, messages, streaming: true },
      },
    });
    renderPanel();

    expect(container.textContent).toContain("主对话");
    expect(container.textContent).toContain("后台");
    expect(container.textContent).not.toContain("子助手");
    expect(container.querySelector('[data-testid="swimlane-persistent-bar"]')?.textContent).toContain("tauri dev");

    const bgNode = container.querySelector('[data-swimlane-node="bg:4"]')!;
    act(() => bgNode.dispatchEvent(new MouseEvent("click", { bubbles: true })));
    expect(container.querySelector('[data-testid="swimlane-node-detail"]')?.textContent).toContain("cargo test");
  });

  it("renders 3 columns (Main + Subagents + Background) and filters running tasks", () => {
    const active = { engine: "claude", sessionId: "s-multi", workspacePath: "/repo" };
    const interrupt = vi.fn(async () => {});
    const messages: Message[] = [
      { seq: 1, role: "user", text: "refactor and verify", ts: "2026-12-07T06:00:00.000Z" },
      { seq: 2, role: "tool", text: "read_file", path: "/repo/src/lib.rs", ts: "2026-12-07T06:00:01.000Z", result: "ok" },
      { seq: 3, role: "tool", text: "edit_file", path: "/repo/src/lib.rs", ts: "2026-12-07T06:00:02.500Z", result: "ok" },
      {
        seq: 4,
        role: "tool",
        text: "task · Dispatching subagents",
        ts: "2026-12-07T06:00:05.000Z",
        args: {
          tasks: [
            { name: "Explore", agent: "explore", task: "检索逻辑" },
            { name: "Reviewer", agent: "reviewer", task: "审查并发" },
          ],
        },
      },
      {
        seq: 5,
        role: AGENT_STATUS_ROLE,
        text: "",
        ts: "2026-12-07T06:00:13.000Z",
        result: {
          details: {
            jobs: [
              { id: "Explore", status: "completed", result: "已定位 3 处并发点" },
              { id: "Reviewer", status: "running" },
            ],
          },
        },
      },
      {
        seq: 6,
        role: "tool",
        text: "Bash",
        ts: "2026-12-07T06:00:14.000Z",
        args: { command: "cargo check", run_in_background: true, task_id: "bg-check" },
        result: { status: "completed", output: "Finished dev" },
      },
      {
        seq: 7,
        role: "tool",
        text: "Bash",
        ts: "2026-12-07T06:00:17.000Z",
        args: { command: "cargo test", run_in_background: true, task_id: "bg-test" },
        result: "Command running in background with ID: bg-test",
      },
    ];
    useChatStore.setState({
      active,
      interrupt,
      bySession: {
        [sessionKey("claude", "s-multi", "/repo")]: { ...EMPTY_SESSION, messages, streaming: true },
      },
    });
    renderPanel();

    expect(container.textContent).toContain("主对话");
    expect(container.textContent).toContain("子助手");
    expect(container.textContent).toContain("后台");
    expect(container.querySelectorAll("[data-swimlane-node]")).toHaveLength(7);
    expect(container.textContent).not.toContain("等待汇总");
    expect(container.textContent).not.toContain("2 运行中 · 2 已完成");

    const runningTab = [...container.querySelectorAll('[role="tab"]')].find((el) => el.textContent === "运行")!;
    act(() => runningTab.dispatchEvent(new MouseEvent("click", { bubbles: true })));
    expect(container.querySelectorAll("[data-swimlane-node]")).toHaveLength(2);
  });
});

it("does no graph work while hidden or when another session streams, and keeps its filter", () => {
  const derive = vi.spyOn(runSteps, "deriveSessionRunGraph");
  const active = { engine: "claude", sessionId: "s-visible", workspacePath: "/repo" };
  const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
  const otherKey = sessionKey(active.engine, "s-other", active.workspacePath);
  const messages: Message[] = [
    { seq: 1, role: "user", text: "hi", ts: null },
    { seq: 2, role: "tool", text: "Read", ts: null, result: "ok" },
    { seq: 3, role: "assistant", text: "Result", ts: null, live: true },
  ];
  useChatStore.setState({ active, bySession: { [key]: { ...EMPTY_SESSION, messages, streaming: true } } });
  const show = (visible: boolean) => act(() => root.render(<SwimlanePanel workspacePath="/repo" visible={visible} />));
  try {
    show(false);
    expect(derive).not.toHaveBeenCalled();
    show(true);
    expect(derive).toHaveBeenCalledTimes(1);
    const running = container.querySelectorAll<HTMLButtonElement>('[role="tab"]')[1];
    act(() => running.click());
    const grown = applyStreamParts(messages, [{ kind: "delta", text: " more" }], null);
    act(() => useChatStore.setState({
      bySession: {
        [key]: { ...EMPTY_SESSION, messages: grown, streaming: true },
        [otherKey]: { ...EMPTY_SESSION, messages: grown, streaming: true },
      },
    }));
    expect(derive).toHaveBeenCalledTimes(1);
    show(false);
    act(() => useChatStore.setState({
      bySession: { [key]: { ...EMPTY_SESSION, messages: [...grown, { seq: 4, role: "tool", text: "Bash", ts: null }] } },
    }));
    expect(derive).toHaveBeenCalledTimes(1);
    show(true);
    expect(derive).toHaveBeenCalledTimes(2);
    expect(container.querySelectorAll('[role="tab"]')[1].getAttribute("aria-selected")).toBe("true");
  } finally {
    derive.mockRestore();
  }
});

it("batches edge measurements in animation frames and leaves them alone while clocks tick", () => {
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval", "requestAnimationFrame", "cancelAnimationFrame"] });
  const bounds = vi.spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockImplementation(() => new DOMRect(0, 0, 400, 300));
  const active = { engine: "claude", sessionId: "s-edges", workspacePath: "/repo" };
  const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
  const ts = new Date(Date.now() - 1_000).toISOString();
  const messages: Message[] = [
    { seq: 1, role: "user", text: "run", ts },
    { seq: 2, role: "tool", text: "Read", ts, result: "ok" },
    { seq: 3, role: "tool", text: "Bash", ts, args: { command: "cargo check", run_in_background: true } },
  ];
  useChatStore.setState({ active, bySession: { [key]: { ...EMPTY_SESSION, messages, streaming: true } } });
  try {
    renderPanel();
    expect(bounds).not.toHaveBeenCalled();
    act(() => vi.advanceTimersToNextFrame());
    expect(bounds).toHaveBeenCalled();
    const rectReads = bounds.mock.calls.length;
    const text = container.querySelector('[data-swimlane-node="bg:3"]')?.textContent;
    act(() => vi.advanceTimersByTime(1_000));
    expect(container.querySelector('[data-swimlane-node="bg:3"]')?.textContent).not.toBe(text);
    expect(bounds).toHaveBeenCalledTimes(rectReads);

    act(() => root.render(<SwimlanePanel workspacePath="/repo" visible={false} />));
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    bounds.mockRestore();
    vi.useRealTimers();
  }
});
