import type { Message } from "@/lib/ipc";
import { deriveBackgroundTasks } from "./background-tasks";
import { awaitingObservedOutput, joinedRunHistory, runRowsOf } from "./history";
import { deriveMainFlowSteps } from "./main-flow";
import { shortTaskTitle } from "./shell-commands";
import { claudeTaskReports, nativeTaskBinding } from "./subagent-protocol";
import { deriveAgentTaskSteps } from "./subagent-steps";
import type { MainFlowStep, PhaseGroup, SessionRunGraph, SessionRunMode } from "./types";

function phaseStatus(steps: readonly MainFlowStep[]): Pick<PhaseGroup, "state" | "startedAtMs" | "endedAtMs"> {
  let startedAtMs: number | undefined;
  let endedAtMs: number | undefined;
  let active = false;
  let failed = false;
  let paused = false;
  let stopped = false;
  for (const step of steps) {
    startedAtMs ??= step.startedAtMs;
    if (step.endedAtMs !== undefined) endedAtMs = Math.max(endedAtMs ?? step.endedAtMs, step.endedAtMs);
    active ||= step.state === "active";
    failed ||= step.state === "failed";
    paused ||= step.state === "paused";
    stopped ||= step.state === "stopped";
  }
  return {
    state: active ? "active" : failed ? "failed" : paused ? "paused" : stopped ? "stopped" : "complete",
    startedAtMs,
    endedAtMs: active ? undefined : endedAtMs,
  };
}

export function groupMainPhases(steps: readonly MainFlowStep[]): PhaseGroup[] {
  const groups: Omit<PhaseGroup, "state" | "startedAtMs" | "endedAtMs">[] = [];
  for (const step of steps) {
    const previous = groups.at(-1);
    if (previous?.kind === step.kind && (step.kind === "read" || step.kind === "edit" || step.kind === "dispatch")) {
      previous.steps.push(step);
      if (step.kind === "read") previous.label = "researchCode";
      continue;
    }
    groups.push({
      key: step.key, kind: step.kind, label: step.label, title: step.title, steps: [step],
    });
  }
  if (groups.length > 6) {
    // Keep the most recent five phases individually addressable.
    const earlier = groups.splice(0, groups.length - 5);
    groups.unshift({
      key: earlier[0].key, kind: "mixed", label: "moreActions",
      steps: earlier.flatMap((phase) => phase.steps),
    });
  }
  return groups.map((group) => ({ ...group, ...phaseStatus(group.steps) }));
}

const graphs = new WeakMap<Message[], WeakMap<Message[], Map<string, SessionRunGraph>>>();

/**
 * Build a unified execution graph for the active session covering:
 * - Single-model runs (tool steps + optional background tasks)
 * - Multi-agent concurrent runs (main steps + subagents + optional background tasks)
 */
export function deriveSessionRunGraph(
  messages: Message[],
  subagentHistory: Message[],
  streaming: boolean,
  engine: string,
  observedTurn?: number,
): SessionRunGraph {
  let byHistory = graphs.get(messages);
  if (!byHistory) graphs.set(messages, byHistory = new WeakMap());
  let byRun = byHistory.get(subagentHistory);
  if (!byRun) byHistory.set(subagentHistory, byRun = new Map());
  const starting = streaming && awaitingObservedOutput(messages, observedTurn);
  const runKey = engine + (starting ? ":starting" : streaming ? ":streaming" : ":settled");
  const cached = byRun.get(runKey);
  if (cached) return cached;

  const allHistory = joinedRunHistory(messages, subagentHistory);
  let subagents = deriveAgentTaskSteps(allHistory, streaming && !starting, engine);
  if (engine === "claude" && subagents.length) {
    const reports = claudeTaskReports(allHistory);
    const calls = new Map(runRowsOf(allHistory).tools.map(({ row }) => [row.seq, row.toolCallId]));
    subagents = subagents.map((agent) => {
      const call = agent.sourceSeq === undefined ? undefined : calls.get(agent.sourceSeq);
      if (!call) return agent;
      const report = reports.byToolCall.get(call);
      const binding = nativeTaskBinding(reports, call);
      if (!report) return { ...agent, ...binding };
      return {
        ...agent,
        ...binding,
        model: report.model ?? agent.model,
        state: report.state,
        activity: agent.activity ?? report.activity,
        result: report.output ?? (report.state === "failed" ? report.summary ?? agent.result
          : agent.result ?? (report.state === "complete" ? report.summary : undefined)),
        endedAtMs: report.state === "active" ? undefined : report.endedAtMs ?? agent.endedAtMs,
      };
    });
  }
  const backgroundTasks = deriveBackgroundTasks(allHistory, streaming && !starting, engine);
  const mainSteps = starting ? [] : deriveMainFlowSteps(messages, streaming, new Set(backgroundTasks.map((task) => task.seq)), engine);
  const phases = groupMainPhases(mainSteps);
  const persistentTasks = backgroundTasks.filter((task) => task.isPersistent && task.state === "active");

  const activeSubagents = subagents.filter((s) => s.state === "active");
  const activeBg = backgroundTasks.filter((b) => b.state === "active" && !b.isPersistent);
  const activeMain = mainSteps.filter((m) => m.state === "active");

  const doneSubagents = subagents.filter((s) => s.state === "complete").length;
  const doneBg = backgroundTasks.filter((b) => b.state === "complete").length;
  const doneMain = mainSteps.filter((m) => m.state === "complete").length;

  const mode: SessionRunMode = subagents.length > 0
    ? "multi-agent"
    : backgroundTasks.length > 0 || mainSteps.length > 0
      ? "single"
      : "idle";

  const running: NonNullable<SessionRunGraph["activeItem"]>[] = [
    ...activeMain.map((step) => ({ kind: "main" as const, key: step.key, label: step.label, title: step.title, startedAtMs: step.startedAtMs })),
    ...activeSubagents.map((step) => ({ kind: "subagent" as const, key: step.key, label: shortTaskTitle(step.label), startedAtMs: step.startedAtMs })),
    ...activeBg.map((task) => ({ kind: "background" as const, key: task.key, label: task.label, operation: task.operation, startedAtMs: task.startedAtMs })),
  ];
  const activeItem = running.reduce<SessionRunGraph["activeItem"]>((oldest, item) =>
    !oldest || (item.startedAtMs ?? Infinity) < (oldest.startedAtMs ?? Infinity) ? item : oldest, null);

  const graph: SessionRunGraph = {
    mode,
    mainSteps,
    phases,
    subagents,
    backgroundTasks,
    persistentTasks,
    activeCount: activeSubagents.length + activeBg.length + (activeSubagents.length === 0 && activeBg.length === 0 ? activeMain.length : 0),
    completedCount: subagents.length > 0 || backgroundTasks.length > 0 ? doneSubagents + doneBg : doneMain,
    activeItem,
  };
  byRun.set(runKey, graph);
  return graph;
}
