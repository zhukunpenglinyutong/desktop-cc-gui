import type { AgentActivityData } from "@/lib/events";
import type { Message } from "@/lib/ipc";
import { agentState, isSubagentToolLabel } from "../components/agent-task-steps";
import { turnStartIndex } from "../internal-rows";
import type { ChatEngineEvent } from "./engine-events";

const ACTION_LIMIT = 12;
// Bound replay memory separately from the labels. A terminal receipt lives
// with its call, so heavy activity can never evict or suppress a denial.
const RECEIPT_LIMIT = 128;

function writable<T>(current: T[] | undefined, original: T[] | undefined): T[] {
  if (!current) return [];
  return current === original ? current.slice() : current;
}

function isActivity(data: unknown): data is AgentActivityData {
  if (!data || typeof data !== "object") return false;
  const { callId, action, settled } = data as Partial<AgentActivityData>;
  if (typeof callId !== "string" || !callId.trim()) return false;
  return settled === true
    ? action === undefined
    : settled === undefined && typeof action === "string" && !!action.trim();
}

function isOpenDispatch(row: Message, engine: string): boolean {
  if (row.agentSettled || !isSubagentToolLabel(row.text)) return false;
  if (row.result == null) return true;
  if (engine !== "codex") return false;
  // Codex reports a running child as a result patch on its spawn row.
  const { details } = row.result as { details?: { progress?: unknown } };
  const progress = details?.progress;
  return Array.isArray(progress) && progress.some(entry => agentState(entry?.status) === "active");
}

/** Routing and streaming are checked at the store boundary. Index just this
 * turn, then copy the transcript once, and only if an event changes a row. */
export function applyAgentActivityBatch(
  messages: Message[],
  events: readonly ChatEngineEvent[],
  observedTurn?: number,
): Message[] {
  if (!events.length) return messages;
  const runs = new Map<string, { calls: Map<string, number>; seen: Set<number>; actionsThrough: number }>();
  for (let i = turnStartIndex(messages, observedTurn); i < messages.length; i++) {
    const row = messages[i];
    if (row.role !== "tool" || !row.toolRunId || !row.toolCallId) continue;
    let run = runs.get(row.toolRunId);
    if (!run) {
      run = { calls: new Map(), seen: new Set(), actionsThrough: -1 };
      runs.set(row.toolRunId, run);
    }
    run.calls.set(row.toolCallId, i);
    for (const seq of row.agentActionSeqs ?? []) run.seen.add(seq);
    if (row.agentSettledSeq != null) run.seen.add(row.agentSettledSeq);
    const retired = row.agentRetiredSeqs;
    if (retired) {
      for (const seq of retired) run.seen.add(seq);
      if (retired.length === RECEIPT_LIMIT) run.actionsThrough = Math.max(run.actionsThrough, retired[0]);
    }
  }

  let next = messages;
  for (const { kind, runId, seq, data, engine } of events) {
    if (kind !== "agent_activity" || !Number.isSafeInteger(seq) || !isActivity(data)) continue;
    const run = runs.get(runId);
    if (!run || run.seen.has(seq) || (!data.settled && seq <= run.actionsThrough)) continue;
    const index = run.calls.get(data.callId);
    if (index === undefined) continue;
    let row = next[index];
    if (row.toolStartSeq == null || !(seq > row.toolStartSeq) || !isOpenDispatch(row, engine)) continue;
    if (!data.settled && row.agentActionSeqs?.length === ACTION_LIMIT && seq < row.agentActionSeqs[0]) continue;

    // Own the transcript, row and each changed array only once per batch.
    const original = messages[index];
    if (next === messages) next = messages.slice();
    if (row === original) {
      row = { ...original };
      next[index] = row;
    }
    if (data.settled) {
      row.agentSettled = true;
      row.agentSettledSeq = seq;
    } else {
      // Insert by engine seq so a delayed action can still fill a gap.
      const seqs = writable(row.agentActionSeqs, original.agentActionSeqs);
      const actions = writable(row.agentActions, original.agentActions);
      const at = seqs.findIndex(existing => existing > seq);
      const offset = at < 0 ? seqs.length : at;
      seqs.splice(offset, 0, seq);
      actions.splice(offset, 0, data.action);
      if (seqs.length > ACTION_LIMIT) {
        const retired = writable(row.agentRetiredSeqs, original.agentRetiredSeqs);
        retired.push(seqs.shift()!);
        if (retired.length > RECEIPT_LIMIT) retired.shift();
        if (retired.length === RECEIPT_LIMIT) run.actionsThrough = Math.max(run.actionsThrough, retired[0]);
        row.agentRetiredSeqs = retired;
        actions.shift();
      }
      row.agentActionSeqs = seqs;
      row.agentActions = actions;
    }
    run.seen.add(seq);
  }
  return next;
}
