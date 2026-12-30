export interface MarkdownChunk {
  /** Slice of the prepared Markdown source. */
  text: string;
  /** UTF-16 offset of `text` in the whole document. */
  start: number;
}

/** Long documents are split into independent Markdown trees so React can
 *  time-slice the transition and one pathological reply cannot monopolize a
 *  frame. The target stays well below the measured ~500 ms parse cost of
 *  50k units. */
export const MARKDOWN_CHUNK_TARGET = 8_000;

/** Syntax that only works when the whole document is parsed at once. Huge
 *  replies using link/footnote definitions keep one tree. */
const CROSS_CHUNK_SYNTAX =
  /^ {0,3}\[(?:\\.|[^\]])+\]:|^ {0,3}\[\^(?:\\.|[^\]])+\]:/;

const FENCE = /^ {0,3}(`{3,}|~{3,})/;
const LIST_FENCE = /^ {0,7}(`{3,}|~{3,})/;
const LIST_ITEM = /^ {0,3}(?:[-+*]|\d+[.)])(?:\s|$)/;
const LIST_CONTINUATION = /^(?: {2,}|\t)/;
const QUOTE = /^ {0,3}>/;
const INDENTED = /^(?: {4}|\t)/;
const HTML_OPEN_TAG = /^ {0,3}<([A-Za-z][A-Za-z0-9-]*)(?:\s[^>]*)?>/;
const HTML_VOID_TAGS: Record<string, true> = {
  area: true,
  base: true,
  br: true,
  col: true,
  embed: true,
  hr: true,
  img: true,
  input: true,
  link: true,
  meta: true,
  param: true,
  source: true,
  track: true,
  wbr: true,
};
/** Inline code spans: a backtick run closed by the next run of equal length. */
const INLINE_CODE = /(`+)[^`]*\1/g;
function countDollars(line: string): number {
  // `$$` quoted in inline code (common when a reply explains LaTeX) is text,
  // not a display-math fence; counting it would hold "math open" forever and
  // stop every later split.
  const text = line.includes("`") ? line.replace(INLINE_CODE, "") : line;
  let count = 0;
  for (let i = 0; i < text.length - 1; i += 1) {
    if (text[i] === "$" && text[i + 1] === "$") {
      count += 1;
      i += 1;
    }
  }
  return count;
}

interface Fence {
  char: string;
  length: number;
}

function closesFence(line: string, inList: boolean, fence: Fence) {
  const close = (inList ? LIST_FENCE : FENCE).exec(line);
  return close &&
    close[1][0] === fence.char &&
    close[1].length >= fence.length &&
    line.slice(close[0].length).trim() === "";
}

function openingFence(line: string, inList: boolean): Fence | null {
  const open = (inList ? LIST_FENCE : FENCE).exec(line);
  // A backtick fence's info string cannot contain a backtick (CommonMark
  // 4.5): "```js` ..." is paragraph text. Taking it for a fence would invert
  // the open/close pairing and cut a later real code block in half.
  if (!open || (open[1][0] === "`" && line.slice(open[0].length).includes("`"))) return null;
  return { char: open[1][0], length: open[1].length };
}

function htmlTerminator(line: string, trimmed: string): RegExp | null {
  if (trimmed.startsWith("<!--")) return line.includes("-->") ? null : /-->/;
  const htmlMatch = HTML_OPEN_TAG.exec(line);
  if (!htmlMatch) return null;
  const tag = htmlMatch[1].toLowerCase();
  if (/\/>\s*$/.test(line) || HTML_VOID_TAGS[tag]) return null;
  const close = new RegExp(`</${tag}\\s*>`, "i");
  return close.test(line) ? null : close;
}

class BlockContinuity {
  inList = false;
  private inQuote = false;
  private inIndented = false;
  private readonly softMax: number;
  private readonly forceMax: number;

  constructor(target: number) {
    // Past `softMax` a long list/quote/indented run may be cut, but only before
    // a line that starts at column 0 (the next top-level item): cutting before
    // an indented continuation would make a fresh chunk read 4 spaces as an
    // indented code block. A run with no such line before `forceMax` is
    // pathological (unfenced code with list-like comments) and is cut anyway.
    this.softMax = target * 2;
    this.forceMax = target * 3;
  }

  reset() {
    this.inList = false;
    this.inQuote = false;
    this.inIndented = false;
  }

  observe(line: string) {
    this.inList = this.inList || LIST_ITEM.test(line);
    this.inQuote = QUOTE.test(line);
    this.inIndented = !this.inList && INDENTED.test(line);
  }

  canBreak(line: string, end: number, lineEnd: number, chunkStart: number) {
    // An indented line after a blank continues the previous list item or
    // code block. Starting a list/quote while already inside one continues
    // that same list/quote. Neither is a document boundary unless the chunk
    // has already grown past the caps above.
    const overHardCap =
      (end - chunkStart >= this.softMax && !/^\s/.test(line)) ||
      lineEnd - chunkStart > this.forceMax;
    const continuesIndented = !overHardCap && this.inIndented && INDENTED.test(line);
    const continuesList =
      !overHardCap &&
      this.inList &&
      (LIST_ITEM.test(line) || LIST_CONTINUATION.test(line));
    const continuesQuote = !overHardCap && this.inQuote && QUOTE.test(line);
    return !continuesIndented && !continuesList && !continuesQuote;
  }
}

/**
 * Split a Markdown document at top-level blank lines. Boundaries inside
 * fenced code, display math, lists, blockquotes, indented code or raw HTML
 * are never used, so a chunk starts a fresh document only where the previous
 * one ended a complete block.
 *
 * Concatenating every `text` reproduces the input exactly.
 */
export function splitMarkdown(
  text: string,
  target = MARKDOWN_CHUNK_TARGET,
): MarkdownChunk[] {
  if (text.length <= target) {
    return text ? [{ text, start: 0 }] : [];
  }

  const chunks: MarkdownChunk[] = [];
  let chunkStart = 0;
  let fence: Fence | null = null;
  let mathOpen = false;
  let htmlCloseRe: RegExp | null = null;
  const block = new BlockContinuity(target);
  // End of the blank-line run after the previous non-blank line. A break is
  // committed only after the next non-blank line proves the block ended.
  let blankEnd: number | null = null;
  const commit = (end: number) => {
    if (end - chunkStart < target) return;
    chunks.push({ text: text.slice(chunkStart, end), start: chunkStart });
    chunkStart = end;
  };

  let lineEnd: number;
  for (let lineStart = 0; lineStart < text.length; lineStart = lineEnd + 1) {
    const newline = text.indexOf("\n", lineStart);
    lineEnd = newline === -1 ? text.length : newline;
    const line = text.slice(lineStart, lineEnd);
    const trimmed = line.trimStart();

    if (!trimmed) {
      if (!fence && !mathOpen && !htmlCloseRe && lineEnd >= chunkStart) {
        blankEnd = Math.min(lineEnd + 1, text.length);
      }
      continue;
    }

    if (htmlCloseRe) {
      if (htmlCloseRe.test(line)) {
        htmlCloseRe = null;
      }
      blankEnd = null;
      continue;
    }

    if (fence) {
      if (closesFence(line, block.inList, fence)) fence = null;
      blankEnd = null;
      continue;
    }

    if (blankEnd !== null) {
      if (block.canBreak(line, blankEnd, lineEnd, chunkStart)) {
        commit(blankEnd);
        block.reset();
      }
      blankEnd = null;
    }

    fence = openingFence(line, block.inList);
    if (fence) {
      continue;
    }
    const dollars = countDollars(line);
    if (mathOpen || dollars % 2 === 1) {
      // A line with an odd count opens display math; an even count inside an
      // open block either closes it or is content. A single line with two
      // pairs opens and closes in one line.
      mathOpen = mathOpen ? dollars % 2 === 0 : dollars % 2 === 1;
      blankEnd = null;
      continue;
    }

    if (CROSS_CHUNK_SYNTAX.test(line)) {
      return [{ text, start: 0 }];
    }
    htmlCloseRe = htmlTerminator(line, trimmed);
    if (htmlCloseRe) {
      blankEnd = null;
      continue;
    }
    block.observe(line);
  }

  if (chunkStart < text.length) {
    chunks.push({ text: text.slice(chunkStart), start: chunkStart });
  }
  return chunks;
}
