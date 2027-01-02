import { sameToolValue, type ToolMessageInput } from "./tool-patches";
import type { Message } from "@/lib/ipc";
import { startsUserTurn } from "../internal-rows";
import { insertAt, pendingControl, resequenceAfter, transcriptRows } from "./message-order";

interface Prompt {
  localPrompt?: Message["localPrompt"];
  text: string;
  ts: number;
  images?: string[] | null;
  remoteFailed?: boolean;
  remoteFailedAt?: number;
}

interface Replay {
  rows: Message[];
  positions: number[];
  firstVisibleSeq?: number;
  index: number;
  offset: number;
}

// Only needed while events catch up with a page read from the native file.
const replays = new Map<string, Replay>();

export function finishHistoryReplay(id: string | undefined): void {
  if (id) replays.delete(id);
}

function imageIdentity(image: string): string {
  const stored = /^ccgui-image:([a-f0-9]{64})\.[a-z0-9]+$/i.exec(image);
  if (stored) return stored[1].toLowerCase();
  const pasted = /[/\\]pasted-images[/\\]paste-([a-f0-9]{64})-[a-f0-9-]{36}\.[a-z0-9]+$/i.exec(image);
  return pasted ? pasted[1].toLowerCase() : image;
}

function nativeTime(row: Message): number {
  const value = String(row.ts ?? "").trim();
  return /^\d+$/.test(value) ? Number(value) : Date.parse(value);
}

function promptText(text: string) {
  return text.replace(/(?:\r?\n)+$/, "");
}

function matchesPrompt(row: Message, prompt: Prompt, retry = false): boolean {
  const images = prompt.images ?? [];
  return transcriptRows.has(row) && (!row.remoteRequestId || (retry && row.remoteFailed === true)) && startsUserTurn(row) &&
    promptText(row.text) === promptText(prompt.text) && nativeTime(row) >= prompt.ts - 1500 &&
    (prompt.images == null || (
    (row.images?.length ?? 0) === images.length &&
    images.every((image, index) => imageIdentity(image) === imageIdentity(row.images![index]))));
}

function findPrompt(rows: Message[], prompt: Prompt) {
  return rows.findIndex((row, index) => {
    if (!matchesPrompt(row, prompt)) return false;
    if (nativeTime(row) >= prompt.ts) return true;
    // A timestamp rounded down by the CLI can still identify this turn if
    // its answer was written after submission. A completed older reply cannot.
    for (let i = index + 1; i < rows.length && rows[i].role !== "user"; i++) {
      if (transcriptRows.has(rows[i]) && nativeTime(rows[i]) >= prompt.ts) return true;
    }
    return false;
  });
}

export function failRemotePrompt(row: Message, at?: number): Message {
  const failed = { ...row, remoteFailed: true, remoteFailedAt: at };
  if (transcriptRows.has(row)) transcriptRows.add(failed);
  return failed;
}

// A history page can include the successful retry before either launch echo.
// A failed prompt may have provisionally claimed that later native row. Move
// the claim only when its saved timestamp belongs to the new submission.
function reclaimRetry(rows: Message[], prompt: Prompt): number {
  const index = rows.findLastIndex(row => row.remoteFailed && row.remoteAcceptedAt != null &&
    row.remoteAcceptedAt < prompt.ts && nativeTime(row) >= prompt.ts &&
    (row.remoteFailedAt == null || nativeTime(row) > row.remoteFailedAt) && matchesPrompt(row, prompt, true));
  if (index < 0) return -1;
  const failed = rows[index];
  const { remoteRequestId, remoteFailed, remoteFailedAt, remoteAcceptedAt, ...saved } = failed;
  rows[index] = saved;
  transcriptRows.add(saved);
  insertAt(rows, index, { ...failed, ts: new Date(remoteAcceptedAt!).toISOString() });
  return index + 1;
}

/** Claim one native turn, in order, without matching any other observer's
 * optimistic row. Callers own the array they pass in. */
export function claimNativePrompt(rows: Message[], id: string, prompt: Prompt): boolean {
  let index = rows.findIndex(row => startsUserTurn(row) && row.remoteRequestId === id && transcriptRows.has(row));
  if (index < 0) index = findPrompt(rows, prompt);
  if (index < 0) index = reclaimRetry(rows, prompt);
  if (index < 0) return false;
  rows[index] = { ...rows[index], text: prompt.text, remoteRequestId: id, remoteAcceptedAt: prompt.ts,
    ...(prompt.localPrompt && { localPrompt: prompt.localPrompt }),
    ...(prompt.remoteFailed && { remoteFailed: true, remoteFailedAt: prompt.remoteFailedAt }),
    ...(prompt.images === null && { imagesWithheld: true }) };
  transcriptRows.add(rows[index]);
  beginReplay(rows, index + 1, id);
  return true;
}

// The first visible exchange may have started on a previous page. Bind its
// prompt without resetting the cursor that already consumed part of the reply.
export function restorePagedPrompt(
  history: Message[], current: Message[], owners: { request: string; prompt?: Prompt }[],
) {
  const index = history.findLastIndex(startsUserTurn);
  if (index < 0 || current[0]?.role === "user") return;
  const matches = owners.filter(({ request, prompt }) => prompt &&
    !current.some(row => row.remoteRequestId === request) && matchesPrompt(history[index], prompt));
  if (matches.length !== 1) return;
  const { request, prompt } = matches[0];
  history[index] = { ...history[index], remoteRequestId: request, remoteAcceptedAt: prompt!.ts };
  transcriptRows.add(history[index]);
}

function beginReplay(rows: Message[], start: number, id: string, origin = start): void {
  const content: Message[] = [];
  const positions: number[] = [];
  for (let i = start; i < rows.length && rows[i].role !== "user"; i++) {
    if (["assistant", "thinking", "tool"].includes(rows[i].role)) {
      content.push(rows[i]);
      positions.push(i - origin);
    }
  }
  replays.delete(id);
  if (content.length) {
    replays.set(id, {
      rows: content, positions, firstVisibleSeq: start === 0 ? rows[0].seq : undefined, index: 0, offset: 0,
    });
    if (replays.size > 64) replays.delete(replays.keys().next().value!);
  }
}

function sameCall(row: Message, text: string, call?: ToolMessageInput | Message): boolean {
  if (row.role !== "tool") return false;
  if (row.toolCallId && call?.toolCallId) return row.toolCallId === call.toolCallId;
  return row.text === text && (row.path ?? null) === (call?.path ?? null) &&
    sameToolValue(row.args, call?.args);
}

interface ContentMatch {
  index: number;
  remainder: string;
  insertBefore?: boolean;
  splitAt?: number;
  nextItem?: Message;
}

// Row sequence numbers change whenever a sibling receives new content. Store
// positions relative to the prompt and verify the target on every replay.
export function consumeNativeContent(
  rows: Message[], id: string | undefined, role: string, text: string, delta: boolean,
  hostTime?: number, call?: ToolMessageInput | Message, itemKey?: string,
): ContentMatch | undefined {
  const replay = id ? replays.get(id) : undefined;
  if (!replay || !id) return;
  // Loading an older page prepends rows while the current turn is replaying.
  const start = replay.firstVisibleSeq == null
    ? rows.findIndex(row => startsUserTurn(row) && row.remoteRequestId === id) + 1
    : rows.findIndex(row => row.seq === replay.firstVisibleSeq);
  if (start < 0 || (!start && replay.firstVisibleSeq == null)) return;
  const current = replay.rows[replay.index];
  if (role === "tool" || role !== current.role) {
    const found = replay.rows.findIndex((row, i) => i >= replay.index &&
      (role === "tool" ? sameCall(row, text, call) : row.role === role));
    if (found < 0 || replay.offset > 0) {
      const index = start + replay.positions[replay.index];
      if (rows[index]?.role !== current.role) return;
      return { index, remainder: "", insertBefore: true, splitAt: replay.offset };
    }
    replay.index = found;
  }
  const row = replay.rows[replay.index];
  const index = start + replay.positions[replay.index];
  if (rows[index]?.role !== role) return;
  const advance = () => {
    replay.offset = 0;
    if (++replay.index === replay.rows.length) replays.delete(id);
  };
  if (role === "tool") {
    if (!sameCall(rows[index], text, call)) return;
    advance();
    return { index, remainder: "" };
  }
  const expected = row.text.slice(replay.offset);
  if (delta && hostTime !== undefined && replay.offset === 0 &&
      !expected.startsWith(text) && !text.startsWith(expected)) {
    const recorded = nativeTime(row);
    const seen = hostTime <= recorded && expected.endsWith(text);
    if (seen || (hostTime > recorded && replay.index === replay.rows.length - 1)) {
      advance();
      return { index, remainder: seen ? "" : text };
    }
  }
  if (!expected.startsWith(text) && !text.startsWith(expected)) {
    replays.delete(id);
    return;
  }
  if (role === "assistant" && text.length > expected.length &&
      replay.rows[replay.index + 1]?.role === role) {
    advance();
    return consumeNativeContent(rows, id, role, text.slice(expected.length), true, hostTime, call, itemKey);
  }
  // Older transcripts can store multiple Codex items in one paragraph.
  // The next item owns its own phase and citation, even when the text matches.
  let nextItem: Message | undefined;
  const previousKey = rows[index].assistantItemKey;
  if (role === "assistant" && replay.offset && itemKey && previousKey && itemKey !== previousKey) {
    nextItem = { ...row, text: expected };
    replay.rows[replay.index] = nextItem;
    replay.offset = 0;
    for (let i = replay.index; i < replay.positions.length; i++) replay.positions[i]++;
  }
  const matched = Math.min(expected.length, text.length);
  if (matched === expected.length) advance();
  else replay.offset += matched;
  return { index, remainder: text.slice(matched), nextItem };
}

// A source saved at the end of a native paragraph belongs to its suffix.
// Only explicit live metadata for the first item stays on the prefix.
function splitPrefix(row: Message, offset: number, suffix: Message): Message {
  const prefix = { ...row, text: row.text.slice(0, offset), live: false };
  if (prefix.memoryCitation === suffix.memoryCitation) delete prefix.memoryCitation;
  transcriptRows.add(prefix);
  return prefix;
}

export function applyItemBoundary(rows: Message[], match: ContentMatch): number {
  const { index, nextItem } = match;
  if (!nextItem) return index;
  const row = rows[index];
  rows[index] = splitPrefix(row, row.text.length - nextItem.text.length, nextItem);
  insertAt(rows, index + 1, { ...nextItem, seq: row.seq + 1 });
  transcriptRows.add(rows[index + 1]);
  return index + 1;
}

export function insertReplayRow(rows: Message[], index: number, item: Message, request: string, splitAt = 0): void {
  const replay = replays.get(request)!;
  const original = rows[index];
  if (splitAt) {
    const native = replay.rows[replay.index];
    const suffix = { ...native, seq: original.seq, text: native.text.slice(splitAt) };
    const prefix = splitPrefix(original, splitAt, suffix);
    transcriptRows.add(suffix);
    rows.splice(index, 1, prefix, suffix);
    index++;
    replay.rows[replay.index] = suffix;
    replay.offset = 0;
  }
  for (let i = replay.index; i < replay.positions.length; i++) replay.positions[i] += splitAt ? 2 : 1;
  insertAt(rows, index, item);
}

// Compare consecutive calls when the first visible tool has a repeated path.
// A live-only thought immediately preceding the anchor belongs to this page.
function partialTurn(page: Message[], live: Message[]) {
  const anchor = page[0];
  if (anchor?.role !== "tool") return;
  const calls = [];
  for (const row of page) {
    if (row.role === "user") break;
    if (row.role === "tool") calls.push(row);
  }
  let request: string | undefined;
  let match: { start: number; request: string } | undefined;
  for (let i = 0; i < live.length; i++) {
    const row = live[i];
    if (startsUserTurn(row)) request = row.remoteRequestId;
    if (!request || row.role !== "tool" || !sameCall(anchor, row.text, row)) continue;
    let count = 0;
    for (let j = i; j < live.length && count < calls.length && live[j].role !== "user"; j++) {
      if (live[j].role !== "tool") continue;
      if (!sameCall(calls[count], live[j].text, live[j])) break;
      count++;
    }
    if (count < calls.length) continue;
    if (match) return;
    let start = i;
    while (live[start - 1]?.role === "thinking") start--;
    match = { start, request };
  }
  return match;
}

function pagedStart(page: Message[], live: Message[]): number {
  const first = page.find(row => row.role === "user");
  if (page.length && page[0].role !== "user") {
    // A page can start inside a turn. Anchor the visible suffix by actual
    // tool identity or answer, leaving older rows to the native cursor.
    const anchor = page[0];
    for (let i = 1; i < live.length; i++) {
      const matches = (row: Message, other: Message) => row.role === "tool"
        ? sameCall(row, other.text, other)
        : row.role === other.role && row.text === other.text;
      if (matches(anchor, live[i]) && i + page.length <= live.length &&
          page.every((row, j) => matches(row, live[i + j]))) return i + page.length;
    }
  }
  if (!first) return 0;
  for (let index = live.length - 1; index > 0; index--) {
    const prompt = live[index];
    if (!startsUserTurn(prompt) || !prompt.remoteRequestId || prompt.remoteAcceptedAt == null) continue;
    if (matchesPrompt(first, { ...prompt, ts: prompt.remoteAcceptedAt }) &&
        live.slice(0, index).every(row => !startsUserTurn(row) ||
          (row.remoteAcceptedAt != null && row.remoteAcceptedAt < prompt.remoteAcceptedAt!))) return index;
  }
  return 0;
}

// Codex stores a supplement as a plain user row. Match only the next
// unclaimed prompt within this turn and keep replay offsets relative to its root.
function mergeSupplement(rows: Message[], request: string, item: Message) {
  const root = rows.findIndex(row => startsUserTurn(row) && row.remoteRequestId === request);
  if (root < 0) return false;
  const next = rows.findIndex((row, i) => i > root && startsUserTurn(row));
  if (next >= 0 && matchesPrompt(rows[next], { text: item.text, ts: nativeTime(item), images: item.images ?? [] })) {
    const saved = rows[next];
    rows[next] = { ...saved, ...item, seq: saved.seq, ts: saved.ts };
    transcriptRows.add(rows[next]);
    beginReplay(rows, next + 1, request, root + 1);
  } else {
    finishHistoryReplay(request);
    insertAt(rows, next < 0 ? rows.length : next, item);
  }
  return true;
}

/** An observer can receive several complete turns during the first read.
 * Keep native sequence numbers for pagination and append only missing rows. */
export function mergeInitialHistory(page: Message[], live: Message[], streaming: boolean, hasEarlier = false): Message[] {
  if (!live.length) return page;
  const rows = page.slice();
  const partial = hasEarlier ? partialTurn(page, live) : undefined;
  let request = partial?.request;
  if (request) beginReplay(rows, 0, request);
  const start = partial?.start ?? (hasEarlier ? pagedStart(page, live) : 0);
  for (let position = 0; position < live.length; position++) {
    const item = live[position];
    if (position < start && !pendingControl(item) && !item.planReview) continue;
    if (item.role === "user") {
      if (request && !startsUserTurn(item) && mergeSupplement(rows, request, item)) continue;
      if (!streaming) finishHistoryReplay(request);
      request = item.remoteRequestId;
      if (item.remoteFailed && !rows.some(row => row.remoteRequestId === request)) {
        const retry = live.slice(position + 1).find(startsUserTurn);
        const saved = item.remoteAcceptedAt == null ? -1 : findPrompt(rows, { ...item, ts: item.remoteAcceptedAt });
        const retryIndex = retry && promptText(retry.text) === promptText(item.text) && retry.remoteAcceptedAt != null
          ? findPrompt(rows, { ...retry, ts: retry.remoteAcceptedAt }) : -1;
        // History can include a successful retry before its launch echo.
        // Leave an answered prompt unclaimed by a failed, output-free attempt.
        const laterAnswer = !retry && saved >= 0 && live[position + 1] == null &&
          rows[saved + 1]?.role === "assistant" && transcriptRows.has(rows[saved + 1]) &&
          !(item.remoteFailedAt != null && nativeTime(rows[saved + 1]) <= item.remoteFailedAt);
        const index = laterAnswer ? saved : saved >= 0 && saved < retryIndex ? -1 : retryIndex;
        if (index >= 0) {
          insertAt(rows, index, item);
          request = undefined;
          continue;
        }
      }
      if (request && item.remoteAcceptedAt !== undefined && claimNativePrompt(rows, request, {
        localPrompt: item.localPrompt,
        text: item.text, images: item.imagesWithheld ? null : (item.images ?? []), ts: item.remoteAcceptedAt,
        remoteFailed: item.remoteFailed, remoteFailedAt: item.remoteFailedAt,
      })) continue;
    } else {
      const matched = consumeNativeContent(rows, request, item.role, item.text, true, undefined, item, item.assistantItemKey);
      if (matched) {
        const index = applyItemBoundary(rows, matched);
        if (matched.insertBefore && request) {
          insertReplayRow(rows, index, item, request, matched.splitAt);
          continue;
        }
        const native = rows[index];
        rows[index] = { ...native, ...item, seq: native.seq, ts: native.ts,
          ...(item.role === "tool" ? {
            args: item.args ?? native.args, result: item.result ?? native.result,
            path: item.path ?? native.path, todos: item.todos ?? native.todos,
          } : {}),
          text: native.text + matched.remainder };
        transcriptRows.add(rows[index]);
        continue;
      }
    }
    if (request && item.role !== "user") {
      const anchor = rows.findIndex(row => row.role === "user" && row.remoteRequestId === request);
      const next = rows.findIndex((row, i) => i > anchor && startsUserTurn(row));
      if (anchor >= 0 && next >= 0) {
        insertAt(rows, next, item);
        continue;
      }
    }
    rows.push(resequenceAfter(item, rows.at(-1)?.seq ?? 0));
  }
  if (!streaming) finishHistoryReplay(request);
  return rows;
}
