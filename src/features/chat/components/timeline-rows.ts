import { displayMessageText, memoryCitationOf, type MemoryCitation } from "../codex-memory-citation";
import { codexCommentaryIndices, isPlaceholderMessage, isProcessRole } from "../codex-turn";
import { AGENT_STATUS_ROLE, type Message } from "@/lib/ipc";
import { isCompactCommandRow, isCompactSummaryRow, isResumeNudgeRow, startsUserTurn } from "../internal-rows";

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

type TimelineOptions = { engine?: string; streaming?: boolean };

export type TimelineRow =
  | { kind: "msg"; message: Message; turnFinal: boolean; displayText?: string; citation?: MemoryCitation; citationStats?: Message }
  | { kind: "process"; items: ProcessItem[]; firstSeq: number; lastSeq: number; identitySeq?: number }
  /** Host-sent compaction (/compact): renders as one grey line in place of the
   *  bubble and stays there, so the compaction is still traceable later.
   *  `done` switches the line to the past-tense text a reloaded transcript's
   *  compaction summary (issue #1603) needs — that compaction already ended. */
  | { kind: "curtain"; seq: number; done?: boolean; summary?: Message };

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

function getCurtainRow(
  message: Message,
  done = false,
  summary?: Message,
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
  if (cached && cached.summary === summary) return cached;
  const row: Extract<TimelineRow, { kind: "curtain" }> = {
    kind: "curtain",
    seq: message.seq,
    ...(done ? { done: true } : {}),
    ...(summary ? { summary } : {}),
  };
  slots[key] = row;
  return row;
}

function getProcessItem(message: Message, text = message.text, citation?: MemoryCitation): ProcessItem {
  let item = processItemCache.get(message);
  if (!item || item.text !== text || item.citation !== citation) {
    item = {
      type: isCompactSummaryRow(message) ? "context_summary" : isProcessRole(message.role) ? message.role : "commentary",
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

function getProcessRow(first: Message, items: ProcessItem[], identity: Message, lastSeq: number): TimelineRow {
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
    kind: "process", items, firstSeq: first.seq, lastSeq,
    ...(identity.seq !== first.seq ? { identitySeq: identity.seq } : {}),
  };
  processRowCache.set(first, { items, row });
  return row;
}

/** Only automatic summaries surrounded by steps of the same request
 * belong in its process panel. A page may start or end inside that request. */
function includeProcessSummaries(messages: Message[], folded: Set<number>, hidden: (row: Message) => boolean) {
  let previous: Message | undefined;
  const pending: number[] = [];
  for (let index = 0; index < messages.length; index++) {
    const row = messages[index];
    if (previous && isCompactSummaryRow(row) && row.compactCommandSeq == null &&
        (row.observedTurn == null || row.observedTurn === previous.observedTurn)) {
      pending.push(index);
      continue;
    }
    if (isProcessRole(row.role) || folded.has(index)) {
      if (previous && previous.observedTurn === row.observedTurn) {
        for (const position of pending) folded.add(position);
      }
      previous = row;
    } else if (previous && (startsUserTurn(row) || !hidden(row))) {
      previous = undefined;
    } else {
      continue;
    }
    pending.length = 0;
  }
}

/** Group consecutive steps within one request. Remote turns can change
 * without a visible prompt. Unchanged messages keep their cached row objects. */
export function buildRows(messages: Message[], options?: TimelineOptions): TimelineRow[] {
  const rows: TimelineRow[] = [];
  const visibleText = (message: Message) =>
    displayMessageText(message, options?.engine, options?.streaming === true && message.live === true);
  const citationOf = (message: Message) =>
    memoryCitationOf(message, options?.engine, options?.streaming === true && message.live === true);
  const isHiddenRow = (message: Message) => message.role === AGENT_STATUS_ROLE ||
    (isPlaceholderMessage(message, visibleText(message)) && !citationOf(message)) || isResumeNudgeRow(message);
  const codex = options?.engine === "codex";
  const folded = codex ? codexCommentaryIndices(messages, options.streaming === true) : new Set<number>();
  if (codex) includeProcessSummaries(messages, folded, isHiddenRow);
  let i = 0;
  while (i < messages.length) {
    const message = messages[i];
    if (isHiddenRow(message)) {
      i++;
      continue;
    }
    // Even adjacent rows can belong to separate requests. Require the parser's
    // link and raw adjacency, including prompts hidden by the timeline.
    if (isCompactCommandRow(message)) {
      const next = messages[i + 1];
      const merged = next?.compactCommandSeq === message.seq && isCompactSummaryRow(next);
      rows.push(getCurtainRow(message, merged, merged && options?.engine === "codex" ? next : undefined));
      i += merged ? 2 : 1;
      continue;
    }
    // A reloaded transcript's compaction summary is the same grey line, in
    // past tense: what is left of a compaction that already finished.
    if (isCompactSummaryRow(message)) {
      rows.push(getCurtainRow(message, true, options?.engine === "codex" ? message : undefined));
      i++;
      continue;
    }
    if (isProcessRole(message.role) || folded.has(i)) {
      const first = message;
      let identity: Message | undefined;
      let lastSeq = first.seq;
      const items: ProcessItem[] = [];
      while (i < messages.length) {
        const step = messages[i];
        if (isProcessRole(step.role) || folded.has(i)) {
          // An automatic summary can lack a turn ID. Its neighbours already
          // established its ownership in includeProcessSummaries.
          if (codex && step.observedTurn !== first.observedTurn && !isCompactSummaryRow(step)) break;
          if (!identity && isProcessRole(step.role)) identity = step;
          lastSeq = step.seq;
          items.push(getProcessItem(step, visibleText(step), citationOf(step)));
        } else if (!isHiddenRow(step)) {
          break;
        }
        i++;
      }
      rows.push(getProcessRow(first, items, identity ?? first, lastSeq));
    } else {
      rows.push(getMsgRow(message, false, visibleText(message), citationOf(message)));
      i++;
    }
  }
  const endings = turnEndings(messages, folded, options);
  for (let index = 0; index < rows.length; index++) {
    const row = rows[index];
    if (row.kind !== "msg" || !endings.has(row.message.seq)) continue;
    rows[index] = getMsgRow(row.message, true, row.displayText, row.citation, endings.get(row.message.seq));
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
  options: TimelineOptions,
): TimelineRow | null {
  // These fields also feed row keys and the tail indicator's model fallback.
  if (
    before.role !== after.role || before.seq !== after.seq || before.observedTurn !== after.observedTurn ||
    before.model !== after.model || before.effort !== after.effort
  ) return null;

  if (after.role === "assistant" && row?.kind === "msg" && row.message === before) {
    if (options.engine !== "codex") {
      return isPlaceholderMessage(after) ? null : getMsgRow(after, row.turnFinal);
    }
    if (!options.streaming || before.assistantPhase !== after.assistantPhase || row.citationStats) return null;
    const text = displayMessageText(after, options.engine, after.live === true);
    if (!(row.displayText ?? before.text).trim() || isPlaceholderMessage(after, text) || !text.trim()) return null;
    return getMsgRow(after, row.turnFinal, text, memoryCitationOf(after, options.engine, after.live === true));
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
function updateTail(snapshot: TimelineSnapshot, messages: Message[], options: TimelineOptions): TimelineRow[] | null {
  const { messages: previous, rows } = snapshot;
  if (messages.length !== previous.length) return null;
  let first = 0;
  while (first < messages.length && messages[first] === previous[first]) first++;
  if (first === messages.length) return rows;
  if (messages.length - first > 2) return null;

  const replacements: TimelineRow[] = [];
  for (let i = messages.length - 1; i >= first; i--) {
    const row = rows[rows.length - 1 - replacements.length];
    const replacement = updateStreamRow(row, previous[i], messages[i], options);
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
  let previousOptions: TimelineOptions | undefined;
  return (messages: Message[], options: TimelineOptions = {}) => {
    const sameOptions = previousOptions?.engine === options.engine && previousOptions?.streaming === options.streaming;
    const rows = previous && sameOptions && updateTail(previous, messages, options);
    if (rows && layout) {
      previous = { messages, rows };
    } else {
      layout = previous = { messages, rows: buildRows(messages, options) };
    }
    previousOptions = options;
    return { layout, rows: previous.rows };
  };
}

/** The last real assistant message before a user row or a new observed turn.
 *  Compaction summaries and supplemental input stay in the same turn.
 *  A new request starts at the original prompt (including the
 *  hidden resume nudge), because that is the row the fork anchors key on. */
function turnEndings(messages: readonly Message[], folded: Set<number>, options?: TimelineOptions) {
  const endings = new Map<number, Message | undefined>();
  let lastReply: Message | undefined;
  let stats: Message | undefined;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (startsUserTurn(message)) {
      lastReply = undefined;
      stats = undefined;
      continue;
    }
    if (message.role !== "assistant" || folded.has(i)) continue;
    if (lastReply && lastReply.observedTurn === message.observedTurn) continue;
    if (stats && stats.observedTurn !== message.observedTurn) stats = undefined;
    const text = displayMessageText(message, options?.engine, options?.streaming);
    if (isPlaceholderMessage(message, text)) {
      if (!text.trim() && (message.usage != null || message.durationMs != null) &&
          memoryCitationOf(message, options?.engine, options?.streaming)) stats ??= message;
      continue;
    }
    endings.set(message.seq, stats);
    lastReply = message;
    stats = undefined;
  }
  return endings;
}

/** Tool and thinking steps followed by an answer in their own request.
 *  A hidden resume nudge starts a request, a compaction marker does not.
 *  A single visual group can span requests, so check its last actual step. */
export function answeredRunSeqs(messages: readonly Message[], engine?: string): Set<number> {
  const answered = new Set<number>();
  let reply: Message | undefined;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (startsUserTurn(message)) {
      reply = undefined;
    } else if (message.role === "assistant") {
      if (!isPlaceholderMessage(message, displayMessageText(message, engine))) reply = message;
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
