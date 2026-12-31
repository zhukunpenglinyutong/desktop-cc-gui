import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";
import { editedFileRows, resultFailed } from "../edit-results";
import { startsUserTurn } from "../internal-rows";
import { collectAgentRuns, resolveDispatch, type AgentOutcome, type AgentTaskStepState, type SubagentRef } from "./agent-runs";

export {
  agentState,
  dispatchRefsFromArgs,
  isCompleteJobsRoster,
  subagentRefsFromArgs,
  type AgentTaskStepState,
  type SubagentRef,
} from "./agent-runs";
export { deriveTodoList } from "./todo-list";

export interface AgentTaskStep {
  /** Stable identity across renders (steps only append within a run). */
  key: string;
  label: string;
  state: AgentTaskStepState;
  /** Explicit job metadata. A failed or stopped job is still settled. */
  agentId?: string;
  outcome?: AgentOutcome;
  durationMs?: number;
  /** Subagent type / role, e.g. "code-reviewer", "planner" */
  subagentType?: string;
  /** Detailed description or prompt preview */
  detail?: string;
  /** The current turn names this agent but no row reports its state. Display
   *  may infer "complete" from the turn's shape; a status refresh must keep
   *  asking, or a late background delivery would never settle it. */
  pending?: boolean;
}

/**
 * Live subagent/task detection from the message stream.
 *
 * Engine events carry tool calls as `role: "tool"` rows whose text is the
 * tool label (engine-dependent: Claude "Task" / "Agent" / "Workflow",
 * pi-family "task · intent", Codex/Grok spawn_* names, Kimi agent swarm).
 */
export function isSubagentToolLabel(text: string): boolean {
  if (!text) return false;
  // pi-family labels are "name · intent" — match on the tool name head.
  const head = text.split("·")[0].trim().toLowerCase();
  const first = head.split(/[\s/\\]+/)[0].replace(/-/g, "_");
  if (first === "task" || first === "agent" || first === "subagent") return true;
  if (first === "spawn" || first === "spawn_agent" || first === "spawn_subagent") return true;
  if (first === "workflow" || first === "run_workflow" || first === "pipeline") return true;
  if (first === "dispatch" || first === "dispatch_agent" || first === "delegate") return true;
  if (/^subagent\s*\d+/.test(head)) return true;
  if (head.includes("spawn agent") || head.includes("spawn subagent")) return true;
  if (head.includes("agent swarm") || head.includes("agent_swarm")) return true;
  if (head.includes("workflow") || head.includes("subagent")) return true;
  return false;
}

/** Extract descriptive label, role type, and detail from tool call payload. */
export function extractSubagentTaskInfo(message: Message): {
  label: string;
  subagentType?: string;
  detail?: string;
} {
  const args = (message.args && typeof message.args === "object" ? message.args : {}) as Record<string, unknown>;

  const subagentType =
    typeof args.subagent_type === "string" && args.subagent_type.trim()
      ? args.subagent_type.trim()
      : typeof args.type === "string" && args.type.trim()
        ? args.type.trim()
        : undefined;

  const descCandidates = [
    args.description,
    args.subject,
    args.activeForm,
    args.title,
    args.task,
    args.prompt,
  ];
  let description: string | undefined;
  for (const c of descCandidates) {
    if (typeof c === "string" && c.trim()) {
      description = c.trim();
      break;
    }
  }

  const name = typeof args.name === "string" && args.name.trim() ? args.name.trim() : undefined;

  let label = message.text;
  if (message.text.includes("·")) {
    label = message.text;
  } else if (description) {
    if (subagentType) {
      label = `[${subagentType}] ${description}`;
    } else if (name) {
      label = `[${name}] ${description}`;
    } else {
      label = description;
    }
  } else if (subagentType) {
    label = name ? `[${subagentType}] ${name}` : `[${subagentType}] ${message.text}`;
  } else if (name) {
    label = `[${name}] ${message.text}`;
  }

  let detail: string | undefined;
  if (typeof args.prompt === "string" && args.prompt.trim() && args.prompt.trim() !== description) {
    detail = args.prompt.trim();
  } else if (typeof args.description === "string" && args.description.trim() && args.description.trim() !== description) {
    detail = args.description.trim();
  }

  return { label, subagentType, detail };
}

/** Tool name head of a tool row's label ("task · Dispatching…" → "task").
 *  The tag a row falls back to when the harness names no agent kind: the
 *  `task` tool writes `agent` on some dispatches (scout batches) and omits it
 *  on others (task batches), and a row with no tag at all says nothing about
 *  where it came from.
 *
 *  `hub` is excluded: it is the coordination tool, not an agent kind, so a
 *  wait-named agent whose dispatch cannot be resolved must render untagged
 *  rather than claim a kind it never had.
 */
function toolHead(text: string): string | undefined {
  const head = text.split("·")[0].trim().split(/[\s/\\]+/)[0];
  if (!head || head.length > 24) return undefined;
  return head.toLowerCase() === "hub" ? undefined : head;
}

/** Edit-class tool labels (write/edit/patch families) — the file
 * modification surface. Mirrors the edit branch of ProcessDisclosure's
 * toolTypeKey. */
export function isEditToolLabel(text: string): boolean {
  const head = text.split("·")[0].trim().toLowerCase();
  const first = head.split(/[\s/\\]+/)[0].replace(/-/g, "_");
  return [
    "write",
    "edit",
    "write_file",
    "edit_file",
    "apply_patch",
    "patch",
    "notebook_edit",
    "multiedit",
    "multi_edit",
  ].includes(first);
}

/** Index just past the prompt that opened the current turn. */
function currentTurnStart(messages: Message[]): number {
  for (let i = messages.length - 1; i >= 0; i--) {
    if (startsUserTurn(messages[i])) return i + 1;
  }
  return 0;
}

/** Whether two message arrays feed the summary folds identically. Assistant
 *  and thinking text grows on every stream frame, while the folds read only
 *  row kinds, tool payloads and hidden status rows — re-running them for a
 *  text delta re-reads the whole session for no change. */
export function sameSummaryHistory(a: Message[], b: Message[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < b.length; i++) {
    if (a[i] === b[i]) continue;
    const left = a[i];
    const right = b[i];
    if (left.seq !== right.seq || left.role !== right.role || left.steerId !== right.steerId) return false;
    // Only tool rows and hidden status rows carry fold inputs (args, result,
    // todos, toolCallId). A growing answer or thinking row changes nothing.
    if (right.role === "tool" || right.role === AGENT_STATUS_ROLE) return false;
  }
  return true;
}

function nextReplies(messages: Message[]) {
  // The settle checks only ever look forward. Index the next reply/boundary row
  // once so a long session stays linear instead of O(tool rows × messages).
  const nextSettleRow = new Int32Array(messages.length + 1).fill(-1);
  const nextAssistantRow = new Int32Array(messages.length + 1).fill(-1);
  let settleAt = -1;
  let assistantAt = -1;
  for (let i = messages.length - 1; i >= 0; i--) {
    nextSettleRow[i] = settleAt;
    nextAssistantRow[i] = assistantAt;
    const role = messages[i].role;
    if (role === "assistant") assistantAt = i;
    if (role === "assistant" || role === "thinking") settleAt = i;
  }
  return { nextAssistantRow, nextSettleRow };
}

interface ToolStepContext {
  message: Message;
  index: number;
  isCurrentTurn: boolean;
  hasLaterAssistant: boolean;
  state: AgentTaskStepState;
  turnEnded: boolean;
  info: ReturnType<typeof extractSubagentTaskInfo>;
}

function namedStep(
  ref: SubagentRef,
  row: ToolStepContext,
  runs: ReturnType<typeof collectAgentRuns>,
  seen: Set<string>,
): AgentTaskStep | undefined {
  const { message, index, info, isCurrentTurn, hasLaterAssistant } = row;
  const runtimeId = runs.runtimeIds.get(ref) ?? ref.id;
  // A re-dispatch of a settled name starts a new generation at its own row.
  const restartAt = runs.lastRestart.get(runtimeId) ?? runs.lastRestart.get(ref.id);
  if (restartAt === index) seen.delete(runtimeId);
  if (seen.has(runtimeId)) return;
  seen.add(runtimeId);

  const source = runs.runtimeDispatches.get(runtimeId) ?? resolveDispatch(ref.id, runs.dispatched);
  const previousRun = restartAt !== undefined && index < restartAt;
  const job = (previousRun ? runs.previous : runs.states).get(runtimeId);
  const reported = runs.observed.has(runtimeId);
  const pending = !previousRun && isCurrentTurn && !reported;
  let state = row.state;
  if (previousRun || row.turnEnded) {
    state = "complete";
  } else if (reported) {
    state = job?.state ?? state;
  } else if (!hasLaterAssistant && job?.state === "active") {
    // A dispatch with no later reply may still be running after the turn.
    state = "active";
  }
  return {
    key: `${message.seq}:${runtimeId}`,
    label: ref.label && ref.label !== ref.id ? ref.label : runtimeId,
    agentId: runtimeId,
    state,
    outcome: job?.outcome,
    durationMs: job?.state === state ? job.durationMs : undefined,
    ...(pending ? { pending } : {}),
    subagentType: ref.agent ?? source?.agent ?? info.subagentType ?? toolHead(message.text),
    detail: ref.detail ?? source?.detail ?? info.detail,
  };
}

/**
 * Fold subagent tool rows across the session into panel steps.
 * Steps in prior turns are settled/complete; current-turn steps stay active
 * while streaming until tool result returns or subsequent assistant response arrives.
 *
 * A call is counted by the subagents it names, not by the call itself: one
 * `task` can dispatch four agents ("Spawned 4 background agents") and one
 * `hub` wait can cover them again, so a per-call count showed 2 where four
 * were running. Ids name the subagent, so a later wait on them adds nothing.
 */
export function deriveAgentTaskSteps(
  messages: Message[],
  streaming: boolean,
  engine: string,
): AgentTaskStep[] {
  const turnStart = currentTurnStart(messages);
  const runs = collectAgentRuns(messages, turnStart);
  const { nextSettleRow, nextAssistantRow } = nextReplies(messages);
  const steps: AgentTaskStep[] = [];
  const seen = new Set<string>();

  for (let i = 0; i < messages.length; i++) {
    const message = messages[i];
    if (message.role !== "tool") continue;
    // Naming ids is itself proof of delegation (`hub` waits carry a generic
    // "hub ·…" label the name heuristic cannot classify).
    const refs = runs.refsByMessage.get(message) ?? [];
    const declaresTaskList =
      !!message.args &&
      typeof message.args === "object" &&
      Object.prototype.hasOwnProperty.call(message.args, "tasks");
    if (refs.length === 0 && (declaresTaskList || !isSubagentToolLabel(message.text))) continue;

    const isCurrentTurn = i >= turnStart;
    const followed = engine === "claude" ? i + 1 < messages.length : nextSettleRow[i] !== -1;
    const settled = !isCurrentTurn || !streaming || message.result != null || followed;
    const hasLaterAssistant = nextAssistantRow[i] !== -1;
    const settledTurn = !streaming && (!isCurrentTurn || hasLaterAssistant);

    const info = extractSubagentTaskInfo(message);
    const state = settled ? "complete" : "active";
    if (refs.length === 0) {
      steps.push({
        key: String(message.seq),
        label: info.label,
        state: settledTurn ? "complete" : state,
        outcome: resultFailed(message.result) ? "failed" : undefined,
        subagentType: info.subagentType,
        detail: info.detail,
      });
      continue;
    }
    // Only Codex agents are tied to an app-server torn down at turn end.
    const row: ToolStepContext = {
      message, index: i, isCurrentTurn, hasLaterAssistant, state, info,
      turnEnded: engine === "codex" && (!isCurrentTurn || !streaming),
    };
    for (const ref of refs) {
      const step = namedStep(ref, row, runs, seen);
      if (step) steps.push(step);
    }
  }
  return steps;
}

/** Failed edits can only contribute confirmed per-file results. */
export function editToolRows(messages: Message[], workspacePath: string): readonly Message[] {
  const rows: Message[] = [];
  for (const message of messages) {
    if (message.role === "tool" && isEditToolLabel(message.text)) {
      for (const row of editedFileRows(message, workspacePath)) rows.push(row);
    }
  }
  return rows;
}

/** Unique files across the loaded session in first-edit order. */
export function deriveEditedFiles(messages: Message[], workspacePath: string): string[] {
  return [...new Set(editToolRows(messages, workspacePath).map(row => row.path!))];
}
