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

// Only a live row moved by this client retains the original prompt's
// identity. A saved message can have the same text, attachments and time.
const movedPrompts = new WeakMap<Message, Message>();

export function originalPrompt(row: Message): Message {
  return movedPrompts.get(row) ?? row;
}

type PatchRow = (row: Message, fields: Partial<Message>) => Message;

export function resequenceAfter(row: Message, previousSeq: number, patch?: PatchRow): Message {
  if (row.seq > previousSeq) return row;
  const seq = previousSeq + 1;
  const next = pendingControl(row)
    ? { ...row, seq, actionSeq: row.actionSeq ?? row.seq }
    : patch ? patch(row, { seq }) : { ...row, seq };
  if (transcriptRows.has(row)) transcriptRows.add(next);
  if (row.role === "user") movedPrompts.set(next, originalPrompt(row));
  return next;
}

export function appendAfterHistory(history: Message[], rows: Message[], patch?: PatchRow): Message[] {
  if (!rows.length) return history;
  const merged = history.slice();
  for (const row of rows) merged.push(resequenceAfter(row, merged.at(-1)?.seq ?? 0, patch));
  return merged;
}

export function insertAt(rows: Message[], index: number, item: Message) {
  rows.splice(index, 0, resequenceAfter(item, rows[index - 1]?.seq ?? 0));
  for (let position = index + 1; position < rows.length; position++) {
    const previous = rows[position];
    const next = resequenceAfter(previous, rows[position - 1].seq);
    if (next === previous) break;
    rows[position] = next;
  }
}
