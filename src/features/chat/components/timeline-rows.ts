import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";
import { isCompactCommandRow, isCompactSummaryRow, isResumeNudgeRow } from "../internal-rows";

export type ProcessItem = {
  type: "tool" | "thinking";
  text: string;
  live?: boolean;
  /** Target file of the tool call; renders as a file-type chip. */
  path?: string | null;
  /** Tool-call arguments (object / array / string); expandable in the timeline. */
  args?: unknown;
  /** Tool-call execution result/output. */
  result?: unknown;
};

export type TimelineRow =
  | { kind: "msg"; message: Message; turnFinal: boolean }
  | { kind: "process"; items: ProcessItem[]; firstSeq: number; lastSeq: number }
  /** Host-sent compaction (/compact): renders as one grey line in place of the
   *  bubble and stays there, so the compaction is still traceable later.
   *  `done` switches the line to the past-tense text a reloaded transcript's
   *  compaction summary (issue #1603) needs — that compaction already ended. */
  | { kind: "curtain"; seq: number; done?: boolean };

/** Letters, digits, or emoji make a segment real content. Harnesses emit
 * bare placeholder segments ("·", ".") between tool batches; rendered as a
 * bubble they read as an empty box with a lone dot, and each one splits what
 * should be a single folded tool run into alternating chips. */
const CONTENT_RE = /[\p{L}\p{N}\p{Extended_Pictographic}]/u;

function isPlaceholderMessage(message: Message): boolean {
  return message.role === "assistant" && !CONTENT_RE.test(message.text);
}

/** Row wrapper caches keyed by message reference. The store grows rows
 * immutably (spread-copy on change), so a message whose reference survived a
 * stream flush reuses its wrapper and memoized row views skip it entirely.
 * WeakMaps keep no message alive beyond the session state that holds it. */
type MsgRow = Extract<TimelineRow, { kind: "msg" }>;
const msgRowCache = new WeakMap<Message, { final?: MsgRow; plain?: MsgRow }>();
const curtainRowCache = new WeakMap<
  Message,
  Partial<Record<"live" | "done", Extract<TimelineRow, { kind: "curtain" }>>>
>();
const processItemCache = new WeakMap<Message, ProcessItem>();
const processRowCache = new WeakMap<
  Message,
  { items: ProcessItem[]; row: Extract<TimelineRow, { kind: "process" }> }
>();

function getMsgRow(message: Message, turnFinal: boolean): MsgRow {
  let slots = msgRowCache.get(message);
  if (!slots) {
    slots = {};
    msgRowCache.set(message, slots);
  }
  const cached = turnFinal ? slots.final : slots.plain;
  if (cached) return cached;
  const row: MsgRow = { kind: "msg", message, turnFinal };
  if (turnFinal) slots.final = row;
  else slots.plain = row;
  return row;
}

function getCurtainRow(
  message: Message,
  done = false,
): Extract<TimelineRow, { kind: "curtain" }> {
  let slots = curtainRowCache.get(message);
  if (!slots) {
    slots = {};
    curtainRowCache.set(message, slots);
  }
  // `done` is part of the identity: the same `/compact` row turns from
  // in-progress to past tense once its summary arrives.
  const key = done ? "done" : "live";
  const cached = slots[key];
  if (cached) return cached;
  const row: Extract<TimelineRow, { kind: "curtain" }> = {
    kind: "curtain",
    seq: message.seq,
    ...(done ? { done: true } : {}),
  };
  slots[key] = row;
  return row;
}

function getProcessItem(message: Message): ProcessItem {
  let item = processItemCache.get(message);
  if (!item) {
    item = {
      type: message.role === "tool" ? "tool" : "thinking",
      text: message.text,
      live: message.live,
      path: message.path,
      args: message.args,
      result: message.result,
    };
    processItemCache.set(message, item);
  }
  return item;
}

function getProcessRow(first: Message, lastSeq: number, items: ProcessItem[]): TimelineRow {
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
  const row: TimelineRow = { kind: "process", items, firstSeq: first.seq, lastSeq };
  processRowCache.set(first, { items, row });
  return row;
}

/** Rows the timeline swallows inside a run of process rows. */
function isHiddenRow(message: Message): boolean {
  return (
    message.role === AGENT_STATUS_ROLE ||
    isPlaceholderMessage(message) ||
    isResumeNudgeRow(message)
  );
}

/** Fold runs of consecutive tool / thinking messages into single process
 * rows, preserving order — between two chat bubbles there is at most one
 * collapsed chip, never an alternating stack. Row objects are cached per
 * message reference, so rows unaffected by a flush keep their identity and
 * React.memo bails out on them. */
export function buildRows(messages: Message[]): TimelineRow[] {
  const rows: TimelineRow[] = [];
  let i = 0;
  while (i < messages.length) {
    const message = messages[i];
    if (isHiddenRow(message)) {
      i++;
      continue;
    }
    // The compaction command keeps its place as a grey line in the transcript.
    // A row that already carries the summary of its own compaction is that
    // compaction finished, so it draws one past-tense line instead of the
    // in-progress one next to a second line for the summary. Both rows stay in
    // the store: fork cuts count the user row.
    if (isCompactCommandRow(message)) {
      let next = i + 1;
      while (next < messages.length && isHiddenRow(messages[next])) next++;
      const merged = next < messages.length && isCompactSummaryRow(messages[next]);
      rows.push(getCurtainRow(message, merged));
      i = merged ? next + 1 : i + 1;
      continue;
    }
    // A reloaded transcript's compaction summary is the same grey line, in
    // past tense: what is left of a compaction that already finished.
    if (isCompactSummaryRow(message)) {
      rows.push(getCurtainRow(message, true));
      i++;
      continue;
    }
    if (message.role === "tool" || message.role === "thinking") {
      const first = message;
      let lastSeq = first.seq;
      const items: ProcessItem[] = [];
      while (i < messages.length) {
        const step = messages[i];
        if (step.role === "tool" || step.role === "thinking") {
          items.push(getProcessItem(step));
          lastSeq = step.seq;
        } else if (!isHiddenRow(step)) {
          break;
        }
        i++;
      }
      rows.push(getProcessRow(first, lastSeq, items));
    } else {
      rows.push(getMsgRow(message, false));
      i++;
    }
  }
  // Footer (copy + meta) renders only on a reply's final assistant segment.
  // Turn boundaries come from the raw message list, not from the built rows:
  // the host's hidden resume nudge is filtered out of the rows but is still the
  // user request that reopens a turn after a compaction, and a compaction
  // summary between a reply and that nudge is a record, not a boundary — the
  // two bugs cancelled each other out until both were keyed on messages
  // (#1618 review). Cards (grant / question / plan review) render their own
  // chrome and are neither a boundary nor a reply. turnFinal variants are
  // cached too — a flip swaps in the other cached wrapper, no mutation.
  const finalSeqs = turnFinalSeqs(messages);
  for (let j = 0; j < rows.length; j++) {
    const row = rows[j];
    if (row.kind !== "msg" || row.message.role !== "assistant") continue;
    const turnFinal = finalSeqs.has(row.message.seq);
    if (row.turnFinal !== turnFinal) rows[j] = getMsgRow(row.message, turnFinal);
  }
  return rows;
}

type TimelineSnapshot = { messages: Message[]; rows: TimelineRow[] };

/** A visible assistant takes one row. Thinking can be the last item of a
 * longer process group. A hidden or regrouped row needs a fresh fold. */
function updateStreamRow(
  row: TimelineRow | undefined,
  before: Message,
  after: Message,
): TimelineRow | null {
  // These fields also feed row keys and the tail indicator's model fallback.
  if (
    before.role !== after.role || before.seq !== after.seq || before.observedTurn !== after.observedTurn ||
    before.model !== after.model || before.effort !== after.effort
  ) return null;

  if (after.role === "assistant" && row?.kind === "msg" && row.message === before) {
    return isPlaceholderMessage(after) ? null : getMsgRow(after, row.turnFinal);
  }
  if (after.role === "thinking" && row?.kind === "process" && row.items.at(-1) === getProcessItem(before)) {
    if (before === after) return row;
    const items = row.items.slice();
    items[items.length - 1] = getProcessItem(after);
    return { ...row, items };
  }
  return null;
}

/** Streaming may update either or both of the last two channels in one flush.
 * Reuse the layout only when the entire immutable prefix matches. Checking
 * length, seq or the two endpoints alone would miss edits in the middle. */
function updateTail(snapshot: TimelineSnapshot, messages: Message[]): TimelineRow[] | null {
  const { messages: previous, rows } = snapshot;
  if (messages.length !== previous.length) return null;
  let first = 0;
  while (first < messages.length && messages[first] === previous[first]) first++;
  if (first === messages.length) return rows;
  if (messages.length - first > 2) return null;

  const replacements: TimelineRow[] = [];
  for (let i = messages.length - 1; i >= first; i--) {
    const row = rows[rows.length - 1 - replacements.length];
    const replacement = updateStreamRow(row, previous[i], messages[i]);
    if (!replacement) return null;
    replacements.push(replacement);
  }
  const next = rows.slice();
  replacements.forEach((row, i) => { next[next.length - 1 - i] = row; });
  return next;
}

/** One immutable layout per mounted timeline. Structure-only consumers use
 * layout, rendering and search always get the current rows. Never patch a
 * previous render's array: React can still be reading it. */
export function createTimelineRowsBuilder() {
  let previous: TimelineSnapshot | undefined;
  let layout: TimelineSnapshot | undefined;
  return (messages: Message[]) => {
    const rows = previous && updateTail(previous, messages);
    if (rows && layout) {
      previous = { messages, rows };
    } else {
      layout = previous = { messages, rows: buildRows(messages) };
    }
    return { layout, rows: previous.rows };
  };
}

/** The last real assistant message before a user row or a new observed turn.
 *  A compaction summary is a record inside a turn and never
 *  splits it; a `user` row opens a request even when it never renders (the
 *  hidden resume nudge), because that is the row the fork anchors key on. */
function turnFinalSeqs(messages: readonly Message[]): Set<number> {
  const finalSeqs = new Set<number>();
  let lastReply: Message | undefined;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (message.role === "user") {
      lastReply = undefined;
    } else if (
      message.role === "assistant" &&
      !isPlaceholderMessage(message) &&
      (!lastReply || lastReply.observedTurn !== message.observedTurn)
    ) {
      finalSeqs.add(message.seq);
      lastReply = message;
    }
  }
  return finalSeqs;
}

/** Tool and thinking steps followed by an answer in their own request.
 *  A hidden resume nudge starts a request, a compaction marker does not.
 *  A single visual group can span requests, so check its last actual step. */
export function answeredRunSeqs(messages: readonly Message[]): Set<number> {
  const answered = new Set<number>();
  let reply: Message | undefined;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (message.role === "user") {
      reply = undefined;
    } else if (message.role === "assistant") {
      if (!isPlaceholderMessage(message)) reply = message;
    } else if (
      (message.role === "tool" || message.role === "thinking") &&
      reply && reply.observedTurn === message.observedTurn
    ) {
      answered.add(message.seq);
    }
  }
  return answered;
}

export function rowKey(row: TimelineRow): string | number {
  if (row.kind === "msg") return row.message.seq;
  return row.kind === "curtain" ? `curtain-${row.seq}` : `process-${row.firstSeq}`;
}

export function toolEntranceKey(processId: number, index: number): string {
  return `${processId}:${index}`;
}

export function collectToolKeys(rows: TimelineRow[]): string[] {
  const keys: string[] = [];
  for (const row of rows) {
    if (row.kind !== "process") continue;
    row.items.forEach((item, index) => {
      if (item.type === "tool") keys.push(toolEntranceKey(row.firstSeq, index));
    });
  }
  return keys;
}

export function markToolKeys(seen: Set<string>, processId: number, items: ProcessItem[]) {
  items.forEach((item, index) => {
    if (item.type === "tool") seen.add(toolEntranceKey(processId, index));
  });
}
