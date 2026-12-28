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

/** Whether a block starts outside Markdown code and at the beginning of a line. */
function isPlainBlockStart(text: string, index: number): boolean {
  const lineStart = text.lastIndexOf("\n", index - 1) + 1;
  if (!/^ {0,3}$/.test(text.slice(lineStart, index))) return false;

  let fence: { char: string; length: number } | undefined;
  let inlineTicks = 0;
  for (const line of text.slice(0, lineStart).split("\n")) {
    const match = /^ {0,3}(`{3,}|~{3,})(.*)$/.exec(line.replace(/\r$/, ""));
    if (fence) {
      if (match && match[1][0] === fence.char && match[1].length >= fence.length && !match[2].trim()) fence = undefined;
      continue;
    }
    if (match && (match[1][0] !== "`" || !match[2].includes("`"))) {
      fence = { char: match[1][0], length: match[1].length };
      inlineTicks = 0;
      continue;
    }
    if (!line.trim()) inlineTicks = 0;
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
  return !fence && inlineTicks === 0;
}

type CitationStatus = "complete" | "partial" | "invalid";
export type MemoryCitation = { entries: string[]; rolloutIds: string[] };
type MessageProjection = { visible: string; citation?: MemoryCitation };
type CitationMessage = Pick<Message, "role" | "text" | "live" | "memoryCitation">;

function validEntry(line: string): boolean {
  const note = line.indexOf("|note=[");
  if (note < 0 || line.indexOf("]", note + 7) < 0) return false;
  const colon = line.lastIndexOf(":", note);
  return colon > 0 && /^\d+\s*-\s*\d+$/.test(line.slice(colon + 1, note));
}

function citationStatus(text: string): CitationStatus {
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
  let entryText: string | undefined;
  if (rest.startsWith(ENTRY_OPEN)) {
    rest = rest.slice(ENTRY_OPEN.length);
    const end = rest.indexOf(ENTRY_CLOSE);
    if (end < 0) return [CLOSE, ROLLOUT_CLOSE, THREAD_CLOSE].some(tag => rest.includes(tag)) ? "invalid" : "partial";
    entryText = rest.slice(0, end);
    rest = rest.slice(end + ENTRY_CLOSE.length).trimStart();
  } else if (ENTRY_OPEN.startsWith(rest)) {
    return "partial";
  }
  if (rest.startsWith(ROLLOUT_OPEN) || rest.startsWith(THREAD_OPEN)) {
    const [open, close] = rest.startsWith(THREAD_OPEN) ? [THREAD_OPEN, THREAD_CLOSE] : [ROLLOUT_OPEN, ROLLOUT_CLOSE];
    rest = rest.slice(open.length);
    const end = rest.indexOf(close);
    if (end < 0) return rest.includes(CLOSE) ? "invalid" : "partial";
    if (entryText === undefined && !rest.slice(0, end).trim()) return "invalid";
    rest = rest.slice(end + close.length);
  } else if (ROLLOUT_OPEN.startsWith(rest) || THREAD_OPEN.startsWith(rest)) {
    return "partial";
  } else if (!entryText || !entryText.split(/\r?\n/).some(validEntry)) {
    return "invalid";
  }
  const close = take(CLOSE);
  if (close !== "complete") return close;
  return rest.trim() ? "invalid" : "complete";
}

const projectionCache = new WeakMap<object, { source: string; metadata?: CodexMemoryCitation; live: boolean; projection: MessageProjection }>();

function readCitation(text: string): MemoryCitation {
  const lines = (start: string, end: string) => {
    const index = text.indexOf(start);
    if (index < 0) return [];
    const from = index + start.length;
    const to = text.indexOf(end, from);
    return text.slice(from, to).split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  };
  const entries = lines(ENTRY_OPEN, ENTRY_CLOSE).flatMap((line) =>
    line.replace(/\]\s+(?=\S[^|\r\n]*:\d+\s*-\s*\d+\|note=\[)/g, "]\n").split("\n"),
  );
  const ids = text.includes(ROLLOUT_OPEN) ? lines(ROLLOUT_OPEN, ROLLOUT_CLOSE) : lines(THREAD_OPEN, THREAD_CLOSE);
  const rolloutIds = ids.flatMap((line) => {
    const values = line.split(/\s+/);
    return values.every((value) => /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(value))
      ? values
      : [line];
  });
  return { entries, rolloutIds };
}

function projectCodexText(text: string, live: boolean): MessageProjection {
  const start = text.lastIndexOf(OPEN);
  if (start >= 0 && isPlainBlockStart(text, start)) {
    const suffix = text.slice(start);
    const status = citationStatus(suffix);
    if (status === "complete") {
      let visible = text.slice(0, start);
      const citation = readCitation(suffix);
      while (visible.trimEnd().endsWith(CLOSE)) {
        const prior = visible.lastIndexOf(OPEN);
        if (prior < 0 || !isPlainBlockStart(visible, prior) || citationStatus(visible.slice(prior)) !== "complete") break;
        const earlier = readCitation(visible.slice(prior));
        citation.entries.unshift(...earlier.entries);
        citation.rolloutIds.unshift(...earlier.rolloutIds);
        visible = visible.slice(0, prior);
      }
      return { visible, citation };
    }
    if (live && status === "partial") return { visible: text.slice(0, start) };
  }
  if (live) {
    for (let length = Math.min(OPEN.length - 1, text.length); length > 0; length--) {
      if (!text.endsWith(OPEN.slice(0, length))) continue;
      const index = text.length - length;
      if (isPlainBlockStart(text, index)) return { visible: text.slice(0, index) };
    }
  }
  return { visible: text };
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
