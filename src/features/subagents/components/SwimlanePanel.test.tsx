import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { useChatStore } from "@/features/chat/store";
import { sessionKey } from "@/features/chat/store/persistence";
import { applyStreamParts, EMPTY_SESSION } from "@/features/chat/store/stream";
import { useGitStore } from "@/features/git/store";
import { AGENT_STATUS_ROLE, ipc, type Message } from "@/lib/ipc";
import { laneStepId } from "../overview";
import { resetSubagentWorkbenchStore, useSubagentWorkbenchStore } from "../store";
import { SubagentWorkbench } from "./SubagentWorkbench";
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

function drawer(): HTMLElement {
  const element = container.querySelector<HTMLElement>('[data-testid="swimlane-node-detail"]');
  if (!element) throw new Error("Inspector is closed");
  return element;
}

function disclosure(root: ParentNode, text?: string): HTMLButtonElement {
  const button = [...root.querySelectorAll<HTMLButtonElement>("button[aria-expanded]")].find((item) =>
    text === undefined || item.textContent?.includes(text),
  );
  if (!button) throw new Error("Disclosure button missing");
  return button;
}

describe("SwimlanePanel", () => {
  it.each(["false", "throw"])("allows retry after a session stop is rejected (%s)", async (failure) => {
    const active = { engine: "claude", sessionId: "stop-retry", workspacePath: "/repo" };
    const interrupt = vi.spyOn(useChatStore.getState(), "interrupt");
    const native = vi.spyOn(ipc, "interruptSession");
    if (failure === "false") native.mockResolvedValueOnce(false);
    else native.mockRejectedValueOnce(new Error("IPC failed"));
    native.mockResolvedValueOnce(true);
    useChatStore.setState({ active, bySession: { "claude/stop-retry": { ...EMPTY_SESSION, streaming: true, messages: [
      { seq: 1, role: "tool", text: "Bash", args: { command: "sleep 120", run_in_background: true }, ts: null },
    ] } } });
    try {
      renderPanel();
      act(() => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:1"]')!.click());
      const stop = [...drawer().querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes(i18n.t("subagents.stopSessionAction")))!;
      await act(async () => stop.click());
      expect(drawer().textContent).toContain(i18n.t("subagents.stopUnavailable"));
      expect(drawer().textContent).not.toContain(i18n.t("subagents.stopRequested"));
      expect(stop.disabled).toBe(false);
      expect(useChatStore.getState().bySession["claude/stop-retry"].streaming).toBe(true);
      await act(async () => stop.click());
      expect(interrupt).toHaveBeenCalledTimes(2);
      expect(native.mock.calls).toEqual([["stop-retry"], ["stop-retry"]]);
      expect(useChatStore.getState().bySession["claude/stop-retry"].streaming).toBe(false);
    } finally { interrupt.mockRestore(); native.mockRestore(); }
  });

  it.each([
    { toolCallId: undefined, nativeTaskRunAmbiguous: false },
    { toolCallId: "call-a", nativeTaskRunAmbiguous: true },
  ])("separates disabled task stop from explicit session stop for an unsafe native binding %o", async binding => {
    const active = { engine: "claude", sessionId: "unsafe-stop", workspacePath: "/repo" };
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const messages: Message[] = [
      { seq: 1, role: "tool", text: "Bash", ts: null, toolCallId: "call-a", args: { command: "sleep 10", run_in_background: true } },
      { seq: 2, role: AGENT_STATUS_ROLE, text: "", ts: null, result: { claudeTask: { id: "task-a", tool_use_id: "call-a", status: "running" } } },
    ];
    const graph = runSteps.deriveSessionRunGraph(messages, [], true, "claude");
    expect(graph.backgroundTasks[0].nativeTaskId).toBe("task-a");
    const derive = vi.spyOn(runSteps, "deriveSessionRunGraph").mockReturnValue({
      ...graph, backgroundTasks: [{ ...graph.backgroundTasks[0], ...binding }],
    });
    const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({});
    const interrupt = vi.spyOn(useChatStore.getState(), "interrupt").mockResolvedValueOnce(false).mockResolvedValue(true);
    const setStreaming = (streaming: boolean) => useChatStore.setState({
      active, bySession: { [key]: { ...EMPTY_SESSION, streaming, messages } },
    });
    try {
      setStreaming(true);
      renderPanel();
      act(() => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:1"]')!.click());
      const actions = () => [...drawer().querySelectorAll<HTMLButtonElement>("footer button")];
      expect(actions().map(b => [b.title, b.disabled])).toEqual([
        [i18n.t("subagents.stopUnavailable"), true],
        [i18n.t("subagents.stopScope"), false],
      ]);
      const [task, session] = actions();
      expect(session.textContent).toContain(i18n.t("subagents.stopSessionAction"));
      await act(async () => task.click());
      expect(interrupt).not.toHaveBeenCalled();
      await act(async () => session.click());
      expect(drawer().textContent).toContain(i18n.t("subagents.stopUnavailable"));
      expect(session.disabled).toBe(false);
      await act(async () => session.click());
      expect(interrupt.mock.calls).toEqual([[active], [active]]);
      expect(drawer().textContent).toContain(i18n.t("subagents.stopRequested"));
      expect(session.disabled).toBe(true);
      expect(control).not.toHaveBeenCalled();
      act(() => setStreaming(false));
      expect(actions()).toEqual([task]);
    } finally {
      derive.mockRestore();
      control.mockRestore();
      interrupt.mockRestore();
    }
  });

  it("keeps a sibling background task and foreground turn active after stopping one Claude task", async () => {
    const active = { engine: "claude", sessionId: "sibling-stop", workspacePath: "/repo" };
    const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({});
    const interrupt = vi.spyOn(useChatStore.getState(), "interrupt");
    const messages: Message[] = [
      { seq: 1, role: "user", text: "run task A and task B", ts: null },
      { seq: 2, role: "tool", text: "Bash", ts: null, toolCallId: "call-a", args: { command: "sleep 10", run_in_background: true } },
      { seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null, result: { claudeTask: { id: "task-a", tool_use_id: "call-a", status: "running" } } },
      { seq: 4, role: "tool", text: "Bash", ts: null, toolCallId: "call-b", args: { command: "sleep 20", run_in_background: true } },
      { seq: 5, role: AGENT_STATUS_ROLE, text: "", ts: null, result: { claudeTask: { id: "task-b", tool_use_id: "call-b", status: "running" } } },
    ];
    useChatStore.setState({ active, bySession: { [sessionKey(active.engine, active.sessionId, active.workspacePath)]: { ...EMPTY_SESSION, streaming: true, messages } } });
    try {
      renderPanel();
      act(() => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:2"]')!.click());
      expect(drawer().querySelectorAll("footer button")).toHaveLength(1);
      const stop = [...drawer().querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent?.includes(i18n.t("subagents.stopAction")))!;
      await act(async () => stop.click());

      expect(control.mock.calls).toEqual([
        ["sibling-stop", "task-a", false, undefined, "call-a"],
        ["sibling-stop", "task-a", true, undefined, "call-a"],
      ]);
      expect(interrupt).not.toHaveBeenCalled();
      const stopped: Message = { seq: 6, role: AGENT_STATUS_ROLE, text: "", ts: null, result: { claudeTask: { id: "task-a", status: "stopped" } } };
      const graph = runSteps.deriveSessionRunGraph([...messages, stopped], [], true, "claude");
      expect(graph.backgroundTasks.map(({ nativeTaskId, state }) => [nativeTaskId, state])).toEqual([
        ["task-a", "stopped"], ["task-b", "active"],
      ]);
      expect(graph.mainSteps).toEqual([]);
    } finally { control.mockRestore(); interrupt.mockRestore(); }
  });

  it("keeps a Claude task active and retryable when its task-scoped stop fails", async () => {
    const active = { engine: "claude", sessionId: "task-stop-retry", workspacePath: "/repo" };
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const control = vi.spyOn(ipc, "controlClaudeTask").mockImplementation((_sessionId, _taskId, stop) => {
      if (!stop) return Promise.resolve({ output: "" });
      return control.mock.calls.filter(([, , isStop]) => isStop).length === 1
        ? Promise.reject(new Error("TaskStop failed"))
        : Promise.resolve({});
    });
    const interrupt = vi.spyOn(useChatStore.getState(), "interrupt");
    const messages: Message[] = [
      { seq: 1, role: "user", text: "run task A and task B", ts: null },
      { seq: 2, role: "tool", text: "Bash", ts: null, toolCallId: "call-a", args: { command: "sleep 10", run_in_background: true } },
      { seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null, result: { claudeTask: { id: "task-a", tool_use_id: "call-a", status: "running" } } },
      { seq: 4, role: "tool", text: "Bash", ts: null, toolCallId: "call-b", args: { command: "sleep 20", run_in_background: true } },
      { seq: 5, role: AGENT_STATUS_ROLE, text: "", ts: null, result: { claudeTask: { id: "task-b", tool_use_id: "call-b", status: "running" } } },
    ];
    useChatStore.setState({ active, bySession: { [key]: { ...EMPTY_SESSION, streaming: true, messages } } });
    try {
      renderPanel();
      act(() => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:2"]')!.click());
      const stop = [...drawer().querySelectorAll<HTMLButtonElement>("button")]
        .find((button) => button.textContent?.includes(i18n.t("subagents.stopAction")))!;

      await act(async () => stop.click());
      expect(control.mock.calls.filter(([, , isStop]) => isStop)).toEqual([[
        "task-stop-retry", "task-a", true, undefined, "call-a",
      ]]);
      expect(stop.disabled).toBe(false);
      expect(useChatStore.getState().bySession[key].streaming).toBe(true);
      expect(runSteps.deriveSessionRunGraph(useChatStore.getState().bySession[key].messages, [], true, "claude").backgroundTasks.map(({ state }) => state))
        .toEqual(["active", "active"]);

      await act(async () => stop.click());
      expect(control.mock.calls.filter(([, , isStop]) => isStop)).toEqual([
        ["task-stop-retry", "task-a", true, undefined, "call-a"],
        ["task-stop-retry", "task-a", true, undefined, "call-a"],
      ]);
      expect(interrupt).not.toHaveBeenCalled();
      expect(stop.disabled).toBe(true);
      expect(useChatStore.getState().bySession[key].streaming).toBe(true);
    } finally { control.mockRestore(); interrupt.mockRestore(); }
  });

  it("never falls back to interrupting the foreground session for an unaddressable lane", async () => {
    const active = { engine: "codex", sessionId: "foreground-and-bg", workspacePath: "/repo" };
    const interrupt = vi.spyOn(useChatStore.getState(), "interrupt");
    const nativeInterrupt = vi.spyOn(ipc, "interruptSession");
    useChatStore.setState({ active, bySession: {
      [sessionKey(active.engine, active.sessionId, active.workspacePath)]: {
        ...EMPTY_SESSION, streaming: true,
        messages: [
          { seq: 1, role: "user", text: "run in parallel", ts: null },
          { seq: 2, role: "tool", text: "Bash", ts: null, args: { command: "sleep 120", run_in_background: true } },
        ],
      },
    } });
    renderPanel();
    act(() => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:2"]')!.click());
    const stop = [...drawer().querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent?.includes(i18n.t("subagents.stopAction")))!;
    await act(async () => stop.click());
    expect(interrupt).not.toHaveBeenCalled();
    expect(nativeInterrupt).not.toHaveBeenCalled();
    expect(stop.disabled).toBe(true);
    expect(stop.title).toBe(i18n.t("subagents.stopUnavailable"));
    interrupt.mockRestore();
    nativeInterrupt.mockRestore();
  });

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
    expect(drawer().querySelector("pre")).toBeNull();
    act(() => disclosure(drawer()).click());
    expect(inspector()).toContain(command);
    expect(inspector()).toContain("C:/repo");
    expect(inspector()).toContain("found a match");
    act(() => mcp.dispatchEvent(new MouseEvent("click", { bubbles: true })));
    expect(drawer().querySelector("pre")).toBeNull();
    act(() => disclosure(drawer()).click());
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
      const report = (seq: number, id: string, toolUseId: string, status: string, lastTool = "Read"): Message => ({
        seq, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id, tool_use_id: toolUseId, status, last_tool_name: lastTool } },
      });
      const messages: Message[] = [
        { seq: 1, role: "user", text: "run checks", ts: null },
        { seq: 2, role: "tool", text: "Bash", toolCallId: "call-bash", ts: null,
          args: { command: "cargo test --lib" }, result: "id: native-bash-b" },
        report(3, "native-bash", "call-bash", "running"),
        { seq: 4, role: "tool", text: "Bash", toolCallId: "call-bash-b", ts: null,
          args: { command: "sleep 180", run_in_background: true } },
        report(5, "native-bash-b", "call-bash-b", "running"),
        { seq: 6, role: "tool", text: "Agent", toolCallId: "call-agent", ts: null,
          args: { description: "Review", prompt: "Read changed files and report findings in full" } },
        report(7, "native-agent", "call-agent", "running"),
        report(8, "native-agent", "call-agent", "running", "Grep"),
      ];
      useChatStore.setState({ active, bySession: { "claude/live": { ...EMPTY_SESSION, messages } } });
      renderPanel();

      const drawer = () => container.querySelector('[data-testid="swimlane-node-detail"]');
      await act(async () => (container.querySelector('[data-swimlane-node="bg:2"]') as HTMLButtonElement).click());
      expect(control).toHaveBeenCalledExactlyOnceWith("live", "native-bash", false, undefined, "call-bash");
      act(() => disclosure(drawer()!).click());
      expect(drawer()?.textContent).toContain("cargo test --lib");
      expect(drawer()?.textContent).toContain("live stdout");

      const stop = () => [...drawer()!.querySelectorAll("button")].find((button) => button.textContent?.includes(i18n.t("subagents.stopAction")))!;
      await act(async () => stop().click());
      expect(control).toHaveBeenCalledWith("live", "native-bash", true, undefined, "call-bash");
      expect(control.mock.calls.some(([, id]) => id === "native-bash-b")).toBe(false);
      const stopped: Message = { seq: 9, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id: "native-bash", status: "stopped" } } };
      act(() => useChatStore.setState({ bySession: { "claude/live": { ...EMPTY_SESSION, messages: [...messages, stopped] } } }));
      expect(runSteps.deriveSessionRunGraph([...messages, stopped], [], false, "claude").backgroundTasks.map((task) => task.state)).toEqual(["stopped", "active"]);
      const agent = [...container.querySelectorAll<HTMLButtonElement>("[data-swimlane-node]")].find((node) => node.textContent?.includes("Review"))!;
      await act(async () => agent.click());
      expect(drawer()?.textContent).toContain("Read changed files and report findings in full");
      expect(drawer()?.textContent).toContain("Read");
      expect(drawer()?.textContent).toContain("Grep");
      await act(async () => stop().click());
      expect(control).toHaveBeenCalledWith("live", "native-agent", true, undefined, "call-agent");
    } finally {
      control.mockRestore();
    }
  });

  it("shows a Claude subagent failure on both its node and its inspector", () => {
    const active = { engine: "claude", sessionId: "failed-agent", workspacePath: "/repo" };
    const messages: Message[] = [
      { seq: 1, role: "tool", text: "Agent", ts: null, toolCallId: "call-agent",
        args: { description: "Review", prompt: "Inspect the patch" } },
      { seq: 2, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id: "agent", tool_use_id: "call-agent", status: "failed", summary: "Review ran out of time" } } },
    ];
    useChatStore.setState({ active, bySession: { "claude/failed-agent": { ...EMPTY_SESSION, messages } } });
    renderPanel();

    const node = [...container.querySelectorAll<HTMLButtonElement>("[data-swimlane-node]")]
      .find((item) => item.textContent?.includes("Review"))!;
    expect(node.querySelector("svg.text-text-error-primary")).not.toBeNull();
    act(() => node.click());
    expect(drawer().querySelector("header svg.text-text-error-primary")).not.toBeNull();
    expect(drawer().textContent).toContain("Review ran out of time");
  });

  it.each(["paused", "stopped", "failed"])("keeps a %s background task non-running in its node and inspector", async (status) => {
    const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({ output: "unexpected read" });
    try {
      const active = { engine: "claude", sessionId: "settled-background", workspacePath: "/repo" };
      const messages: Message[] = [
        { seq: 1, role: "tool", text: "Bash", ts: null, toolCallId: "call-bg",
          args: { command: "sleep 120", run_in_background: true } },
        { seq: 2, role: AGENT_STATUS_ROLE, text: "", ts: null,
          result: { claudeTask: { id: "native-bg", tool_use_id: "call-bg", status } } },
      ];
      useChatStore.setState({ active, bySession: { "claude/settled-background": { ...EMPTY_SESSION, messages } } });
      renderPanel();
      const node = container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:1"]')!;
      expect(node.querySelector("svg.text-notification-success-foreground")).toBeNull();
      expect(node.textContent).toContain(i18n.t(`subagents.status.${status}`));
      await act(async () => node.click());
      expect(drawer().querySelector("header svg.text-notification-success-foreground")).toBeNull();
      expect([...drawer().querySelectorAll("button")].some((button) =>
        button.textContent?.includes(i18n.t("subagents.stopAction")))).toBe(false);
      expect(control).not.toHaveBeenCalled();
    } finally {
      control.mockRestore();
    }
  });

  it.each([true, false])("blocks reads and stops from the previous runless task after an unbound restart (failed: %s)", async failed => {
    const active = { engine: "claude", sessionId: "reused-task", workspacePath: "/repo" };
    const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({ output: "wrong owner" });
    const interrupt = vi.spyOn(useChatStore.getState(), "interrupt").mockResolvedValue(true);
    const messages: Message[] = [
      { seq: 1, role: "tool", text: "Bash", ts: null, toolCallId: "a",
        args: { command: "sleep 10", run_in_background: true } },
      { seq: 2, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id: "t", event: "started", tool_use_id: "a", status: "running" } } },
    ];
    if (failed) messages.push({ seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { claudeTask: { id: "t", tool_use_id: "a", status: "failed" } } });
    messages.push(
      { seq: 4, role: "tool", text: "Bash", ts: null, toolCallId: "b",
        args: { command: "sleep 20", run_in_background: true } },
      { seq: 5, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id: "t", event: "started", status: "running" } } },
    );
    try {
      useChatStore.setState({ active, bySession: { "claude/reused-task": { ...EMPTY_SESSION, messages, streaming: true } } });
      renderPanel();
      await act(async () => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:1"]')!.click());
      const buttons = [...drawer().querySelectorAll<HTMLButtonElement>("footer button")];
      if (failed) {
        expect(drawer().textContent).toContain(i18n.t("subagents.status.failed"));
        expect(buttons).toHaveLength(0);
      } else {
        expect(buttons).toHaveLength(2);
        expect(buttons[0].disabled).toBe(true);
        expect(buttons[1].title).toBe(i18n.t("subagents.stopScope"));
        expect(buttons[1].disabled).toBe(false);
        await act(async () => buttons[0].click());
      }
      expect(control).not.toHaveBeenCalled();
      expect(interrupt).not.toHaveBeenCalled();
    } finally {
      control.mockRestore();
      interrupt.mockRestore();
    }
  });

  describe("Claude background log polling", () => {
    function setup() {
      const active = { engine: "claude", sessionId: "logs", workspacePath: "/repo" };
      const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
      const messages: Message[] = [
        { seq: 1, role: "tool", text: "Bash", toolCallId: "call-logs", ts: null, args: { command: "sleep 120" } },
        { seq: 2, role: AGENT_STATUS_ROLE, text: "", ts: null,
          result: { claudeTask: { id: "native-logs", tool_use_id: "call-logs", status: "running" } } },
      ];
      useChatStore.setState({ active, bySession: { [key]: { ...EMPTY_SESSION, messages } } });
      renderPanel();
      const node = container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:1"]')!;
      return { key, messages, node };
    }

    it("renders final TaskOutput over a sample and ignores an outstanding read", async () => {
      vi.useFakeTimers();
      let finish!: (value: { output: string }) => void;
      const control = vi.spyOn(ipc, "controlClaudeTask")
        .mockResolvedValueOnce({ output: "sample" })
        .mockImplementationOnce(() => new Promise((resolve) => { finish = resolve; }));
      try {
        const { key, messages, node } = setup();
        await act(async () => node.click());
        act(() => disclosure(drawer()).click());
        expect(drawer().textContent).toContain("sample");
        await act(async () => vi.advanceTimersByTimeAsync(1000));
        expect(control).toHaveBeenCalledTimes(2);

        const final: Message = { seq: 3, role: "tool", text: "TaskOutput", ts: null,
          args: { task_id: "native-logs" }, result: { status: "completed", stdout: "final line" } };
        await act(async () => useChatStore.setState({
          bySession: { [key]: { ...EMPTY_SESSION, messages: [...messages, final] } },
        }));
        expect(drawer().textContent).toContain("final line");
        expect(drawer().textContent).not.toContain("sample");
        await act(async () => finish({ output: "late poll" }));
        await act(async () => vi.advanceTimersByTimeAsync(3000));
        expect(control).toHaveBeenCalledTimes(2);
        expect(drawer().textContent).toContain("final line");
        expect(drawer().textContent).not.toContain("late poll");
      } finally {
        control.mockRestore();
        vi.useRealTimers();
      }
    });

    it("retains the last useful sample after a terminal status without TaskOutput", async () => {
      vi.useFakeTimers();
      const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({ output: "retained sample" });
      try {
        const { key, messages, node } = setup();
        await act(async () => node.click());
        expect(control).toHaveBeenCalled();
        await act(async () => { await Promise.resolve(); });
        act(() => disclosure(drawer()).click());
        expect(drawer().textContent).toContain("retained sample");
        control.mockResolvedValueOnce({ output: "" });
        await act(async () => vi.advanceTimersByTimeAsync(1000));
        expect(control).toHaveBeenCalledTimes(2);
        expect(drawer().textContent).toContain("retained sample");
        const reads = control.mock.calls.length;
        const settled: Message = { seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
          result: { claudeTask: { id: "native-logs", status: "completed" } } };
        await act(async () => useChatStore.setState({
          bySession: { [key]: { ...EMPTY_SESSION, messages: [...messages, settled] } },
        }));
        expect(drawer().textContent).toContain("retained sample");
        await act(async () => vi.advanceTimersByTimeAsync(5000));
        expect(control).toHaveBeenCalledTimes(reads);
      } finally {
        control.mockRestore();
        vi.useRealTimers();
      }
    });

    it("keeps a sample through unambiguous run enrichment for the same task", async () => {
      const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({ output: "sample before run id" });
      try {
        const { key, messages, node } = setup();
        await act(async () => node.click());
        await act(async () => { await Promise.resolve(); });
        act(() => disclosure(drawer()).click());
        expect(drawer().textContent).toContain("sample before run id");
        const enriched = [
          messages[0],
          { ...messages[1], result: { claudeTask: {
            id: "native-logs", run_id: "run-enriched", tool_use_id: "call-logs", status: "running",
          } } },
        ];
        await act(async () => useChatStore.setState({
          bySession: { [key]: { ...EMPTY_SESSION, messages: enriched } },
        }));
        if (disclosure(drawer()).getAttribute("aria-expanded") === "false") act(() => disclosure(drawer()).click());
        expect(drawer().textContent).toContain("sample before run id");
        expect(control).toHaveBeenLastCalledWith("logs", "native-logs", false, "run-enriched", "call-logs");
      } finally { control.mockRestore(); }
    });

    it("ignores a late read from task A after selecting task B", async () => {
      let finishA!: (value: { output: string }) => void;
      const control = vi.spyOn(ipc, "controlClaudeTask").mockImplementation((_session, taskId) => {
        if (taskId === "task-a") return new Promise((resolve) => { finishA = resolve; });
        return Promise.resolve({ output: "B sample" });
      });
      const active = { engine: "claude", sessionId: "two-live-tasks", workspacePath: "/repo" };
      const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
      const messages: Message[] = [
        { seq: 1, role: "tool", text: "Bash", toolCallId: "call-a", ts: null,
          args: { command: "sleep 10", run_in_background: true } },
        { seq: 2, role: AGENT_STATUS_ROLE, text: "", ts: null,
          result: { claudeTask: { id: "task-a", tool_use_id: "call-a", status: "running" } } },
        { seq: 3, role: "tool", text: "Bash", toolCallId: "call-b", ts: null,
          args: { command: "sleep 20", run_in_background: true } },
        { seq: 4, role: AGENT_STATUS_ROLE, text: "", ts: null,
          result: { claudeTask: { id: "task-b", tool_use_id: "call-b", status: "running" } } },
      ];
      useChatStore.setState({ active, bySession: { [key]: { ...EMPTY_SESSION, messages } } });
      try {
        renderPanel();
        await act(async () => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:1"]')!.click());
        act(() => disclosure(drawer()).click());
        await act(async () => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:3"]')!.click());
        act(() => disclosure(drawer()).click());
        await act(async () => { await Promise.resolve(); });
        expect(drawer().textContent).toContain("B sample");
        await act(async () => finishA({ output: "late A sample" }));
        expect(drawer().textContent).toContain("B sample");
        expect(drawer().textContent).not.toContain("late A sample");
      } finally { control.mockRestore(); }
    });

    it("cancels polling when the inspector unmounts", async () => {
      vi.useFakeTimers();
      const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({ output: "sample before unmount" });
      try {
        const { node } = setup();
        await act(async () => node.click());
        const reads = control.mock.calls.length;
        await act(async () => root.render(<SwimlanePanel workspacePath="/repo" visible={false} />));
        await act(async () => vi.advanceTimersByTimeAsync(5000));
        expect(control).toHaveBeenCalledTimes(reads);
      } finally {
        control.mockRestore();
        vi.useRealTimers();
      }
    });

    it("clears a previous run's sample when a node key is reused", async () => {
      const control = vi.spyOn(ipc, "controlClaudeTask")
        .mockResolvedValueOnce({ output: "old sample" })
        .mockResolvedValue({});
      try {
        const { key, messages, node } = setup();
        await act(async () => node.click());
        act(() => disclosure(drawer()).click());
        expect(drawer().textContent).toContain("old sample");
        const replacement = [
          { ...messages[0], toolCallId: "new-call" },
          { ...messages[1], result: { claudeTask: {
            id: "native-logs", run_id: "new-run", tool_use_id: "new-call", status: "running",
          } } },
        ];
        await act(async () => useChatStore.setState({
          bySession: { [key]: { ...EMPTY_SESSION, messages: replacement } },
        }));
        expect(control).toHaveBeenLastCalledWith("logs", "native-logs", false, "new-run", "new-call");
        if (disclosure(drawer()).getAttribute("aria-expanded") === "false") act(() => disclosure(drawer()).click());
        expect(drawer().textContent).toContain("sleep 120");
        expect(drawer().textContent).not.toContain("old sample");
        const stop = drawer().querySelector<HTMLButtonElement>("footer button")!;
        await act(async () => stop.click());
        expect(control).toHaveBeenLastCalledWith("logs", "native-logs", true, "new-run", "new-call");
      } finally { control.mockRestore(); }
    });

    it.each([true, false])("fetches a truncated output only for the original call (match %s)", async (matches) => {
      const active = { engine: "codex", sessionId: "preview", workspacePath: "/repo" };
      const row: Message = {
        seq: 7, role: "tool", text: "exec_command", ts: null, toolCallId: "dev",
        args: { command: "pnpm dev" },
        result: { aggregatedOutput: "preview only", outputTruncated: true, exitCode: 0 },
      };
      const load = vi.spyOn(ipc, "loadSessionPage").mockResolvedValue({
        messages: [{ ...row, toolCallId: matches ? "dev" : "other", result: { aggregatedOutput: "full log" } }],
        subagentHistory: [], nextBefore: null,
      });
      try {
        useChatStore.setState({ active, bySession: { "codex/preview": { ...EMPTY_SESSION, messages: [row] } } });
        renderPanel();
        expect(load).not.toHaveBeenCalled();
        await act(async () => container.querySelector<HTMLButtonElement>('[data-swimlane-node="bg:7"]')!.click());
        expect(load).toHaveBeenCalledExactlyOnceWith("codex", "preview", 1, 8);
        act(() => disclosure(drawer()).click());
        expect(drawer().textContent).toContain(matches ? "full log" : "preview only");
        expect(drawer().textContent).not.toContain(matches ? "preview only" : "full log");
        if (!matches) expect(drawer().querySelector('[role="status"]')?.textContent).toBeTruthy();
      } finally { load.mockRestore(); }
    });

    it("retries after the first timeout and shows the recovered output", async () => {
      vi.useFakeTimers();
      const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({ output: "recovered log" });
      control.mockImplementationOnce(() => new Promise((_resolve, reject) => {
        setTimeout(() => reject(new Error("task output timed out")), 3000);
      }));
      try {
        const { node } = setup();
        await act(async () => node.click());
        expect(control).toHaveBeenCalledTimes(1);
        await act(async () => vi.advanceTimersByTimeAsync(12_000));
        expect(control.mock.calls.length).toBeGreaterThan(1);
        act(() => disclosure(drawer()).click());
        expect(drawer().textContent).toContain("recovered log");
        expect(drawer().textContent).not.toContain(i18n.t("subagents.liveOutputUnavailable"));
      } finally {
        control.mockRestore();
        vi.useRealTimers();
      }
    });

    it("shows repeated failures and stops polling when the drawer closes or the task ends", async () => {
      vi.useFakeTimers();
      const control = vi.spyOn(ipc, "controlClaudeTask").mockRejectedValue(new Error("task output unavailable"));
      try {
        const { key, messages, node } = setup();
        await act(async () => node.click());
        await act(async () => vi.advanceTimersByTimeAsync(1000));
        expect(drawer().querySelector('[role="status"]')?.textContent).toBe(i18n.t("subagents.liveOutputUnavailable"));

        await act(async () => node.click());
        const closedReads = control.mock.calls.length;
        await act(async () => vi.advanceTimersByTimeAsync(12_000));
        expect(control).toHaveBeenCalledTimes(closedReads);

        await act(async () => node.click());
        expect(control).toHaveBeenCalledTimes(closedReads + 1);
        const settled: Message = { seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
          result: { claudeTask: { id: "native-logs", status: "completed" } } };
        await act(async () => useChatStore.setState({ bySession: { [key]: { ...EMPTY_SESSION, messages: [...messages, settled] } } }));
        await act(async () => vi.advanceTimersByTimeAsync(12_000));
        expect(control).toHaveBeenCalledTimes(closedReads + 1);
        expect(drawer().textContent).not.toContain(i18n.t("subagents.liveOutputUnavailable"));
      } finally {
        control.mockRestore();
        vi.useRealTimers();
      }
    });
  });

  it("shows pinned stop failure and retries without opening the inspector", async () => {
    const active = { engine: "claude", sessionId: "pinned-stop", workspacePath: "/repo" };
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    const control = vi.spyOn(ipc, "controlClaudeTask")
      .mockRejectedValueOnce(new Error("stop rejected"))
      .mockResolvedValueOnce({});
    const messages: Message[] = [
      { seq: 1, role: "tool", text: "Bash", toolCallId: "call-pinned", ts: null,
        args: { command: "sleep 120", run_in_background: true, isDaemon: true } },
      { seq: 2, role: AGENT_STATUS_ROLE, text: "", ts: null,
        result: { claudeTask: { id: "native-pinned", tool_use_id: "call-pinned", status: "running" } } },
    ];
    useChatStore.setState({ active, bySession: { [key]: { ...EMPTY_SESSION, messages } } });
    try {
      renderPanel();
      const bar = container.querySelector<HTMLElement>('[data-testid="swimlane-persistent-bar"]')!;
      expect(container.querySelector('[data-testid="swimlane-node-detail"]')).toBeNull();
      const stop = [...bar.querySelectorAll<HTMLButtonElement>("button")]
        .find((button) => button.textContent?.includes(i18n.t("subagents.stopAction")))!;
      await act(async () => stop.click());
      expect(container.querySelector('[data-testid="swimlane-node-detail"]')).toBeNull();
      expect(bar.textContent).toContain(i18n.t("subagents.stopUnavailable"));
      const retry = bar.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t("subagents.stopRetry")}"]`)!;
      expect(retry.disabled).toBe(false);
      await act(async () => retry.click());
      expect(control.mock.calls.filter(([, , isStop]) => isStop)).toEqual([
        ["pinned-stop", "native-pinned", true, undefined, "call-pinned"],
        ["pinned-stop", "native-pinned", true, undefined, "call-pinned"],
      ]);
      expect(bar.textContent).not.toContain(i18n.t("subagents.stopUnavailable"));
      expect(container.querySelector('[data-testid="swimlane-node-detail"]')).toBeNull();
    } finally { control.mockRestore(); }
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
    const interrupt = vi.fn(async () => true);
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

it("shows a task progress overview for todo-only turns and freezes completed run time", () => {
  const active = { engine: "claude", sessionId: "todo-run", workspacePath: "/repo" };
  const messages: Message[] = [
    { seq: 1, role: "user", text: "Follow the plan", ts: "2026-12-08T01:00:00Z" },
    { seq: 2, role: "tool", text: "TodoWrite", ts: null, todos: { replace: true, items: [
      { id: "a", content: "核对基线", status: "complete" },
      { id: "b", content: "验证界面", status: "pending" },
    ] } },
    { seq: 3, role: "assistant", text: "One item completed", ts: "2026-12-08T01:05:22Z", durationMs: 322000 },
  ];
  useChatStore.setState({ active, bySession: { "claude/todo-run": { ...EMPTY_SESSION, messages } } });
  renderPanel();

  const progress = container.querySelector('[aria-label="任务进度"]');
  expect(progress?.textContent).toContain("1/2");
  expect(progress?.textContent).toContain("核对基线");
  expect(progress?.textContent).toContain("验证界面");
  expect(progress?.textContent).toContain("5:22");
  expect(progress?.querySelector('[role="progressbar"]')?.getAttribute("aria-valuetext")).toBe("已完成 1 / 2 项待办");
  expect(container.querySelector("[data-swimlane-node]")).toBeNull();
});

it("expands the summary tool list and returns focus after opening a grouped operation", () => {
  const active = { engine: "codex", sessionId: "summary-tools", workspacePath: "/repo" };
  const messages: Message[] = [
    { seq: 2, role: "tool", text: "Read", path: "a.ts", result: "content", ts: null },
    { seq: 3, role: "tool", text: "Grep", args: { pattern: "match" }, result: "a.ts", ts: null },
  ];
  useChatStore.setState({ active, bySession: { "codex/summary-tools": { ...EMPTY_SESSION, messages } } });
  renderPanel();

  const summary = container.querySelector('[aria-label="任务进度"]')!;
  const tools = disclosure(summary, "工具调用 2");
  expect(tools.getAttribute("aria-expanded")).toBe("false");
  act(() => tools.click());
  const item = [...summary.querySelectorAll("button")].find((button) => button.textContent?.includes("搜索代码"))!;
  act(() => {
    item.focus();
    item.click();
  });
  expect(useSubagentWorkbenchStore.getState().selectedKey).toBe(laneStepId("codex/summary-tools", "main:3"));
  expect(drawer().querySelector('[data-testid="swimlane-phase-steps"]')?.children).toHaveLength(2);
  act(() => drawer().dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
  expect(useSubagentWorkbenchStore.getState().selectedKey).toBeNull();
  expect(document.activeElement).toBe(item);
});

it("renders a model badge and toggles the long prompt without dropping its text", () => {
  const active = { engine: "claude", sessionId: "long-prompt", workspacePath: "/repo" };
  const prompt = "核对参考图、交互和缩放，保留原有验证。\n".repeat(18) + "最后核对实际渲染。";
  useChatStore.setState({ active, bySession: { "claude/long-prompt": { ...EMPTY_SESSION, messages: [
    { seq: 2, role: "tool", text: "Agent", ts: null, args: { description: "复查交互", prompt, model: " gpt-6.2-sol " } },
  ] } } });
  renderPanel();
  const node = container.querySelector<HTMLButtonElement>('[data-swimlane-node="2"]')!;
  expect(node.querySelector('[title="gpt-6.2-sol"]')?.textContent).toBe("gpt-6.2-sol");
  act(() => node.click());

  const toggle = disclosure(drawer(), "展开");
  const bubble = drawer().querySelector('[aria-label="指令"]');
  const text = bubble?.querySelector("p");
  expect(text?.classList.contains("line-clamp-4")).toBe(true);
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  act(() => toggle.click());
  expect(toggle.textContent).toContain("收起");
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  expect(text?.classList.contains("line-clamp-4")).toBe(false);
  expect(text?.textContent).toBe(prompt);
  expect(drawer().querySelector('footer [title="gpt-6.2-sol"]')).not.toBeNull();
  act(() => toggle.click());
  expect(text?.classList.contains("line-clamp-4")).toBe(true);
});

it("folds neighboring commands and counts only real failures", () => {
  const active = { engine: "claude", sessionId: "tool-activity", workspacePath: "/repo" };
  const messages: Message[] = [{
    seq: 2, role: "tool", text: "Agent", ts: null, args: { description: "复核搜索", prompt: "核对工具状态。" },
    result: { steps: [
      { type: "commentary", text: "先找相关定义。" },
      { title: "搜索定义", tool: "Bash", args: { command: "rg definition src" },
        status: "failed", result: { exitCode: 1, stdout: "" } },
      { title: "运行检查", tool: "exec_command", args: { cmd: "pnpm check", cwd: "/repo" },
        result: { exitCode: 2, stdout: "  <b>partial output</b>\n", stderr: "check failed\n" } },
      "继续核对输出。",
    ] },
  }];
  useChatStore.setState({ active, bySession: { "claude/tool-activity": { ...EMPTY_SESSION, messages } } });
  renderPanel();
  act(() => container.querySelector<HTMLButtonElement>('[data-swimlane-node="2"]')!.click());

  const inspector = drawer();
  const group = disclosure(inspector, "运行命令");
  expect(group.textContent).toContain("1 项失败");
  expect(group.getAttribute("aria-expanded")).toBe("false");
  expect(inspector.querySelector("pre")).toBeNull();
  const stream = inspector.querySelector('[data-testid="swimlane-agent-steps"]');
  expect([...stream!.children].map((row) => row.textContent)).toEqual([
    "先找相关定义。", expect.stringContaining("1 项失败"), "继续核对输出。",
  ]);
  act(() => group.click());
  expect(group.getAttribute("aria-expanded")).toBe("true");
  expect(inspector.textContent).toContain("rg definition src");
  expect(inspector.textContent).toContain('"cwd": "/repo"');
  expect(inspector.querySelector('pre[aria-label="标准输出"]')?.textContent).toBe("  <b>partial output</b>\n");
  expect(inspector.querySelector('pre[aria-label="标准错误"]')?.textContent).toBe("check failed\n");
  expect(inspector.querySelector("pre b")).toBeNull();
  act(() => group.click());
  expect(document.getElementById(group.getAttribute("aria-controls")!)?.getAttribute("aria-hidden")).toBe("true");
});

it("moves the selected node to a single workbench drawer through Full view", async () => {
  const active = { engine: "claude", sessionId: "full-view", workspacePath: "/repo" };
  const other = { ...active, sessionId: "other-tab" };
  const messages: Message[] = [
    { seq: 2, role: "tool", text: "Agent", ts: null, toolCallId: "call-agent",
      args: { description: "细看结果", prompt: "核对当前选中的子智能体。" } },
    { seq: 3, role: AGENT_STATUS_ROLE, text: "", ts: null,
      result: { claudeTask: { id: "agent-in-workbench", tool_use_id: "call-agent", status: "running" } } },
  ];
  useChatStore.setState({ active, openTabs: [active, other], bySession: { "claude/full-view": { ...EMPTY_SESSION, messages } } });
  function Surfaces() {
    const workbenchActive = useSubagentWorkbenchStore((state) => state.active);
    return <><SwimlanePanel workspacePath="/repo" /><SubagentWorkbench visible={workbenchActive} /></>;
  }
  act(() => root.render(<Surfaces />));
  act(() => container.querySelector<HTMLButtonElement>('[data-swimlane-node="2"]')!.click());
  const sideDrawer = drawer();
  const fullView = [...sideDrawer.querySelectorAll("button")].find((button) => button.textContent?.includes("完整视图"))!;
  act(() => fullView.click());

  expect(useSubagentWorkbenchStore.getState()).toMatchObject({
    open: true, active: true, selectedKey: laneStepId("claude/full-view", "2"),
  });
  expect(sideDrawer.isConnected).toBe(false);
  expect(container.querySelectorAll('[data-testid="swimlane-node-detail"]')).toHaveLength(1);
  expect(drawer().classList.contains("h-[40%]")).toBe(true);
  expect(drawer().textContent).toContain("核对当前选中的子智能体。");
  expect(drawer().textContent).not.toContain("完整视图");
  expect(drawer().closest('[data-testid="swimlane-panel"]')).toBeNull();

  // Workbench controls belong to the selected lane, even when another chat is active.
  const control = vi.spyOn(ipc, "controlClaudeTask").mockResolvedValue({});
  try {
    act(() => useChatStore.setState({ active: other }));
    const stop = [...drawer().querySelectorAll<HTMLButtonElement>("footer button")].find((button) => button.textContent?.includes("停止"))!;
    await act(async () => stop.click());
    expect(control).toHaveBeenCalledExactlyOnceWith("full-view", "agent-in-workbench", true, undefined, "call-agent");
  } finally {
    control.mockRestore();
  }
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
