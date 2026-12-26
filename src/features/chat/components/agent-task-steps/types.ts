export type AgentTaskStepState = "active" | "paused" | "stopped" | "complete" | "failed";

export interface AgentActivityStep {
  label: string;
  status?: string;
  tool?: string;
  command?: string;
  args?: unknown;
  stdout?: string;
  stderr?: string;
  result?: unknown;
  state?: MainFlowStepState;
}

interface NativeTaskBinding {
  nativeTaskId?: string;
  nativeTaskRunId?: string;
  nativeTaskRunAmbiguous?: boolean;
  toolCallId?: string;
}

export interface AgentTaskStep extends NativeTaskBinding {
  /** Stable identity across renders (steps only append within a run). */
  key: string;
  label: string;
  state: AgentTaskStepState;
  /** Subagent type / role, e.g. "code-reviewer", "planner" */
  subagentType?: string;
  model?: string;
  /** Detailed description or prompt preview */
  detail?: string;
  /** The subagent's final report, when the host can confidently attribute
   *  one to this specific agent (a per-job result field, or a single-agent
   *  dispatch's own tool result). Absent when a batch's shared result can't
   *  be split per agent, or the agent hasn't reported one yet. */
  result?: string;
  /** The current turn names this agent but no row reports its state. Display
   *  may infer "complete" from the turn's shape; a status refresh must keep
   *  asking, or a late background delivery would never settle it. */
  pending?: boolean;
  /** Dispatch timestamp (ms) when available from message.ts. */
  startedAtMs?: number;
  /** Completion timestamp (ms) when available from tool result/follow-up row. */
  endedAtMs?: number;
  /** Message seq of the main-conversation tool call that spawned this step. */
  sourceSeq?: number;
  activity?: AgentActivityStep[];
}

export type SubagentRef = {
  id: string;
  label?: string;
  agent?: string;
  model?: string;
  detail?: string;
};

export type BackgroundTaskState = "active" | "pending" | "paused" | "stopped" | "complete" | "failed";

export interface BackgroundTaskItem extends NativeTaskBinding {
  key: string;
  taskId?: string;
  label?: string;
  operation: CommandTaskLabel;
  command?: string;
  taskType: string;
  args?: unknown;
  state: BackgroundTaskState;
  isPersistent: boolean;
  output?: string;
  outputTruncated?: boolean;
  /** A separate TaskOutput receipt can own the log instead of the launch. */
  outputSource?: { seq: number; toolCallId?: string };
  stderr?: string;
  startedAtMs?: number;
  endedAtMs?: number;
  seq: number;
}

export type MainFlowStepKind = "read" | "edit" | "exec" | "dispatch" | "tool";
export type MainFlowStepState = "active" | "pending" | "paused" | "stopped" | "complete" | "failed";
export type CommandTaskLabel = "readFiles" | "searchCode" | "editCode" | "runTests" | "buildCheck" | "queryStatus" | "runCommand";
export type MainFlowStepLabel = CommandTaskLabel | "callTool" | "dispatchAgents";

export interface MainFlowStep {
  key: string;
  kind: MainFlowStepKind;
  label: MainFlowStepLabel;
  title?: string;
  tool: string;
  target?: string;
  editPath?: string;
  detail?: string;
  command?: string;
  args?: unknown;
  result?: string;
  stdout?: string;
  stderr?: string;
  state: MainFlowStepState;
  startedAtMs?: number;
  endedAtMs?: number;
  seq: number;
}

export interface PhaseGroup {
  key: string;
  kind: MainFlowStepKind | "mixed";
  label: MainFlowStepLabel | "researchCode" | "moreActions";
  title?: string;
  steps: MainFlowStep[];
  state: MainFlowStepState;
  startedAtMs?: number;
  endedAtMs?: number;
}

export type SessionRunMode = "idle" | "single" | "multi-agent";

export interface SessionRunGraph {
  mode: SessionRunMode;
  mainSteps: MainFlowStep[];
  phases: PhaseGroup[];
  subagents: AgentTaskStep[];
  backgroundTasks: BackgroundTaskItem[];
  persistentTasks: BackgroundTaskItem[];
  activeCount: number;
  completedCount: number;
  activeItem: ({ key: string; startedAtMs?: number } & (
    | { kind: "subagent"; label: string }
    | { kind: "background"; label?: string; operation: CommandTaskLabel }
    | { kind: "main"; label: MainFlowStepLabel; title?: string }
  )) | null;
}
