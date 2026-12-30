/**
 * Text preparation for remark-math.
 *
 * remark-math follows the micromark grammar, which knows two delimiters: `$`
 * and `$$`. Two things models write have to be rewritten before the markdown
 * parse — and both have to leave code spans and fenced blocks alone, because
 * their backslashes and dollars are content:
 *
 * 1. LaTeX delimiters. Display math arrives as `\[ ... \]` and inline math as
 *    `\( ... \)`. remark-math never sees them, so the whole formula rendered
 *    as raw TeX in prose.
 * 2. Nested math-mode dollars. Real LaTeX lets a box command take math mode as
 *    its argument: `\colorbox{yellow}{$\displaystyle \int x\,dx$}` — the inner
 *    `$...$` is valid and KaTeX needs to see it. remark-math cannot: it ends
 *    the outer `$...$` at the first inner `$`, splitting one formula into a
 *    KaTeX error, a raw-TeX text leak, and a stray `}` span. Inside math a `$`
 *    is never a delimiter — it is a nested math-mode marker or an escaped
 *    literal — so the walker hides the nested ones behind a private
 *    placeholder and restores them right before KaTeX reads the TeX.
 */

export const NESTED_DOLLAR = "\uE000";

/** The delimiter that ends the math span the walker is inside. */
type Closer = "$" | "$$" | "\\)" | "\\]";

function tildeFenceEnd(text: string, i: number): number {
  // A tilde fence may contain shorter runs and literal math delimiters.
  let openEnd = i + 3;
  while (text[openEnd] === "~") openEnd++;
  const closing = /\n {0,3}(~{3,})[ \t]*(?=\r?\n|$)/g;
  closing.lastIndex = openEnd;
  let close;
  do {
    close = closing.exec(text);
  } while (close && close[1].length < openEnd - i);
  return close ? closing.lastIndex : text.length;
}

function backtickEnd(text: string, start: number): number {
  let end = start + 1;
  while (text[end] === "`") end += 1;
  const run = end - start;
  if (run >= 3) {
    // Preserve the closing line for the outer scanner, just as for prose.
    const close = text.slice(end).search(/\n`{3,}[ \t]*(?=\n|$)/);
    return close === -1 ? text.length : end + close;
  }
  const close = text.indexOf("`".repeat(run), end);
  return close === -1 ? text.length : close + run;
}

// Consume one formula through its matching delimiter. Braces inside
// command arguments shield nested dollars from the Markdown parser.
function appendMath(text: string, start: number, closer: Closer, out: string[]): number {
  let depth = 0;
  let i = start;
  while (i < text.length) {
    const ch = text[i];
    if (ch === "\\") {
      if (closer.length === 2 && text[i + 1] === closer[1]) {
        out.push(closer === "\\)" ? "$" : "$$");
        return i + 2;
      }
      out.push(text.slice(i, i + 2));
      i += 2;
      continue;
    }
    if (ch === "{") depth += 1;
    if (ch === "}") depth = Math.max(0, depth - 1);
    if (ch === "$") {
      if (depth === 0 && (closer === "$" || (closer === "$$" && text[i + 1] === "$"))) {
        out.push(closer);
        return i + closer.length;
      }
      out.push(NESTED_DOLLAR);
    } else {
      out.push(ch);
    }
    i += 1;
  }
  return i;
}

/** Rewrite the delimiters remark-math does not know, and hide the nested
 *  dollars it would otherwise end a formula on. */
export function prepareMathText(text: string): string {
  if (!text.includes("$") && !text.includes("\\")) return text;
  const out: string[] = [];
  let i = 0;
  const n = text.length;

  while (i < n) {
    const ch = text[i];
    if (ch === "~" && text.startsWith("~~~", i) && /(?:^|\n) {0,3}$/.test(text.slice(Math.max(0, i - 4), i))) {
      const end = tildeFenceEnd(text, i);
      out.push(text.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "`") {
      const end = backtickEnd(text, i);
      out.push(text.slice(i, end));
      i = end;
      continue;
    }
    if (ch === "\\") {
      const next = text[i + 1];
      if (next === "(" || next === "[") {
        out.push(next === "(" ? "$" : "$$");
        i = appendMath(text, i + 2, next === "(" ? "\\)" : "\\]", out);
      } else {
        out.push(text.slice(i, i + 2));
        i += 2;
      }
      continue;
    }
    if (ch === "$") {
      const closer = text[i + 1] === "$" ? "$$" : "$";
      out.push(closer);
      i = appendMath(text, i + closer.length, closer, out);
      continue;
    }
    out.push(ch);
    i += 1;
  }
  return out.join("");
}

/** Replace the placeholder back to a literal `$` (used on the hast tree,
 *  right before KaTeX renders the TeX). */
export function restoreNestedMathDollars(text: string): string {
  return text.includes(NESTED_DOLLAR)
    ? text.split(NESTED_DOLLAR).join("$")
    : text;
}

/** A hast node shape small enough for the restore walk: text leaves carry
 *  the TeX, elements carry children. */
export interface HastMathNode {
  type: string;
  value?: string;
  children?: HastMathNode[];
}

function restoreTextDollars(node: HastMathNode): void {
  if (node.type === "text" && typeof node.value === "string") {
    node.value = restoreNestedMathDollars(node.value);
  }
  if (Array.isArray(node.children)) {
    for (const child of node.children) {
      if (child && typeof child === "object") restoreTextDollars(child);
    }
  }
}

/** rehype plugin registered before rehype-katex: every placeholder that
 *  survived the markdown parse into a math node is a nested dollar the TeX
 *  needs. Plain text never contains the placeholder, so a global replace is
 *  safe. */
export function restoreMathDollars() {
  return (tree: HastMathNode) => {
    restoreTextDollars(tree);
  };
}
