import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { type Message } from "@/lib/ipc";
import { editedFileRows } from "../../edit-results";
import type { AgentTaskStepState, MainFlowStep, SubagentRef } from "./types";

export const argText = (value: unknown) =>
  typeof value === "string" && value.trim() ? value.trim() : undefined;

/** A readable result string off a result-shaped object: common field names
 *  across the engines' delegation protocols. */
export function resultTextFromRow(row: Record<string, unknown>): string | undefined {
  for (const key of ["result", "output", "summary", "report", "message", "text", "aggregatedOutput"]) {
    const value = row[key];
    if (typeof value === "string" && value.trim()) return value.trim();
  }
  return undefined;
}

/** The result of a tool call itself, when readable as text — used as the
 *  fallback report for a solo step or a single-agent dispatch (no per-job
 *  result bucket to split by agent). */
export function topLevelResultText(result: unknown): string | undefined {
  if (!result || typeof result !== "object") return argText(result);
  const row = result as Record<string, unknown>;
  const text = resultTextFromRow(row);
  if (text) return text;
  // pi returns content blocks. ACP can send the array directly and wraps
  // individual text blocks in a ToolCallContent envelope.
  const blocks = Array.isArray(result) ? result : row.content;
  if (!Array.isArray(blocks)) return;
  return blocks.flatMap(block => {
    const value = block?.type === "content" ? block.content : block;
    return value?.type === "text" && typeof value.text === "string" ? [value.text] : [];
  }).join("\n").trim() || undefined;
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
    "applypatch",
    "patch",
    "notebook_edit",
    "multiedit",
    "multi_edit",
  ].includes(first);
}

type IndexedRow = { row: Message; index: number };
interface RunRows {
  turnStart: number;
  observedTurn?: number;
  tools: IndexedRow[];
  signals: IndexedRow[];
  edits: Message[];
}
const runRowsCache = new WeakMap<Message[], RunRows>();

// A refresh appends receipts under new local sequence numbers. Retain the
// dispatch each receipt followed in the source transcript, including when
// the live dispatch and engine transcript use different clocks.
export const statusRowDispatches = new WeakMap<Message, ReadonlyMap<string, Message | null>>();

export function runRowsOf(messages: Message[]): RunRows {
  const cached = runRowsCache.get(messages);
  if (cached) return cached;
  const index: RunRows = { turnStart: 0, tools: [], signals: [], edits: [] };
  for (let i = 0; i < messages.length; i++) {
    const row = messages[i];
    if (row.role === "user") {
      index.turnStart = i + 1;
      index.observedTurn = undefined;
    } else if (row.observedTurn != null && row.observedTurn !== index.observedTurn) {
      // A remote send or resumed run has no optimistic user bubble here.
      index.turnStart = i;
      index.observedTurn = row.observedTurn;
    }
    if (row.role === "tool") {
      const entry = { row, index: i };
      index.tools.push(entry);
      index.signals.push(entry);
      if (isEditToolLabel(row.text)) {
        index.edits.push(row);
      }
    } else if (row.role === AGENT_STATUS_ROLE || row.result != null) {
      index.signals.push({ row, index: i });
    }
  }
  runRowsCache.set(messages, index);
  return index;
}

export function editToolRows(messages: Message[], workspacePath?: string): readonly Message[] {
  const rows: Message[] = [];
  for (const message of runRowsOf(messages).edits) rows.push(...editedFileRows(message, workspacePath ?? ""));
  return rows;
}

/** Per-message inputs of the fold. A message's args/result never change in
 *  place (patches replace the row) and the fold re-runs on every stream
 *  flush, so each row's JSON work is done once per row identity. */
interface ToolRowFacts {
  refs?: (SubagentRef | undefined)[];
  waitIds?: string[];
  argsKey?: string;
  jobStates?: ReadonlyMap<string, AgentTaskStepState>;
  jobResults?: ReadonlyMap<string, string>;
  roster?: boolean;
  progress?: Map<SubagentRef, string>;
  mainTool?: Pick<MainFlowStep, "kind" | "label" | "detail" | "title" | "command">;
  controlTool?: boolean;
  backgroundCommand?: boolean;
}
const toolRowFacts = new WeakMap<Message, ToolRowFacts>();
export function factsOf(message: Message): ToolRowFacts {
  let facts = toolRowFacts.get(message);
  if (!facts) {
    facts = {};
    toolRowFacts.set(message, facts);
  }
  return facts;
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
    if (left.seq !== right.seq || left.role !== right.role || left.ts !== right.ts ||
        left.observedTurn !== right.observedTurn || left.grant?.status !== right.grant?.status) return false;
    // Only tool rows and hidden status rows carry fold inputs (args, result,
    // todos, toolCallId). A growing answer or thinking row changes nothing.
    if (right.role === "tool" || right.role === AGENT_STATUS_ROLE || left.result !== right.result) return false;
    if (right.role === "assistant" && Boolean(left.text.trimStart()) !== Boolean(right.text.trimStart())) return false;
  }
  return true;
}

/** Unique file targets from edit-class tool calls, in first-edit order. */
export function deriveEditedFiles(messages: Message[], workspacePath?: string): string[] {
  return [...new Set(editToolRows(messages, workspacePath).map((message) => message.path!))];
}

export function parseTimestampMs(ts: string | null | undefined): number | undefined {
  if (!ts) return undefined;
  const parsed = Date.parse(ts);
  return Number.isFinite(parsed) ? parsed : undefined;
}

const turnWindows = new WeakMap<Message[], Message[]>();
const emptyTurn: Message[] = [];

/** Launch precedes the first row on observing clients. During that gap the
 * last turn is history, including any tool that never got a receipt. */
export function awaitingObservedOutput(messages: Message[], observedTurn?: number) {
  return observedTurn != null && runRowsOf(messages).observedTurn !== observedTurn;
}

export function currentTurnMessages(messages: Message[], observedTurn?: number): Message[] {
  if (awaitingObservedOutput(messages, observedTurn)) return emptyTurn;
  const cached = turnWindows.get(messages);
  if (cached) return cached;
  const { turnStart, observedTurn: owner } = runRowsOf(messages);
  const start = owner == null ? Math.max(0, turnStart - 1) : turnStart;
  const turn = start === 0 ? messages : messages.slice(start);
  turnWindows.set(messages, turn);
  return turn;
}

const mergedHistories = new WeakMap<Message[], WeakMap<Message[], Message[]>>();
export function joinedRunHistory(messages: Message[], subagentHistory: Message[]): Message[] {
  if (!subagentHistory.length) return messages;
  let histories = mergedHistories.get(messages);
  if (!histories) mergedHistories.set(messages, histories = new WeakMap());
  let joined = histories.get(subagentHistory);
  if (!joined) histories.set(subagentHistory, joined = [...subagentHistory, ...messages]);
  return joined;
}
