import type { TFunction } from "i18next";
import type {
  AgentTaskStep,
  BackgroundTaskItem,
  PhaseGroup,
  SessionRunGraph,
} from "@/features/chat/components/agent-task-steps";

export interface SwimlaneViewState {
  filter?: "all" | "running";
  scrollTop?: number;
  detailScrollTop?: number;
  detailKey?: string;
}

export interface SwimlaneNode {
  key: string;
  title: string;
  state: PhaseGroup["state"] | "pending";
  startedAtMs?: number;
  endedAtMs?: number;
}

export type SwimlaneSelection = SwimlaneNode & (
  | { lane: "main"; phase: PhaseGroup }
  | { lane: "subagent"; agent: AgentTaskStep }
  | { lane: "background"; task: BackgroundTaskItem }
);

export function phaseTitle(phase: PhaseGroup, t: TFunction): string {
  if (phase.kind === "edit" && phase.steps.length > 1) {
    return t("subagents.phaseEdits", { count: phase.steps.length });
  }
  return phase.title ?? t(`subagents.mainStep.${phase.label}`);
}

export function selectSwimlaneNode(
  graph: SessionRunGraph,
  selectedKey: string | null,
  t: TFunction,
): SwimlaneSelection | null {
  if (!selectedKey) return null;
  const phase = graph.phases.find((item) => item.key === selectedKey || item.steps.some((step) => step.key === selectedKey));
  if (phase) return { ...phase, title: phaseTitle(phase, t), lane: "main", phase };

  const agent = graph.subagents.find((item) => item.key === selectedKey);
  if (agent) return { ...agent, title: agent.label, lane: "subagent", agent };

  const task = graph.backgroundTasks.find((item) => item.key === selectedKey);
  if (task) return { ...task, title: task.label ?? t(`subagents.mainStep.${task.operation}`), lane: "background", task };

  return null;
}
