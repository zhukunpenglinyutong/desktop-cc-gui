import type { Message } from "@/lib/ipc";

const OPEN = "<oai-mem-citation>";
const ENTRY_OPEN = "<citation_entries>";
const ENTRY_CLOSE = "</citation_entries>";
const ROLLOUT_OPEN = "<rollout_ids>";
const ROLLOUT_CLOSE = "</rollout_ids>";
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
  const entries = take(ENTRY_OPEN);
  if (entries !== "complete") return entries;
  let end = rest.indexOf(ENTRY_CLOSE);
  if (end < 0) return rest.includes(CLOSE) || rest.includes(ROLLOUT_CLOSE) ? "invalid" : "partial";
  rest = rest.slice(end + ENTRY_CLOSE.length);
  const rollouts = take(ROLLOUT_OPEN);
  if (rollouts !== "complete") return rollouts;
  end = rest.indexOf(ROLLOUT_CLOSE);
  if (end < 0) return rest.includes(CLOSE) ? "invalid" : "partial";
  rest = rest.slice(end + ROLLOUT_CLOSE.length);
  const close = take(CLOSE);
  if (close !== "complete") return close;
  return rest.trim() ? "invalid" : "complete";
}

const projectionCache = new WeakMap<object, { source: string; live: boolean; projection: MessageProjection }>();

function readCitation(text: string): MemoryCitation {
  const lines = (start: string, end: string) => {
    const from = text.indexOf(start) + start.length;
    const to = text.indexOf(end, from);
    return text.slice(from, to).split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  };
  const entries = lines(ENTRY_OPEN, ENTRY_CLOSE).flatMap((line) =>
    line.split(/(?<=\])\s+(?=\S[^|\r\n]*:\d+-\d+\|note=\[)/),
  );
  const rolloutIds = lines(ROLLOUT_OPEN, ROLLOUT_CLOSE).flatMap((line) => {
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
    if (status === "complete") return { visible: text.slice(0, start), citation: readCitation(suffix) };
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
  message: Pick<Message, "role" | "text" | "live">,
  engine: string | undefined,
  streaming: boolean,
): MessageProjection {
  const text = message.text;
  if (engine !== "codex" || message.role !== "assistant") return { visible: text };
  const live = streaming && message.live === true;
  const cached = projectionCache.get(message);
  if (cached && cached.source === text && cached.live === live) return cached.projection;
  const projection = projectCodexText(text, live);
  projectionCache.set(message, { source: text, live, projection });
  return projection;
}

/** Project the visible text without changing the message stored by the engine. */
export function displayMessageText(
  message: Pick<Message, "role" | "text" | "live">,
  engine?: string,
  streaming = false,
): string {
  return messageProjection(message, engine, streaming).visible;
}

export function memoryCitationOf(
  message: Pick<Message, "role" | "text" | "live">,
  engine?: string,
  streaming = false,
): MemoryCitation | undefined {
  if (streaming && message.live === true) return undefined;
  return messageProjection(message, engine, streaming).citation;
}
