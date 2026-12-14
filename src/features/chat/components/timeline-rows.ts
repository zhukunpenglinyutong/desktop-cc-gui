import { codexCommentaryIndices, isPlaceholderMessage, isProcessRole } from "../codex-turn";
import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";
import { isCompactCommandRow, isResumeNudgeRow } from "../internal-rows";
import { displayMessageText, memoryCitationOf, type MemoryCitation } from "../codex-memory-citation";

export type ProcessItem = {
  type: "tool" | "thinking" | "commentary" | "context_summary";
  seq?: number;
  text: string;
  citation?: MemoryCitation;
  live?: boolean;
  /** Target file of the tool call; renders as a file-type chip. */
  path?: string | null;
  /** Tool-call arguments (object / array / string); expandable in the timeline. */
  args?: unknown;
  /** Tool-call execution result/output. */
  result?: unknown;
};

export type TimelineRow =
  | { kind: "msg"; message: Message; turnFinal: boolean; displayText?: string; citation?: MemoryCitation; citationStats?: Message }
  | { kind: "process"; items: ProcessItem[]; firstSeq: number; identitySeq?: number }
  /** Host-sent compaction (/compact): renders as one grey line in place of the
   *  bubble and stays there, so the compaction is still traceable later. */
  | { kind: "curtain"; seq: number };

/** Row wrapper caches keyed by message reference. The store grows rows
 * immutably (spread-copy on change), so a message whose reference survived a
 * stream flush reuses its wrapper and memoized row views skip it entirely.
 * WeakMaps keep no message alive beyond the session state that holds it. */
type MsgRow = Extract<TimelineRow, { kind: "msg" }>;
const msgRowCache = new WeakMap<Message, { final?: MsgRow; plain?: MsgRow }>();
const curtainRowCache = new WeakMap<Message, Extract<TimelineRow, { kind: "curtain" }>>();
const processItemCache = new WeakMap<Message, ProcessItem>();
const processRowCache = new WeakMap<
  Message,
  { items: ProcessItem[]; row: Extract<TimelineRow, { kind: "process" }> }
>();

function getMsgRow(message: Message, turnFinal: boolean, displayText = message.text, citation?: MemoryCitation, citationStats?: Message): MsgRow {
  let slots = msgRowCache.get(message);
  if (!slots) {
    slots = {};
    msgRowCache.set(message, slots);
  }
  const cached = turnFinal ? slots.final : slots.plain;
  if (cached && (cached.displayText ?? message.text) === displayText && cached.citation === citation && cached.citationStats === citationStats) return cached;
  const row: MsgRow = {
    kind: "msg", message, turnFinal,
    ...(displayText !== message.text ? { displayText } : {}),
    ...(citation ? { citation } : {}),
    ...(citationStats ? { citationStats } : {}),
  };
  if (turnFinal) slots.final = row;
  else slots.plain = row;
  return row;
}

function getCurtainRow(message: Message): Extract<TimelineRow, { kind: "curtain" }> {
  let row = curtainRowCache.get(message);
  if (!row) {
    row = { kind: "curtain", seq: message.seq };
    curtainRowCache.set(message, row);
  }
  return row;
}

function getProcessItem(message: Message, text = message.text, citation?: MemoryCitation): ProcessItem {
  let item = processItemCache.get(message);
  if (!item || item.text !== text || item.citation !== citation) {
    item = {
      type: isProcessRole(message.role) ? message.role : "commentary",
      seq: message.seq,
      text,
      ...(citation ? { citation } : {}),
      live: message.live,
      path: message.path,
      args: message.args,
      result: message.result,
    };
    processItemCache.set(message, item);
  }
  return item;
}

function getProcessRow(first: Message, items: ProcessItem[], identity: Message): TimelineRow {
  const cached = processRowCache.get(first);
  // Items only ever append (or swap identity wholesale on settle), so an
  // element-wise reference check is a cheap, exact staleness test.
  if (
    cached &&
    cached.items.length === items.length &&
    cached.items.every((item, i) => item === items[i])
  ) {
    return cached.row;
  }
  const row: TimelineRow = {
    kind: "process", items, firstSeq: first.seq,
    ...(identity.seq !== first.seq ? { identitySeq: identity.seq } : {}),
  };
  processRowCache.set(first, { items, row });
  return row;
}

/** Fold runs of consecutive tool / thinking messages into single process
 * rows, preserving order — between two chat bubbles there is at most one
 * collapsed chip, never an alternating stack. Row objects are cached per
 * message reference, so rows unaffected by a flush keep their identity and
 * React.memo bails out on them. */
export function buildRows(messages: Message[], options?: { engine?: string; streaming?: boolean }): TimelineRow[] {
  const rows: TimelineRow[] = [];
  const visibleText = (message: Message) =>
    displayMessageText(message, options?.engine, options?.streaming === true && message.live === true);
  const citationOf = (message: Message) =>
    memoryCitationOf(message, options?.engine, options?.streaming === true && message.live === true);
  const commentary = options?.engine === "codex"
    ? codexCommentaryIndices(messages, options.streaming === true)
    : new Set<number>();
  let i = 0;
  while (i < messages.length) {
    const message = messages[i];
    if (message.role === AGENT_STATUS_ROLE ||
        (isPlaceholderMessage(message, visibleText(message)) && !citationOf(message)) || isResumeNudgeRow(message)) {
      i++;
      continue;
    }
    // The compaction command keeps its place as a grey line in the transcript.
    if (isCompactCommandRow(message)) {
      rows.push(getCurtainRow(message));
      i++;
      continue;
    }
    if (isProcessRole(message.role) || commentary.has(i)) {
      const first = message;
      let identity: Message | undefined;
      const items: ProcessItem[] = [];
      while (i < messages.length) {
        const step = messages[i];
        if (isProcessRole(step.role) || commentary.has(i)) {
          if (!identity && isProcessRole(step.role)) identity = step;
          items.push(getProcessItem(step, visibleText(step), citationOf(step)));
        } else if (
          step.role !== AGENT_STATUS_ROLE &&
          (!isPlaceholderMessage(step, visibleText(step)) || citationOf(step)) &&
          !isResumeNudgeRow(step)
        ) {
          break;
        }
        i++;
      }
      rows.push(getProcessRow(first, items, identity ?? first));
    } else {
      rows.push(getMsgRow(message, false, visibleText(message), citationOf(message)));
      i++;
    }
  }
  // Footer (copy + meta) renders only on a reply's final assistant segment:
  // walk backwards, resetting at each user message. Cards (grant / question /
  // plan review) render their own chrome and must not consume the slot — a
  // denied tool used to leave the last assistant reply footerless. turnFinal
  // variants are cached too — a flip swaps in the other cached wrapper, no
  // mutation.
  let seenAssistant = false;
  let citationStats: Message | undefined;
  for (let j = rows.length - 1; j >= 0; j--) {
    const row = rows[j];
    // A curtain row is a turn boundary like the user row it replaces: the
    // reply before it is final, the one after it starts a fresh turn.
    if (row.kind === "curtain") {
      seenAssistant = false;
      citationStats = undefined;
      continue;
    }
    if (row.kind !== "msg") continue;
    if (row.message.role === "user") {
      seenAssistant = false;
      citationStats = undefined;
    } else if (row.message.role === "assistant") {
      if (row.citation && !(row.displayText ?? row.message.text).trim()) {
        if (row.message.usage != null || row.message.durationMs != null) citationStats ??= row.message;
        continue;
      }
      const turnFinal = !seenAssistant;
      seenAssistant = true;
      if (turnFinal) rows[j] = getMsgRow(row.message, true, row.displayText ?? row.message.text, row.citation, citationStats);
      citationStats = undefined;
    }
  }
  return rows;
}

export function rowKey(row: TimelineRow): string | number {
  if (row.kind === "msg") return row.message.seq;
  return row.kind === "curtain" ? `curtain-${row.seq}` : `process-${row.identitySeq ?? row.firstSeq}`;
}

export function toolEntranceKey(processId: number, index: number): string {
  return `${processId}:${index}`;
}

export function collectToolKeys(rows: TimelineRow[]): string[] {
  const keys: string[] = [];
  for (const row of rows) {
    if (row.kind !== "process") continue;
    row.items.forEach((item, index) => {
      if (item.type === "tool") keys.push(toolEntranceKey(row.identitySeq ?? row.firstSeq, index));
    });
  }
  return keys;
}

export function markToolKeys(seen: Set<string>, processId: number, items: ProcessItem[]) {
  items.forEach((item, index) => {
    if (item.type === "tool") seen.add(toolEntranceKey(processId, index));
  });
}
