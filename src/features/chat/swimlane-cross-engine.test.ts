import { engineDeps, resetStore, WS } from "./chat-store-test-fixture";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { EngineEventPayload } from "@/lib/events";
import type { Message } from "@/lib/ipc";
import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { buildSubagentLanes } from "../subagents/overview";
import { currentTurnMessages, deriveSessionRunGraph } from "./components/agent-task-steps";
import { useChatStore } from "./store";
import { handleEngineEvents } from "./store/engine-events";
import { sessionKey } from "./store/persistence";
import { EMPTY_SESSION, runRouting } from "./store/stream";

// Wire examples after adapter projection. Only Codex synthesizes thread rows,
// only pi/omp deliver hub jobs, and native task controls belong to Claude.
const engines = [
  { engine: "claude", tool: "Read", agent: "Agent" },
  { engine: "codex", tool: "apply_patch", agent: "spawn_agent" },
  { engine: "opencode", tool: "read", agent: "task" },
  { engine: "pi", tool: "read", agent: "task · Review" },
  { engine: "omp", tool: "read · Inspect", agent: "task · Review" },
  { engine: "kimi", tool: "ReadFile", agent: "AgentSwarm" },
  { engine: "minimax", tool: "read_file" },
  { engine: "qoder", tool: "read", agent: "Task" },
  { engine: "grok", tool: "read_file", agent: "spawn_subagent" },
  { engine: "codebuddy", tool: "Read", agent: "Task" },
  { engine: "dsh", tool: "read_file" },
  { engine: "agy", tool: "read_file" },
];

function observe(engine: string) {
  const tab = { engine, sessionId: "shared-session", workspacePath: WS };
  const key = sessionKey(engine, tab.sessionId, WS);
  useChatStore.setState({ active: tab, openTabs: [tab], bySession: { [key]: EMPTY_SESSION } });
  const session = () => useChatStore.getState().bySession[key];
  const graph = () => {
    const { messages, subagentHistory, streaming, observedTurn } = session();
    return deriveSessionRunGraph(messages, subagentHistory, streaming, engine, observedTurn);
  };
  let seq = 0;
  const send = (kind: EngineEventPayload["kind"], data: unknown, runId = "one") => {
    handleEngineEvents([{ engine, sessionId: tab.sessionId, runId, seq: ++seq, kind, data }], engineDeps());
  };
  return { tab, key, session, graph, send };
}

const row = (text: string, args?: unknown, result?: unknown): Message => ({
  role: "tool", text, seq: 1, ts: null, args, result, toolCallId: "call",
});

beforeEach(resetStore);
afterEach(() => {
  resetStore();
  vi.restoreAllMocks();
});

describe.each(engines)("$engine swimlane", ({ engine, tool, agent }) => {
  const hub = engine === "pi" || engine === "omp";
  const thread = engine === "codex";

  it("routes text, tools and receipts, settles once and ignores late frames", () => {
    const { send, key, session, graph } = observe(engine);
    send("launch", { model: "fixture" });
    expect(runRouting.get("one")).toBe(key);
    expect(session().streaming).toBe(true);
    expect(graph().mode).toBe("idle");
    send("delta", "开始😀");
    const call = { role: "tool", text: tool, ...(engine === "agy" ? {} : { toolCallId: "call" }) };
    send("message", { ...call, args: { path: "code.ts" } });
    expect(graph().activeItem?.kind).toBe("main");
    send("message", { ...call, patch: true, result: engine === "dsh" ? { text: "read", isError: false } : "read" });
    expect(graph().mainSteps).toMatchObject([{ state: "complete", result: "read" }]);
    send("delta", "完成");
    send("done", {});
    send("done", {});
    send("delta", "late");
    expect(session().messages.filter(m => m.role === "assistant").map(m => m.text)).toEqual(["开始😀", "完成"]);
    expect(session().streaming).toBe(false);
    expect(runRouting.has("one")).toBe(false);
    expect(graph()).toMatchObject({ activeItem: null, activeCount: 0, completedCount: 1 });
  });

  it("isolates observed turns without optimistic user rows, even after a failed run", () => {
    const { send, graph, session } = observe(engine);
    send("message", { role: "tool", text: tool, toolCallId: "old", result: { isError: true } });
    send("error", "failed");
    expect(session().error).toBeTruthy();
    expect(session().streaming).toBe(false);
    send("launch", {}, "two");
    expect(graph().mainSteps).toEqual([]);
    send("delta", "retry", "two");
    send("message", { role: "tool", text: tool, toolCallId: "new" }, "two");
    send("done", {}, "one");
    expect(session().error).toBeNull();
    expect(session().streaming).toBe(true);
    expect(currentTurnMessages(session().messages).map(m => m.text)).toEqual(["retry", tool]);
    expect(graph().mainSteps).toMatchObject([{ state: "active" }]);
    send("done", {}, "two");
    expect(graph().activeItem).toBeNull();
  });

  it("distinguishes an empty receipt, explicit cancellation and an unacknowledged error", () => {
    const { send, graph } = observe(engine);
    const call = { role: "tool", text: tool };
    for (const toolCallId of ["empty", "cancelled", "open"]) {
      send("message", { ...call, toolCallId });
    }
    send("message", { ...call, toolCallId: "cancelled", patch: true, result: { status: "cancelled" } });
    send("message", { ...call, toolCallId: "empty", patch: true, result: null });
    expect(graph().mainSteps.map(step => step.state)).toEqual(["complete", "stopped", "active"]);
    send("error", "turn failed");
    expect(graph().mainSteps.map(step => step.state)).toEqual(["complete", "stopped", "stopped"]);
    expect(graph().completedCount).toBe(1);
  });

  it("stops on user interrupt and rejects an obsolete tool receipt", async () => {
    const { send, graph, session, tab } = observe(engine);
    send("message", { role: "tool", text: tool, toolCallId: "call" });
    await useChatStore.getState().interrupt(tab);
    send("message", { role: "tool", text: tool, toolCallId: "call", patch: true, result: "late" });
    send("done", {});
    expect(session()).toMatchObject({ streaming: false, interrupted: true });
    expect(session().messages[0].result).toBeUndefined();
    expect(graph().activeCount).toBe(0);
    expect(graph().completedCount).toBe(0);
  });

  it("only accepts native approval cards on the engines with that contract", () => {
    const { send, session, graph } = observe(engine);
    send("question", { requestId: "q", permission: {
      toolName: thread ? "commandExecution" : "Bash", input: { command: "pnpm test" },
    } });
    const approvals = () => session().messages.filter(m => m.question?.status === "pending");
    expect(approvals()).toHaveLength(thread || engine === "claude" ? 1 : 0);
    send("question_settled", { requestId: "q" });
    send("done", {});
    expect(approvals()).toHaveLength(0);
    expect(graph().activeItem).toBeNull();
  });

  it("does not turn arbitrary ids, task lists or paths into workers", () => {
    const rows = [
      row("lookup", { ids: ["entry"] }),
      { ...row("todo", { tasks: [{ id: "item" }] }), seq: 2 },
      { ...row("read .github/workflows/build.yml"), seq: 3 },
    ];
    const graph = deriveSessionRunGraph(rows, [], false, engine);
    expect(graph.subagents).toEqual([]);
    expect(graph.mainSteps.some(step => step.kind === "dispatch")).toBe(false);
    expect(graph.activeItem).toBeNull();
  });

  it("only binds native tasks to Claude and only accepts hub waits on pi-family engines", () => {
    const native = { ...row(""), seq: 2, role: AGENT_STATUS_ROLE,
      result: { claudeTask: { id: "native", tool_use_id: "call", run_id: "scope", status: "running" } } };
    const command = row("Bash", { command: "pnpm dev" }, { exitCode: 0 });
    const graph = deriveSessionRunGraph([command, native], [], false, engine);
    const [task] = graph.backgroundTasks;
    expect(task.nativeTaskId).toBe(engine === "claude" ? "native" : undefined);
    expect(graph.persistentTasks).toHaveLength(engine === "claude" ? 1 : 0);
    const wait = row("hub · Wait", { op: "wait", ids: ["worker", "bg_1"] });
    expect(deriveSessionRunGraph([wait], [], true, engine).subagents).toHaveLength(hub ? 1 : 0);
  });

  if (agent) {
    it("keeps a single lane through progress and preserves the worker's terminal state on replay", () => {
      const { send, graph, session, tab, key } = observe(engine);
      const id = thread ? "thread" : "worker";
      const call = { role: "tool", text: agent, toolCallId: thread ? "subagent-thread" : "call" };
      const args = hub || thread ? { tasks: [{ id, task: "review" }] } : { prompt: "review" };
      send("message", { ...call, args });
      expect(graph().subagents).toMatchObject([{ state: "active" }]);
      const progress = (status: string) => ({ details: { progress: [{ id, index: 0, status }] } });
      if (hub || thread) send("message", { ...call, patch: true, result: progress("running") });
      send("delta", "still working");
      send("message", { role: "tool", text: "read", toolCallId: "other", result: "ok" });
      expect(graph().subagents).toMatchObject([{ state: "active" }]);
      send("message", { ...call, patch: true, result: hub || thread
        ? progress("errored") : { isError: true, text: "worker failed" } });
      send("done", {});
      const [lane] = buildSubagentLanes([tab], { [key]: session() });
      expect(lane.graph).toBe(graph());
      expect(lane.steps).toMatchObject([{ state: "failed" }]);
      expect(lane.graph.completedCount).toBe(0);
      expect(lane.graph.activeCount).toBe(0);
      const replay = deriveSessionRunGraph(JSON.parse(JSON.stringify(session().messages)), [], false, engine);
      expect(replay.subagents).toMatchObject([{ state: "failed" }]);
      if (!hub && !thread) expect(replay.subagents[0].result).toBe("worker failed");
    });
  } else {
    it("leaves plain tool-only sessions out of the subagent workbench", () => {
      const { send, tab, key, session } = observe(engine);
      send("message", { role: "tool", text: tool, args: { path: "file.ts" } });
      send("done", {});
      expect(buildSubagentLanes([tab], { [key]: session() })).toEqual([]);
    });
  }
});

it.each(["pi", "omp"])("%s still accepts async job delivery after done, without restarting the turn", engine => {
  const { send, graph, session } = observe(engine);
  send("message", { role: "tool", text: "task · Review", args: { tasks: [{ name: "worker" }] },
    result: { details: { progress: [{ index: 0, id: "worker-2", status: "running" }] } } });
  send("done", {});
  expect(graph().activeCount).toBe(1);
  send("message", { role: AGENT_STATUS_ROLE, result: {
    details: { jobs: [{ agentId: "worker-2", jobId: "bg_1", status: "completed", text: "done" }] },
  } });
  expect(session().streaming).toBe(false);
  expect(graph().subagents).toMatchObject([{ state: "complete", result: "done" }]);
  expect(graph().activeCount).toBe(0);
});

it("does not resurrect an unconfirmed background launch in a later turn", () => {
  const launch = row("Bash", { command: "pnpm test", run_in_background: true }, "Command running in background");
  const next = { role: "user", seq: 2, text: "next", ts: null };
  const graph = deriveSessionRunGraph([next], [launch], true, "claude");
  expect(graph.backgroundTasks).toMatchObject([{ state: "pending" }]);
  expect(graph.activeCount).toBe(0);
});

it("keeps a Codex thread independent of unrelated job-shaped tool output", () => {
  const spawn = row("spawn_agent", { tasks: [{ id: "t" }] }, {
    details: { progress: [{ id: "t", index: 0, status: "running" }] },
  });
  const other = { ...row("lookup", {}, { details: { jobs: [{ id: "t", status: "failed" }] } }),
    seq: 2, toolCallId: "lookup" };
  expect(deriveSessionRunGraph([spawn, other], [], true, "codex").subagents).toMatchObject([{ state: "active" }]);
});

it.each(["pi", "omp", "kimi", "grok", "qoder", "minimax"])("%s reads text content blocks from worker receipts", engine => {
  const receipt = { content: [
    { type: "text", text: "first" },
    { type: "content", content: { type: "text", text: "second" } },
  ] };
  const task = row("Task", { prompt: "review" }, receipt);
  expect(deriveSessionRunGraph([task], [], false, engine).subagents).toMatchObject([{
    result: "first\nsecond", state: "complete",
  }]);
});
