import type { Message } from "@/lib/ipc";
import { resolveEditedFiles } from "../edit-results";
import { editToolRows } from "./agent-task-steps";

/** Parsed arguments of an edit-class tool call ({ old_string, new_string,
 * file_path }, plus the write/patch variants). */
export interface EditArgs {
  filePath?: string;
  oldString?: string;
  newString?: string;
  content?: string;
  patch?: string;
}

export function parseEditArgs(args: unknown): EditArgs | null {
  if (!args || typeof args !== "object") return null;
  const obj = args as Record<string, unknown>;
  const filePath =
    typeof obj.file_path === "string"
      ? obj.file_path
      : typeof obj.filePath === "string"
        ? obj.filePath
        : typeof obj.path === "string"
          ? obj.path
          : undefined;

  const oldString =
    typeof obj.old_string === "string"
      ? obj.old_string
      : typeof obj.oldString === "string"
        ? obj.oldString
        : undefined;

  const newString =
    typeof obj.new_string === "string"
      ? obj.new_string
      : typeof obj.newString === "string"
        ? obj.newString
        : undefined;

  const content = typeof obj.content === "string" ? obj.content : undefined;
  const patch =
    typeof obj.patch === "string"
      ? obj.patch
      : typeof obj.diff === "string"
        ? obj.diff
        : undefined;

  if (!oldString && !newString && !content && !patch) return null;
  return { filePath, oldString, newString, content, patch };
}

/** Per-file receipts are already isolated by editToolRows. A raw patch or
 *  aggregate receipt may still contain more than one file's text. Never show
 *  that payload under the first file's name. */
export function parseFileEditArgs(args: unknown, workspacePath: string, file: string): EditArgs | null {
  const edit = parseEditArgs(args);
  if (!edit?.patch) return edit;
  const { patch } = edit;
  if (/^[ \t]*(?:\*\*\* |\[)/m.test(patch)) {
    const targets = resolveEditedFiles(undefined, workspacePath, { path: file, input: patch });
    if (targets.length !== 1 || !targets[0].useRequest) return null;
  }
  // A git patch can have both kinds of headers for each target.
  const gitHeader = /^diff --(?:git|cc|combined) /gm;
  if (gitHeader.test(patch) && gitHeader.test(patch)) return null;
  if (patch.includes("\n---") && scanPatch(patch, 0).fileHeaders > 1) return null;
  return edit;
}

export interface DiffLine {
  type: "add" | "del" | "ctx" | "header";
  text: string;
  oldLineNo?: number;
  newLineNo?: number;
}

/** "\n"-separated line count without materializing the lines
 *  (`text.split("\n").length` in O(1) allocations). */
function countTextLines(text: string): number {
  let count = 1;
  for (let at = text.indexOf("\n"); at >= 0; at = text.indexOf("\n", at + 1)) count++;
  return count;
}

/** Forward line cursor: `text.split("\n")` order without the array. */
class LineCursor {
  private offset = 0;
  constructor(private readonly text: string) {}
  next(): string | undefined {
    if (this.offset > this.text.length) return undefined;
    const at = this.text.indexOf("\n", this.offset);
    const end = at < 0 ? this.text.length : at;
    const line = this.text.slice(this.offset, end);
    this.offset = end + 1;
    return line;
  }
}

/** Backward line cursor: `text.split("\n").reverse()` order. Comparing the
 *  common suffix is what keeps a one-line edit at the top of a 20k-line file
 *  from materializing the other 19,999 lines. */
class ReverseLineCursor {
  private end: number;
  constructor(private readonly text: string) {
    this.end = text.length;
  }
  next(): string | undefined {
    if (this.end < 0) return undefined;
    // A newline at offset zero still has an empty first line before it.
    // lastIndexOf clamps negative positions to zero, so stop there explicitly.
    const at = this.end === 0 ? -1 : this.text.lastIndexOf("\n", this.end - 1);
    const line = this.text.slice(at + 1, this.end);
    this.end = at;
    return line;
  }
}

/** A diff narrowed to a rendered window. `total` / `addCount` / `delCount`
 *  describe the **whole** diff, so the header and the truncation banner stay
 *  exact while only `limit` lines are ever materialized. */
export interface BoundedDiffLines {
  lines: DiffLine[];
  total: number;
  addCount: number;
  delCount: number;
}

function oneSided(text: string, type: "add" | "del", limit: number): BoundedDiffLines {
  const total = countTextLines(text);
  const lines: DiffLine[] = [];
  const cursor = new LineCursor(text);
  for (let index = 0; index < total && lines.length < limit; index++) {
    const line = cursor.next() ?? "";
    lines.push(
      type === "add"
        ? { type, text: line, newLineNo: index + 1 }
        : { type, text: line, oldLineNo: index + 1 },
    );
  }
  return {
    lines,
    total,
    addCount: type === "add" ? total : 0,
    delCount: type === "del" ? total : 0,
  };
}

const PATCH_HUNK = /@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;

function scanPatch(patch: string, limit: number): { preview: BoundedDiffLines; fileHeaders: number } {
  const lines: DiffLine[] = [];
  let fileHeaders = 0;
  let remaining = 0;
  let addCount = 0;
  let delCount = 0;
  let total = 0;
  let oldLine = 1;
  let newLine = 1;
  const cursor = new LineCursor(patch);
  let next = cursor.next();
  while (next !== undefined) {
    const raw = next;
    next = cursor.next();
    total++;
    if (raw.startsWith("@@")) {
      const match = PATCH_HUNK.exec(raw);
      if (match) {
        oldLine = parseInt(match[1], 10);
        newLine = parseInt(match[3], 10);
        // Count both sides of the hunk. A context line belongs to both.
        // Inside the hunk, even a paired --- / +++ is actual source text.
        remaining = Number(match[2] ?? 1) + Number(match[4] ?? 1);
      }
      if (lines.length < limit) lines.push({ type: "header", text: raw });
    } else if (remaining <= 0 && /^---[ \t]/.test(raw) && next !== undefined && /^\+\+\+[ \t]/.test(next)) {
      fileHeaders++;
      total++;
      if (lines.length < limit) lines.push({ type: "header", text: raw });
      if (lines.length < limit) lines.push({ type: "header", text: next });
      next = cursor.next();
    } else if (raw.startsWith("\\")) {
      // `\ No newline at end of file` belongs to the previous line, not to
      // either file, so it takes no line number.
      if (lines.length < limit) lines.push({ type: "ctx", text: raw });
    } else if (raw.startsWith("-")) {
      remaining--;
      delCount++;
      if (lines.length < limit) lines.push({ type: "del", text: raw.slice(1), oldLineNo: oldLine++ });
    } else if (raw.startsWith("+")) {
      remaining--;
      addCount++;
      if (lines.length < limit) lines.push({ type: "add", text: raw.slice(1), newLineNo: newLine++ });
    } else {
      if (raw.startsWith(" ")) remaining -= 2;
      const text = raw.startsWith(" ") ? raw.slice(1) : raw;
      if (lines.length < limit) lines.push({ type: "ctx", text, oldLineNo: oldLine, newLineNo: newLine });
      oldLine++;
      newLine++;
    }
  }
  return { preview: { lines, total, addCount, delCount }, fileHeaders };
}

/** Stats, the 400-row preview and explicit expansion all use this order:
 *  a nonempty patch wins over a whole-file write, then an old/new pair.
 *  Limit zero counts only. Infinity renders all rows on demand. Snapshot
 *  previews can request a smaller context around the changed span. */
export function previewEditLines(edit: EditArgs, limit: number, context = Infinity): BoundedDiffLines {
  const { patch, content, oldString, newString } = edit;
  if (patch) return scanPatch(patch, limit).preview;
  if (content !== undefined) return oneSided(content, "add", limit);
  if (!oldString) {
    return newString ? oneSided(newString, "add", limit) : { lines: [], total: 0, addCount: 0, delCount: 0 };
  }
  if (!newString) return oneSided(oldString, "del", limit);

  const oldCount = countTextLines(oldString);
  const newCount = countTextLines(newString);
  const minCount = Math.min(oldCount, newCount);
  const lines: DiffLine[] = [];
  const oldCursor = new LineCursor(oldString);
  const newCursor = new LineCursor(newString);
  // A long common prefix must not fill a compact preview before the first
  // changed line. Keep just the last context lines in a circular buffer.
  const before: string[] | null = Number.isFinite(context) && limit > 0 ? [] : null;
  let prefix = 0;
  let oldLine = oldCursor.next();
  let newLine = newCursor.next();
  while (
    prefix < minCount
    && oldLine !== undefined
    && newLine !== undefined
    && oldLine === newLine
  ) {
    if (before) {
      if (context > 0) before[prefix % context] = oldLine;
    } else if (lines.length < limit) {
      lines.push({ type: "ctx", text: oldLine, oldLineNo: prefix + 1, newLineNo: prefix + 1 });
    }
    prefix++;
    oldLine = oldCursor.next();
    newLine = newCursor.next();
  }
  if (before) {
    for (let i = prefix - before.length; i < prefix && lines.length < limit; i++) {
      lines.push({ type: "ctx", text: before[i % context], oldLineNo: i + 1, newLineNo: i + 1 });
    }
  }

  // Suffix walk, clamped so it can never overlap the common prefix.
  let suffix = 0;
  const maxSuffix = minCount - prefix;
  if (maxSuffix > 0) {
    const oldBack = new ReverseLineCursor(oldString);
    const newBack = new ReverseLineCursor(newString);
    while (suffix < maxSuffix) {
      const a = oldBack.next();
      const b = newBack.next();
      if (a === undefined || b === undefined || a !== b) break;
      suffix++;
    }
  }

  const delCount = oldCount - prefix - suffix;
  const addCount = newCount - prefix - suffix;
  // The prefix walk consumed one lookahead line past the common prefix on each
  // side; whichever block ends up first (deletions, then the common suffix)
  // must start from that line, never from the cursor behind it.
  let oldLookahead = oldLine;
  let newLookahead = newLine;
  for (let index = 0; index < delCount && lines.length < limit; index++) {
    const line = oldLookahead ?? oldCursor.next();
    if (line === undefined) break;
    oldLookahead = undefined;
    lines.push({ type: "del", text: line, oldLineNo: prefix + index + 1 });
  }
  for (let index = 0; index < addCount && lines.length < limit; index++) {
    const line = newLookahead ?? newCursor.next();
    if (line === undefined) break;
    newLookahead = undefined;
    lines.push({ type: "add", text: line, newLineNo: prefix + index + 1 });
  }
  for (let index = 0; index < Math.min(suffix, context) && lines.length < limit; index++) {
    const line = oldLookahead ?? oldCursor.next();
    if (line === undefined) break;
    oldLookahead = undefined;
    lines.push({
      type: "ctx",
      text: line,
      oldLineNo: oldCount - suffix + index + 1,
      newLineNo: newCount - suffix + index + 1,
    });
  }
  const total = Math.min(prefix, context) + delCount + addCount + Math.min(suffix, context);
  return { lines, total, addCount, delCount };
}

export interface EditLineStat {
  additions: number;
  deletions: number;
}

/** Count additions and deletions without building any display rows. */
export function countEditLines(args: unknown): EditLineStat | null {
  const edit = parseEditArgs(args);
  if (!edit) return null;
  const counts = previewEditLines(edit, 0);
  return { additions: counts.addCount, deletions: counts.delCount };
}

/** Shared per-message line-count cache across session switches: WeakMap keys
 *  never retain evicted messages, so switching tabs reuses parsed edit args. */
const sharedEditLineCache = new WeakMap<Message, EditLineStat | null>();

/**
 * Per-file line stats derived from the session transcript itself, keyed by
 * `message.path` exactly as `deriveEditedFiles` reports it so lookups line
 * up. Session-sourced instead of git-sourced: gitignored targets
 * (`.omp/**`), non-repo workspaces and files already committed mid-session
 * are invisible to git status but still real edits the user wants counted.
 * Repeated edits of one path accumulate — the session's total churn, not the
 * last call's.
 */
export function createEditLineStatsBuilder(workspacePath = "") {
  const cache = sharedEditLineCache;
  let previous: readonly Message[] = [];
  let stats = new Map<string, EditLineStat>();
  return (messages: Message[]): Map<string, EditLineStat> => {
    const edits = editToolRows(messages, workspacePath);
    if (edits.length === previous.length && edits.every((message, index) => message === previous[index])) return stats;
    const next = new Map<string, EditLineStat>();
    for (const message of edits) {
      let stat = cache.get(message);
      if (stat === undefined) {
        stat = countEditLines(message.args);
        cache.set(message, stat);
      }
      if (!stat) continue;
      const path = message.path!;
      const accumulated = next.get(path);
      next.set(path, {
        additions: (accumulated?.additions ?? 0) + stat.additions,
        deletions: (accumulated?.deletions ?? 0) + stat.deletions,
      });
    }
    previous = edits;
    stats = next;
    return stats;
  };
}
