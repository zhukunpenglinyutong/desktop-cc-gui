import type { ActiveSession } from "@/features/chat/store/persistence";
import { sessionKey } from "@/features/chat/store/persistence";
import type { SessionState } from "@/features/chat/store/stream";
import {
  deriveSessionRunGraph,
  type AgentTaskStep,
  type BackgroundTaskItem,
  type PhaseGroup,
  type SessionRunGraph,
} from "@/features/chat/components/agent-task-steps";

/** One open session's subagent/background activity for the workbench's swimlane view. */
export interface SubagentLane {
  /** `sessionKey(engine, sessionId, workspacePath)` — the lane's identity. */
  key: string;
  engine: string;
  sessionId: string | null;
  workspacePath: string;
  /** The session's own tab-strip title (`customTitle || title`), when
   *  known — lets lanes read apart when the same project has several
   *  conversations open; falls back to the workspace folder name in the UI
   *  when a session has none (a new, untitled chat). */
  title?: string;
  /** Still streaming right now — drives the lane's breathing dot. */
  streaming: boolean;
  steps: AgentTaskStep[];
  graph: SessionRunGraph;
}

/** Last path segment, Windows or POSIX separators alike. */
export function baseName(path: string): string {
  const trimmed = path.replace(/[/\\]+$/, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx < 0 ? trimmed : trimmed.slice(idx + 1);
}

const lanesByGraph = new WeakMap<SessionRunGraph, SubagentLane>();

/**
 * Real-time subagent lanes across every currently OPEN session tab (not a
 * disk/history scan — a closed tab's past subagents are gone, same
 * contract as the composer's progress strip). One lane per open tab that
 * has ever dispatched a subagent in this session; tabs with none are
 * omitted so the workbench doesn't list every idle conversation.
 *
 * Reuses the exact same fold (`deriveAgentTaskSteps`) the progress strip
 * uses for the active session, so a subagent's state here always agrees
 * with what the strip shows once that session's tab is focused.
 */
export function buildSubagentLanes(
  openTabs: ActiveSession[],
  bySession: Record<string, Pick<SessionState, "messages" | "subagentHistory" | "streaming" | "observedTurn">>,
  /** `${engine}/${sessionId}` → tab-strip title, the same lookup
   *  `use-chat-tabs` builds from `sessions` (`SessionMeta[]`). */
  sessionTitles: Record<string, string> = {},
): SubagentLane[] {
  const lanes: SubagentLane[] = [];
  for (const tab of openTabs) {
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    const session = bySession[key];
    if (!session) continue;
    const graph = deriveSessionRunGraph(session.messages, session.subagentHistory, session.streaming, tab.engine, session.observedTurn);
    if (graph.subagents.length === 0 && graph.backgroundTasks.length === 0) continue;
    const title = tab.sessionId ? sessionTitles[`${tab.engine}/${tab.sessionId}`] : undefined;
    const cached = lanesByGraph.get(graph);
    if (cached && cached.key === key && cached.title === title && cached.workspacePath === tab.workspacePath) {
      lanes.push(cached);
      continue;
    }
    const lane: SubagentLane = {
      key,
      engine: tab.engine,
      sessionId: tab.sessionId,
      workspacePath: tab.workspacePath,
      title,
      streaming: session.streaming,
      steps: graph.subagents,
      graph,
    };
    lanesByGraph.set(graph, lane);
    lanes.push(lane);
  }
  return lanes;
}

/** `${laneKey}::${stepKey}` — a stable, globally-unique selection id. */
export function laneStepId(laneKey: string, stepKey: string): string {
  return `${laneKey}::${stepKey}`;
}

/** Find the lane and node a selection id names, or undefined once either side
 *  has moved on (session closed, step list changed shape). */
export function resolveSelection(
  lanes: SubagentLane[],
  selectedKey: string | null,
): { lane: SubagentLane; step: AgentTaskStep | BackgroundTaskItem | PhaseGroup } | undefined {
  if (!selectedKey) return undefined;
  for (const lane of lanes) {
    const prefix = laneStepId(lane.key, "");
    if (!selectedKey.startsWith(prefix)) continue;
    const key = selectedKey.slice(prefix.length);
    const step = lane.steps.find((item) => item.key === key)
      ?? lane.graph.backgroundTasks.find((task) => task.key === key)
      ?? lane.graph.phases.find((phase) => phase.key === key || phase.steps.some((item) => item.key === key));
    if (step) return { lane, step };
  }
}
