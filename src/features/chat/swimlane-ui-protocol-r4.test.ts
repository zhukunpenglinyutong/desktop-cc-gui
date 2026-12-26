import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { createStore } from "zustand/vanilla";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { AGENT_STATUS_ROLE, type Message, type SessionPage } from "@/lib/ipc";
import {
  deriveAgentTaskSteps,
  deriveMainFlowSteps,
  deriveSessionRunGraph,
  type BackgroundTaskItem,
  type SessionRunGraph,
} from "@/features/chat/components/agent-task-steps";
import { claudeTaskReports } from "@/features/chat/components/agent-task-steps/subagent-protocol";
import type { LoadHistoryPage } from "@/features/chat/store/context";
import { createSessionActions } from "@/features/chat/store/sessions";
import { appendToolMessages, EMPTY_SESSION } from "@/features/chat/store/stream";
import { createTabActions } from "@/features/chat/store/tabs";
import type { ChatStore } from "@/features/chat/store/types";
import { SwimlaneCanvas } from "@/features/subagents/components/SwimlaneCanvas";
import type { SwimlaneTaskStop } from "@/features/subagents/components/SwimlaneTaskStop";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function tool(seq: number, text: string, args?: unknown, result?: unknown, ts: string | null = null): Message {
  return { seq, role: "tool", text, ts, args, result } as Message;
}

function claudeTask(seq: number, task: Record<string, unknown>): Message {
  return {
    seq, role: AGENT_STATUS_ROLE, text: "", ts: new Date(seq * 1000).toISOString(),
    result: { claudeTask: task },
  };
}

function taskStop(seq: number, args: Record<string, unknown>, result: unknown = { subtype: "success" }): Message {
  return {
    seq, role: "tool", text: "TaskStop", ts: new Date(seq * 1000).toISOString(), args, result,
  } as Message;
}

describe("Item 4: streaming Codex partial logs stay active", () => {
  it("keeps a streaming foreground command active on its first partial log chunk", () => {
    const rows = [tool(1, "exec_command", { command: "pnpm test" }, {
      aggregatedOutput: "Tests were running", status: "running", partialResult: true,
    })];

    const streaming = deriveSessionRunGraph(rows, [], true, "codex");
    expect(streaming.mainSteps[0]).toMatchObject({ state: "active", result: "Tests were running" });
    expect(streaming.activeCount).toBe(1);
    expect(streaming.completedCount).toBe(0);

    // Once the turn is no longer streaming, a leftover partial with no exit
    // code is the interrupted-command receipt and still settles as stopped.
    const settled = deriveSessionRunGraph(rows, [], false, "codex");
    expect(settled.mainSteps[0]).toMatchObject({ state: "stopped", result: "Tests were running" });
  });

  it("gives explicit stop, exit code, and failure priority over a partial result", () => {
    const [stopped] = deriveMainFlowSteps([tool(1, "exec_command", { command: "pnpm test" }, {
      aggregatedOutput: "Tests were running", status: "stopped", partialResult: true,
    })], true);
    expect(stopped.state).toBe("stopped");

    const [exited] = deriveMainFlowSteps([tool(1, "exec_command", { command: "pnpm test" }, {
      aggregatedOutput: "all passed", status: "running", exitCode: 0, partialResult: true,
    })], true);
    expect(exited.state).toBe("complete");

    const [failed] = deriveMainFlowSteps([tool(1, "exec_command", { command: "pnpm test" }, {
      aggregatedOutput: "boom", status: "running", exitCode: 2, partialResult: true,
    })], true);
    expect(failed.state).toBe("failed");
  });

  it("keeps a streaming persistent service active in the pinned list on partial output", () => {
    const rows = [tool(1, "exec_command", { command: "pnpm dev" }, {
      aggregatedOutput: "ready", status: "running", partialResult: true,
    })];

    const streaming = deriveSessionRunGraph(rows, [], true, "codex");
    expect(streaming.backgroundTasks[0]).toMatchObject({ state: "active", output: "ready", isPersistent: true });
    expect(streaming.persistentTasks).toHaveLength(1);

    const settled = deriveSessionRunGraph(rows, [], false, "codex");
    expect(settled.backgroundTasks[0]).toMatchObject({ state: "stopped", output: "ready", isPersistent: true });
    expect(settled.persistentTasks).toEqual([]);
  });

  it("does not revive a previous turn's partial service when a new turn streams", () => {
    const graph = deriveSessionRunGraph([
      tool(1, "exec_command", { command: "pnpm dev" }, {
        aggregatedOutput: "partial", status: "running", partialResult: true,
      }),
      { seq: 2, role: "user", text: "next turn", ts: null },
    ], [], true, "codex");
    expect(graph.backgroundTasks).toMatchObject([{ state: "stopped", output: "partial" }]);
    expect(graph.persistentTasks).toEqual([]);
  });
});

describe("Item 5: pinned persistent stop passes native run identity", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  function persistentTask(overrides: Partial<BackgroundTaskItem> = {}): BackgroundTaskItem {
    return {
      key: "bg:1",
      taskId: "task1",
      nativeTaskId: "task1",
      nativeTaskRunId: "runB",
      toolCallId: "call-b",
      nativeTaskRunAmbiguous: false,
      operation: "runCommand",
      taskType: "Bash",
      state: "active",
      isPersistent: true,
      seq: 1,
      ...overrides,
    };
  }

  function graphWithPersistent(task: BackgroundTaskItem): SessionRunGraph {
    return {
      mode: "single",
      mainSteps: [],
      phases: [],
      subagents: [],
      backgroundTasks: [task],
      persistentTasks: [task],
      activeCount: 1,
      completedCount: 0,
      activeItem: null,
    };
  }

  function renderPinned(task: BackgroundTaskItem) {
    const request = vi.fn(async (
      _key: string,
      _nativeTaskId?: string,
      _nativeTaskRunId?: string,
      _wholeSession?: boolean,
      _nativeTaskRunAmbiguous?: boolean,
      _toolCallId?: string,
    ) => {});
    const stop: SwimlaneTaskStop = { state: undefined, pending: false, request };
    act(() => {
      root.render(createElement(SwimlaneCanvas, {
        graph: graphWithPersistent(task),
        selected: null,
        onSelectKey: () => {},
        stop,
        viewState: {},
        compact: true,
      }));
    });
    return { request };
  }

  function pinnedStopButton(): HTMLButtonElement {
    const bar = container.querySelector('[data-testid="swimlane-persistent-bar"]');
    if (!bar) throw new Error("Pinned persistent bar missing");
    const button = [...bar.querySelectorAll<HTMLButtonElement>("button")].find((item) =>
      item.textContent?.includes(i18n.t("subagents.stopAction")));
    if (!button) throw new Error("Pinned stop button missing");
    return button;
  }

  it("passes the native task run id and ambiguity flag exactly like the inspector", async () => {
    const { request } = renderPinned(persistentTask());
    await act(async () => pinnedStopButton().click());
    expect(request).toHaveBeenCalledExactlyOnceWith("bg:1", "task1", "runB", false, false, "call-b");
  });

  it("disables the pinned stop when the native run ownership is ambiguous", async () => {
    const { request } = renderPinned(persistentTask({ nativeTaskRunAmbiguous: true }));
    expect(pinnedStopButton().disabled).toBe(true);
    await act(async () => pinnedStopButton().click());
    expect(request).not.toHaveBeenCalled();
  });
});

describe("Item 6: OMP same-name same-args retry dispatch matching", () => {
  const KEY = "omp/session-r4";
  const TAB = { engine: "omp", sessionId: "session-r4", workspacePath: "/tmp/workspace" };

  function ompDispatch(seq: number, task: string, ts: string | null): Message {
    return tool(seq, "task", { tasks: [{ name: "Worker", task }] }, undefined, ts);
  }

  function ompStatus(seq: number, status: string, ts: string | null = null): Message {
    return {
      seq, role: AGENT_STATUS_ROLE, text: "", ts,
      result: { details: { jobs: [{ id: "Worker", status }] } },
    };
  }

  function page(messages: Message[], subagentHistory: Message[] = []): SessionPage {
    return { messages, subagentHistory, nextBefore: null };
  }

  function setupOmp(messages: Message[], subagentHistory: Message[] = []) {
    const store = createStore<ChatStore>(() => ({
      archivedSessionKeys: {},
      pendingPlanReviewsByKey: {},
      bySession: { [KEY]: { ...EMPTY_SESSION, messages, subagentHistory, nextBefore: 77 } },
      openTabs: [TAB], active: TAB, activeEngine: "omp", sessions: [], unseen: {}, providers: {}, models: {},
      restoredSessionKeys: { [KEY]: true }, streamingByKey: {}, retryingByKey: {},
    }) as unknown as ChatStore);
    const loadHistoryPage = vi.fn<LoadHistoryPage>(async () => page([]));
    const tabs = createTabActions({ set: store.setState, get: store.getState });
    store.subscribe(tabs.onClosedTabChange);
    const actions = createSessionActions({
      set: store.setState,
      get: store.getState,
      loadHistoryPage,
      eventTeardowns: [],
      activateTab: tabs.activateTab,
      removeTab: tabs.removeTab,
      forgetClosedTab: tabs.forgetClosedTab,
      drainQueue: vi.fn(),
      markUnseenIfBackground: vi.fn(),
      turnSettled: vi.fn(),
    });
    store.setState(actions);
    return { store, actions, loadHistoryPage };
  }

  function stepStates(store: ReturnType<typeof setupOmp>["store"]) {
    const session = store.getState().bySession[KEY];
    return deriveAgentTaskSteps([...session.subagentHistory, ...session.messages], false, "omp")
      .map((step) => step.state);
  }

  const first = ompDispatch(1, "same task", "2026-12-16T00:09:00Z");
  const failed = ompStatus(2, "failed", "2026-12-16T00:09:00Z");
  const retry = ompDispatch(4, "same task", "2026-12-16T00:10:00Z");
  const live = [
    first,
    failed,
    { seq: 3, role: "user", text: "retry", ts: null } as Message,
    retry,
  ];

  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
  });

  it.each([
    ["only the late receipt", [ompStatus(5, "completed", "2026-12-16T00:09:30Z")]],
    ["the stale dispatch record and late receipt", [
      ompDispatch(1, "same task", "2026-12-16T00:09:00Z"),
      ompStatus(5, "completed", "2026-12-16T00:09:30Z"),
    ]],
  ])("does not settle the retry from a stale completion receipt when the page has %s", async (_name, rows) => {
    const { store, actions, loadHistoryPage } = setupOmp(live);
    loadHistoryPage.mockResolvedValueOnce(page(rows));

    await actions.refreshSubagentStatus(KEY);

    // The stale delivery is still folded into the transcript, but it must stay
    // attributed to the archived failed run instead of the identical retry.
    expect(store.getState().bySession[KEY].messages.some((row) => row.ts === "2026-12-16T00:09:30Z")).toBe(true);
    expect(stepStates(store)).toEqual(["failed", "active"]);
  });

  it("settles the retry from its own completion receipt after the retry dispatch", async () => {
    const { store, actions, loadHistoryPage } = setupOmp(live);
    loadHistoryPage.mockResolvedValueOnce(page([ompStatus(5, "completed", "2026-12-16T00:10:30Z")]));

    await actions.refreshSubagentStatus(KEY);

    expect(stepStates(store)).toEqual(["failed", "complete"]);
  });

  it("keeps a legitimate retry completion when the engine clock lags the live clock", async () => {
    const oldCompletion = ompStatus(2, "completed", "2026-10-28T00:01:00Z");
    const oldDispatch = ompDispatch(1, "same task", "2026-10-28T00:00:00Z");
    const liveSkew = [
      { seq: 10, role: "user", text: "retry", ts: "2026-10-28T00:09:59Z" } as Message,
      ompDispatch(11, "same task", "2026-10-28T00:10:00Z"),
    ];
    const { store, actions, loadHistoryPage } = setupOmp(liveSkew, [oldDispatch, oldCompletion]);
    loadHistoryPage.mockResolvedValueOnce(page([
      ompDispatch(4, "same task", "2026-10-28T00:05:00Z"),
      ompStatus(5, "completed", "2026-10-28T00:05:30Z"),
    ], [oldDispatch, oldCompletion]));

    await actions.refreshSubagentStatus(KEY);

    expect(stepStates(store)).toEqual(["complete", "complete"]);
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("Item 8: successful TaskStop reaches run-id'd Claude reports", () => {
  it("stops the only run-id'd Agent report on a TaskStop receipt", () => {
    const rows = [
      { ...tool(1, "Agent", { description: "work", prompt: "do it" }), toolCallId: "call-a" },
      claudeTask(2, { id: "task1", run_id: "runA", tool_use_id: "call-a", status: "running" }),
      taskStop(3, { task_id: "task1" }),
    ];

    const reports = claudeTaskReports(rows);
    expect(reports.byId.get("task1\u0000runA")).toMatchObject({ state: "stopped" });

    const graph = deriveSessionRunGraph(rows, [], false, "claude");
    expect(graph.subagents[0]).toMatchObject({
      nativeTaskId: "task1",
      nativeTaskRunId: "runA",
      state: "stopped",
    });
  });

  it("leaves multiple active runs untouched when a reused task id is ambiguous", () => {
    const rows = [
      claudeTask(1, { id: "task1", run_id: "runA", status: "running" }),
      claudeTask(2, { id: "task1", run_id: "runB", status: "running" }),
      taskStop(3, { task_id: "task1" }),
    ];

    const reports = claudeTaskReports(rows);
    expect(reports.byId.get("task1\u0000runA")?.state).toBe("active");
    expect(reports.byId.get("task1\u0000runB")?.state).toBe("active");
  });

  function reusedAgentRuns() {
    return [
      { ...tool(1, "Agent", { description: "first", prompt: "a" }), toolCallId: "call-a" },
      { ...tool(2, "Agent", { description: "second", prompt: "b" }), toolCallId: "call-b" },
      claudeTask(3, { id: "task1", run_id: "runA", tool_use_id: "call-a", status: "completed" }),
      claudeTask(4, { id: "task1", run_id: "runB", tool_use_id: "call-b", event: "started", status: "running" }),
    ];
  }

  it("keeps B active when the receipt has no dispatch binding after Agent id reuse", () => {
    const rows = [...reusedAgentRuns(), taskStop(5, { task_id: "task1" })];
    expect(deriveSessionRunGraph(rows, [], false, "claude").subagents.map((step) => step.state))
      .toEqual(["complete", "active"]);
  });

  it("stops B using the target captured when the live TaskStop was dispatched", () => {
    const key = "claude/reused";
    const store = createStore<ChatStore>(() => ({
      bySession: { [key]: { ...EMPTY_SESSION, messages: reusedAgentRuns() } },
    }) as unknown as ChatStore);
    appendToolMessages(store.setState, key, [
      { text: "TaskStop", toolCallId: "stop-b", args: { task_id: "task1" } },
    ], null);
    const target = store.getState().bySession[key].messages.at(-1)?.claudeStopTarget;
    expect(target).toMatchObject({ taskId: "task1", runId: "runB", toolCallId: "call-b", generation: expect.any(Number) });
    appendToolMessages(store.setState, key, [
      { text: "TaskStop", toolCallId: "stop-b", patch: true, result: { subtype: "success" } },
    ], null);
    const rows = store.getState().bySession[key].messages;
    expect(rows.at(-1)?.claudeStopTarget).toEqual(target);

    const reports = claudeTaskReports(rows);
    expect(reports.byId.get("task1\u0000runA")?.state).toBe("complete");
    expect(reports.byId.get("task1\u0000runB")?.state).toBe("stopped");

    const graph = deriveSessionRunGraph(rows, [], false, "claude");
    expect(graph.subagents.map((step) => step.state)).toEqual(["complete", "stopped"]);
  });

  it("respects an explicit run id so a sibling run keeps running", () => {
    const rows = [
      claudeTask(1, { id: "task1", run_id: "runA", status: "running" }),
      claudeTask(2, { id: "task1", run_id: "runB", status: "running" }),
      taskStop(3, { task_id: "task1", run_id: "runA" }),
    ];

    const reports = claudeTaskReports(rows);
    expect(reports.byId.get("task1\u0000runA")?.state).toBe("stopped");
    expect(reports.byId.get("task1\u0000runB")?.state).toBe("active");
  });

  it("does not let a TaskStop receipt settle a later run reusing the task id", () => {
    const rows = [
      claudeTask(1, { id: "task1", run_id: "runA", status: "running" }),
      taskStop(2, { task_id: "task1" }),
      claudeTask(3, { id: "task1", run_id: "runB", status: "running" }),
    ];

    const reports = claudeTaskReports(rows);
    expect(reports.byId.get("task1\u0000runA")?.state).toBe("stopped");
    expect(reports.byId.get("task1\u0000runB")?.state).toBe("active");
  });
});
