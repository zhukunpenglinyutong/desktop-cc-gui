import type { AgentActivityData } from "@/lib/events";
import type { Message } from "@/lib/ipc";
import { agentState, isSubagentToolLabel } from "../components/agent-task-steps";
import { turnStartIndex } from "../internal-rows";
import type { ChatEngineEvent } from "./engine-events";

const ACTION_LIMIT = 12;
// Retired labels roll off in ascending sequence order. Keep exact membership
// in 128 32-bit words. A high-water mark would erase gaps owned by siblings.
const RECEIPT_WORDS = 128;
const wordOf = (seq: number) => Math.floor(seq / 32);
const bitOf = (seq: number) => 1 << (seq % 32);

function retire(row: Message, original: Message, seq: number) {
  const word = wordOf(seq);
  const base = Math.max(0, word - RECEIPT_WORDS + 1);
  const words = writable(row.agentRetiredWords, original.agentRetiredWords);
  const shift = base - (row.agentRetiredBase ?? base);
  if (shift > 0) words.splice(0, shift);
  const index = word - base;
  words[index] = (words[index] ?? 0) | bitOf(seq);
  row.agentRetiredWords = words;
  row.agentRetiredBase = base;
}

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
  const runs = new Map<string, { calls: Map<string, number>; seen: Map<number, number>; firstWord: number }>();
  const remember = (seen: Map<number, number>, word: number, bits: number) =>
    seen.set(word, (seen.get(word) ?? 0) | bits);
  for (let i = turnStartIndex(messages, observedTurn); i < messages.length; i++) {
    const row = messages[i];
    if (row.role !== "tool" || !row.toolRunId || !row.toolCallId) continue;
    let run = runs.get(row.toolRunId);
    if (!run) {
      run = { calls: new Map(), seen: new Map(), firstWord: 0 };
      runs.set(row.toolRunId, run);
    }
    run.calls.set(row.toolCallId, i);
    for (const seq of row.agentActionSeqs ?? []) remember(run.seen, wordOf(seq), bitOf(seq));
    const settled = row.agentSettledSeq;
    if (settled != null) remember(run.seen, wordOf(settled), bitOf(settled));
    const retired = row.agentRetiredWords;
    if (retired && row.agentRetiredBase != null) {
      run.firstWord = Math.max(run.firstWord, row.agentRetiredBase);
      for (let j = 0; j < retired.length; j++) {
        if (retired[j]) remember(run.seen, row.agentRetiredBase + j, retired[j]);
      }
    }
  }

  let next = messages;
  for (const { kind, runId, seq, data, engine } of events) {
    if (kind !== "agent_activity" || !Number.isSafeInteger(seq) || !isActivity(data)) continue;
    const run = runs.get(runId);
    if (!run || ((run.seen.get(wordOf(seq)) ?? 0) & bitOf(seq))) continue;
    // Only actions age out of the replay window. Never discard a sibling's
    // terminal receipt because another call has produced thousands of actions.
    if (!data.settled && wordOf(seq) < run.firstWord) continue;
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
        retire(row, original, seqs.shift()!);
        run.firstWord = Math.max(run.firstWord, row.agentRetiredBase!);
        actions.shift();
      }
      row.agentActionSeqs = seqs;
      row.agentActions = actions;
    }
    remember(run.seen, wordOf(seq), bitOf(seq));
  }
  return next;
}
