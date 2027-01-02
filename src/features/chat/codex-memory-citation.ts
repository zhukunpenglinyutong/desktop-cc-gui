import type { CodexMemoryCitation, Message } from "@/lib/ipc";
import { isCompactSummaryRow } from "./internal-rows";

const OPEN = "<oai-mem-citation>";
const ENTRY_OPEN = "<citation_entries>";
const ENTRY_CLOSE = "</citation_entries>";
const ROLLOUT_OPEN = "<rollout_ids>";
const ROLLOUT_CLOSE = "</rollout_ids>";
const THREAD_OPEN = "<thread_ids>";
const THREAD_CLOSE = "</thread_ids>";
const CLOSE = "</oai-mem-citation>";

/** Scan Markdown once, including fences opened by a list item. */
function citationStarts(text: string): number[] {
  const starts: number[] = [];
  let fence: { char: string; length: number } | undefined;
  let inlineTicks = 0;
  let offset = 0;
  for (const raw of text.split("\n")) {
    const line = raw.replace(/\r$/, "");
    const start = offset;
    offset += raw.length + 1;
    const match = /^ {0,3}(?:(?:[-+*]|\d{1,9}[.)])[ \t]+)?(`{3,}|~{3,})(.*)$/.exec(line);
    if (fence) {
      if (match && match[1][0] === fence.char && match[1].length >= fence.length && !match[2].trim()) fence = undefined;
      continue;
    }
    if (match && (match[1][0] !== "`" || !match[2].includes("`"))) {
      fence = { char: match[1][0], length: match[1].length };
      inlineTicks = 0;
      continue;
    }
    const tag = line.indexOf("<");
    if (!inlineTicks && tag >= 0 && tag <= 3 && /^ *$/.test(line.slice(0, tag))
      && (line.startsWith(OPEN, tag) || (offset > text.length && OPEN.startsWith(line.slice(tag))))) {
      starts.push(start + tag);
    }
    if (!line.trim()) inlineTicks = 0;
    if (!line.includes("`")) continue;
    for (let i = 0; i < line.length; i++) {
      if (line[i] === "\\") { i++; continue; }
      if (line[i] !== "`") continue;
      let end = i + 1;
      while (line[end] === "`") end++;
      const length = end - i;
      if (inlineTicks === 0) inlineTicks = length;
      else if (inlineTicks === length) inlineTicks = 0;
      i = end - 1;
    }
  }
  return starts;
}

type CitationStatus = "complete" | "partial" | "invalid";
export type MemoryCitation = { entries: string[]; rolloutIds: string[] };
type MessageProjection = { visible: string; citation?: MemoryCitation };
type CitationMessage = Pick<Message, "role" | "text" | "live" | "memoryCitation">;

/** A compact block can contain several space-separated source records. */
function parseEntries(text: string): string[] | undefined {
  const entries: string[] = [];
  for (const line of text.split(/\r?\n/)) {
    let rest = line.trim();
    while (rest) {
      const note = rest.indexOf("|note=[");
      if (note < 0) return undefined;
      const colon = rest.lastIndexOf(":", note);
      if (colon < 1 || !/^\s*\d+\s*-\s*\d+\s*$/.test(rest.slice(colon + 1, note))) return undefined;
      const end = rest.indexOf("]", note + 7);
      if (end < 0 || (end + 1 < rest.length && !/\s/.test(rest[end + 1]))) return undefined;
      entries.push(rest.slice(0, end + 1));
      rest = rest.slice(end + 1).trimStart();
    }
  }
  return entries;
}

function parseCitation(text: string): MemoryCitation | "partial" | "invalid" {
  let rest = text;
  const take = (token: string): CitationStatus => {
    rest = rest.trimStart();
    if (rest.startsWith(token)) {
      rest = rest.slice(token.length);
      return "complete";
    }
    return token.startsWith(rest) ? "partial" : "invalid";
  };
  const first = take(OPEN);
  if (first !== "complete") return first;
  rest = rest.trimStart();
  let entries: string[] | undefined;
  let rolloutIds: string[] = [];
  if (rest.startsWith(ENTRY_OPEN)) {
    rest = rest.slice(ENTRY_OPEN.length);
    const end = rest.indexOf(ENTRY_CLOSE);
    if (end < 0) return [CLOSE, ROLLOUT_CLOSE, THREAD_CLOSE].some(tag => rest.includes(tag)) ? "invalid" : "partial";
    entries = parseEntries(rest.slice(0, end));
    if (!entries) return "invalid";
    rest = rest.slice(end + ENTRY_CLOSE.length).trimStart();
  } else if (ENTRY_OPEN.startsWith(rest)) {
    return "partial";
  }
  if (rest.startsWith(ROLLOUT_OPEN) || rest.startsWith(THREAD_OPEN)) {
    const [open, close] = rest.startsWith(THREAD_OPEN) ? [THREAD_OPEN, THREAD_CLOSE] : [ROLLOUT_OPEN, ROLLOUT_CLOSE];
    rest = rest.slice(open.length);
    const end = rest.indexOf(close);
    if (end < 0) return rest.includes(CLOSE) ? "invalid" : "partial";
    const ids = rest.slice(0, end).trim();
    if ((!entries && !ids) || /[<>]/.test(ids)) return "invalid";
    rolloutIds = ids.split(/\r?\n/).map(line => line.trim()).filter(Boolean).flatMap(line => {
      const values = line.split(/\s+/);
      return values.every(value => /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(value)) ? values : [line];
    });
    rest = rest.slice(end + close.length);
  } else if (ROLLOUT_OPEN.startsWith(rest) || THREAD_OPEN.startsWith(rest)) {
    return "partial";
  } else if (!entries?.length) {
    return "invalid";
  }
  const close = take(CLOSE);
  if (close !== "complete") return close;
  return rest.trim() ? "invalid" : { entries: entries ?? [], rolloutIds };
}

const projectionCache = new WeakMap<object, { source: string; metadata?: CodexMemoryCitation; live: boolean; projection: MessageProjection }>();

function projectCodexText(text: string, live: boolean): MessageProjection {
  if (!text.includes(OPEN) && (!live || !text.includes("<"))) return { visible: text };
  const starts = citationStarts(text);
  // A final "<" may belong to an unfinished inner tag.
  if (live && starts.length > 1 && text.length - starts[starts.length - 1] < OPEN.length
    && parseCitation(text.slice(starts[starts.length - 2])) === "partial") starts.pop();
  const blocks: MemoryCitation[] = [];
  let end = text.length;
  for (let i = starts.length - 1; i >= 0; i--) {
    const block = parseCitation(text.slice(starts[i], end));
    if (block === "invalid") break;
    if (block === "partial") {
      if (!live || end !== text.length) break;
    } else {
      blocks.push(block);
    }
    end = starts[i];
  }
  const visible = text.slice(0, end);
  if (!blocks.length) return { visible };
  blocks.reverse();
  return {
    visible,
    citation: {
      entries: blocks.flatMap(block => block.entries),
      rolloutIds: blocks.flatMap(block => block.rolloutIds),
    },
  };
}

function messageProjection(
  message: CitationMessage,
  engine: string | undefined,
  streaming: boolean,
): MessageProjection {
  const text = message.text;
  if (engine !== "codex" || (message.role !== "assistant" && message.role !== "context_summary" && !isCompactSummaryRow(message))) return { visible: text };
  const live = streaming && message.live === true;
  const cached = projectionCache.get(message);
  const metadata = message.memoryCitation;
  if (cached && cached.source === text && cached.metadata === metadata && cached.live === live) return cached.projection;
  const projection = projectCodexText(text, live);
  if (metadata) {
    projection.citation = {
      entries: metadata.entries.map(entry => `${entry.path}:${entry.lineStart}-${entry.lineEnd}|note=[${entry.note}]`),
      rolloutIds: metadata.threadIds,
    };
  }
  projectionCache.set(message, { source: text, metadata, live, projection });
  return projection;
}

/** Project the visible text without changing the message stored by the engine. */
export function displayMessageText(
  message: CitationMessage,
  engine?: string,
  streaming = false,
): string {
  return messageProjection(message, engine, streaming).visible;
}

export function memoryCitationOf(
  message: CitationMessage,
  engine?: string,
  streaming = false,
): MemoryCitation | undefined {
  if (streaming && message.live === true && !message.memoryCitation) return undefined;
  return messageProjection(message, engine, streaming).citation;
}

/** Compare history footers and structured stream metadata using the same fields. */
export function codexSourceOf(row: CitationMessage): CodexMemoryCitation | undefined {
  if (row.memoryCitation) return row.memoryCitation;
  const source = memoryCitationOf(row, "codex");
  if (!source) return undefined;
  const entries = source.entries.map(entry => {
    const note = entry.indexOf("|note=[");
    const colon = entry.lastIndexOf(":", note);
    const [lineStart, lineEnd] = entry.slice(colon + 1, note).split("-").map(Number);
    return { path: entry.slice(0, colon), lineStart, lineEnd, note: entry.slice(note + 7, -1) };
  });
  return { entries, threadIds: source.rolloutIds };
}
