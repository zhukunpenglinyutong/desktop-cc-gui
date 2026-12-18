import type { Message } from "@/lib/ipc";

// Native rows carry the engine's timestamps. Optimistic rows on an observer
// can be minutes ahead of the host and cannot establish a prompt's identity.
export const transcriptRows = new WeakSet<Message>();

export function markTranscriptRows(rows: Message[]): void {
  for (const row of rows) transcriptRows.add(row);
}

export function pendingControl(row: Message): boolean {
  return row.question?.status === "pending" || (row.grant?.status === "pending" && !!row.path);
}

export function resequenceAfter(row: Message, previousSeq: number): Message {
  if (row.seq > previousSeq) return row;
  const seq = previousSeq + 1;
  if (pendingControl(row)) return { ...row, seq, actionSeq: row.actionSeq ?? row.seq };
  return { ...row, seq };
}

interface Prompt {
  text: string;
  ts: number;
  images?: string[] | null;
}

interface Replay {
  rows: Message[];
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

/** Claim one native turn, in order, without matching any other observer's
 * optimistic row. Callers own the array they pass in. */
export function claimNativePrompt(rows: Message[], id: string, prompt: Prompt): boolean {
  const images = prompt.images ?? [];
  const index = rows.findIndex((row) =>
    transcriptRows.has(row) && !row.remoteRequestId && row.role === "user" &&
    row.text === prompt.text && Date.parse(row.ts ?? "") >= prompt.ts &&
    (row.images?.length ?? 0) === images.length &&
    images.every((image, i) => imageIdentity(image) === imageIdentity(row.images![i])),
  );
  if (index < 0) return false;
  rows[index] = { ...rows[index], remoteRequestId: id };
  transcriptRows.add(rows[index]);
  const content: Message[] = [];
  for (let i = index + 1; i < rows.length && rows[i].role !== "user"; i++) {
    if (["assistant", "thinking", "tool"].includes(rows[i].role)) content.push(rows[i]);
  }
  replays.delete(id);
  if (content.length) {
    replays.set(id, { rows: content, index: 0, offset: 0 });
    if (replays.size > 64) replays.delete(replays.keys().next().value!);
  }
  return true;
}

/** Compare only against the native rows of this specific accepted request.
 * The return value identifies the visible row and any new text beyond it. */
export function consumeNativeContent(id: string | undefined, role: string, text: string, delta: boolean, hostTime?: number) {
  const replay = id ? replays.get(id) : undefined;
  if (!replay || !id) return;
  // A newly attached observer may have missed the first events of the turn.
  // Both timestamps here originate on the host.
  if (hostTime !== undefined && replay.offset === 0) {
    while (replay.index + 1 < replay.rows.length && replay.rows[replay.index].role !== role &&
           Date.parse(replay.rows[replay.index].ts ?? "") <= hostTime) replay.index++;
  }
  const row = replay.rows[replay.index];
  const expected = delta ? row.text.slice(replay.offset) : row.text;
  if (delta && row.role === role && hostTime !== undefined && replay.offset === 0 &&
      !expected.startsWith(text) && !text.startsWith(expected)) {
    const recorded = Date.parse(row.ts ?? "");
    const seen = hostTime <= recorded && expected.endsWith(text);
    if (seen || (hostTime > recorded && replay.index === replay.rows.length - 1)) {
      if (++replay.index === replay.rows.length) replays.delete(id);
      return { seq: row.seq, remainder: seen ? "" : text };
    }
  }
  if (row.role !== role || (!expected.startsWith(text) && !text.startsWith(expected)) ||
      (role === "tool" && text !== expected)) {
    replays.delete(id);
    return;
  }
  const matched = Math.min(expected.length, text.length);
  if (matched === expected.length || !delta) {
    replay.index++;
    replay.offset = 0;
    if (replay.index === replay.rows.length) replays.delete(id);
  } else {
    replay.offset += matched;
  }
  return { seq: row.seq, remainder: text.slice(matched) };
}

/** An observer can receive several complete turns during the first read.
 * Keep native sequence numbers for pagination and append only missing rows. */
export function mergeInitialHistory(page: Message[], live: Message[], streaming: boolean): Message[] {
  if (!live.length) return page;
  const rows = page.slice();
  let request: string | undefined;
  for (const item of live) {
    if (item.role === "user") {
      finishHistoryReplay(request);
      request = item.remoteRequestId;
      if (request && item.remoteAcceptedAt !== undefined && claimNativePrompt(rows, request, {
        text: item.text, images: item.images, ts: item.remoteAcceptedAt,
      })) continue;
    } else {
      const matched = consumeNativeContent(request, item.role, item.text, true);
      if (matched) {
        const index = rows.findIndex((row) => row.seq === matched.seq);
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
    rows.push(resequenceAfter(item, rows.at(-1)?.seq ?? 0));
  }
  if (!streaming) finishHistoryReplay(request);
  return rows;
}
