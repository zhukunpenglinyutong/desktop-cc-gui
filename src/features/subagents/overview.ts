import type { ActiveSession } from "@/features/chat/store/persistence";
import { sessionKey } from "@/features/chat/store/persistence";
import type { SessionState } from "@/features/chat/store/stream";
import {
  deriveAgentTaskSteps,
  type AgentTaskStep,
} from "@/features/chat/components/agent-task-steps";

/** One open session's subagent activity for the workbench's swimlane view. */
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
}

/** Last path segment, Windows or POSIX separators alike. */
export function baseName(path: string): string {
  const trimmed = path.replace(/[/\\]+$/, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx < 0 ? trimmed : trimmed.slice(idx + 1);
}

/**
 * Real-time subagent lanes across every currently OPEN session tab (not a
 * disk/history scan — a closed tab's past subagents are gone, same
 * contract as the composer's run-status pill). One lane per open tab that
 * has ever dispatched a subagent in this session; tabs with none are
 * omitted so the workbench doesn't list every idle conversation.
 *
 * Reuses the exact same fold (`deriveAgentTaskSteps`) the run-status pill
 * uses for the active session, so a subagent's state here always agrees
 * with what the pill shows once that session's tab is focused.
 */
export function buildSubagentLanes(
  openTabs: ActiveSession[],
  bySession: Record<string, SessionState>,
  /** `${engine}/${sessionId}` → tab-strip title, the same lookup
   *  `use-chat-tabs` builds from `sessions` (`SessionMeta[]`). */
  sessionTitles: Record<string, string> = {},
): SubagentLane[] {
  const lanes: SubagentLane[] = [];
  for (const tab of openTabs) {
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    const session = bySession[key];
    if (!session) continue;
    const allHistory = session.subagentHistory.length
      ? [...session.subagentHistory, ...session.messages]
      : session.messages;
    const steps = deriveAgentTaskSteps(allHistory, session.streaming, tab.engine);
    if (steps.length === 0) continue;
    const title = tab.sessionId ? sessionTitles[`${tab.engine}/${tab.sessionId}`] : undefined;
    lanes.push({
      key,
      engine: tab.engine,
      sessionId: tab.sessionId,
      workspacePath: tab.workspacePath,
      title,
      streaming: session.streaming,
      steps,
    });
  }
  return lanes;
}

/** `${laneKey}::${stepKey}` — a stable, globally-unique selection id. */
export function laneStepId(laneKey: string, stepKey: string): string {
  return `${laneKey}::${stepKey}`;
}

/** Find the lane + step a selection id names, or undefined once either side
 *  has moved on (session closed, step list changed shape). */
export function resolveSelection(
  lanes: SubagentLane[],
  selectedKey: string | null,
): { lane: SubagentLane; step: AgentTaskStep } | undefined {
  if (!selectedKey) return undefined;
  const sep = selectedKey.indexOf("::");
  if (sep < 0) return undefined;
  const laneKey = selectedKey.slice(0, sep);
  const stepKey = selectedKey.slice(sep + 2);
  const lane = lanes.find((item) => item.key === laneKey);
  const step = lane?.steps.find((item) => item.key === stepKey);
  return lane && step ? { lane, step } : undefined;
}
