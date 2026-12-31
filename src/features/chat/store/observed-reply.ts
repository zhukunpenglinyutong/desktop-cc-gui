import type { Message } from "@/lib/ipc";
import { codexSourceOf } from "../codex-memory-citation";
import { isCompactSummaryRow } from "../internal-rows";
import { sameToolValue } from "./tool-patches";
import { appendAfterHistory } from "./message-order";

// A matching prefix is provisional until Codex identifies the item. Keep the
// original rows separate from display fields inherited from the saved copy.
const matches = new WeakMap<Message, { saved: Message; live: Message }>();

export function rememberReplyMatch(combined: Message, saved: Message, live: Message) {
  if (live.assistantItemKey && !saved.assistantItemKey) matches.set(combined, { saved, live });
}

export function observedReply(row: Message): Message | undefined {
  return matches.get(row)?.live;
}

export function patchReply(row: Message, fields: Partial<Message>): Message {
  const updated = { ...row, ...fields };
  const match = matches.get(row);
  if (match) matches.set(updated, { saved: match.saved, live: { ...match.live, ...fields } });
  return updated;
}

export function isReplySummary(row: Message) {
  return isCompactSummaryRow(row) || row.role === "context_summary";
}

export function sameReplyMetadata(saved: Message, incoming: Message): boolean {
  if (saved.assistantItemKey && incoming.assistantItemKey && saved.assistantItemKey !== incoming.assistantItemKey) return false;
  if (saved.assistantPhase && incoming.assistantPhase && saved.assistantPhase !== incoming.assistantPhase) return false;
  const source = codexSourceOf(saved);
  const other = codexSourceOf(incoming);
  return !source || !other || sameToolValue(source, other);
}

export function separateReply(
  messages: Message[], itemKey: string, phase?: string, citation?: Message["memoryCitation"],
): Message[] {
  for (let i = messages.length - 1; i >= 0; i--) {
    const row = messages[i];
    if (row.assistantItemKey !== itemKey) continue;
    const match = matches.get(row);
    if (!match) continue;
    const { saved, live } = match;
    if (sameReplyMetadata(saved, {
      ...live,
      ...(phase && { assistantPhase: phase }),
      ...(citation && { memoryCitation: citation }),
    })) continue;
    let end = i + 1;
    while (end < messages.length && isReplySummary(messages[end])) end++;
    const history = messages.slice(0, end);
    history[i] = { ...saved, seq: row.seq };
    return appendAfterHistory(history, [live, ...messages.slice(end)], patchReply);
  }
  return messages;
}
