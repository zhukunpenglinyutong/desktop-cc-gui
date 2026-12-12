import { createRevealPlan } from "./reveal-plan.ts";

type Part = { start: number; source: string; plan: ReturnType<typeof createRevealPlan> };
export type LiveMarkdown = { source: string; parts: Part[]; readonly text: string };

// Limit the number of memoized trees. Larger replies use the existing
// progressive renderer. There is no cache shared across messages.
const MIN_PART = 512;

/** Only freeze a previously rendered tree as a whole. Its last top-level
 * block must be followed by a blank line in the new snapshot. Never move
 * already displayed nodes to a different parent to create a boundary. */
function canFreeze(tail: Part, appended: string) {
  const end = tail.plan.blockEnd;
  if (end == null || tail.source.length < MIN_PART || !/[^ \t\r\n]/.test(appended)) return false;
  // A BOM is only stripped at the beginning of a parser input.
  if (appended.startsWith("\uFEFF")) return false;
  // Leave any indentation of the next block in the next parser's input.
  const trailing = tail.source.slice(end);
  return /^(?:\r?\n)*$/.test(trailing) && /^(?:\r?\n){2}/.test(trailing + appended);
}

export function planLiveMarkdown(source: string, previous?: LiveMarkdown): LiveMarkdown {
  let prefix: Part[] = [];
  if (previous && source.startsWith(previous.source)) {
    const tail = previous.parts.at(-1)!;
    prefix = canFreeze(tail, source.slice(previous.source.length))
      ? previous.parts
      : previous.parts.slice(0, -1);
  }
  const last = prefix.at(-1);
  const start = last ? last.start + last.source.length : 0;
  // Reveal offsets count only the text runs wrapped by the rehype plugin.
  // Source delimiters, KaTeX and structural newlines do not advance them.
  const offset = prefix.reduce((n, part) => n + part.plan.text.length, 0);
  const parts = [...prefix, { start, source: source.slice(start), plan: createRevealPlan(offset, start > 0) }];
  return { source, parts, get text() { return parts.map(part => part.plan.text).join(""); } };
}
