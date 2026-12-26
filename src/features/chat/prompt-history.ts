/**
 * Prompt history for the chat composer: persists submitted prompts to
 * localStorage and powers ghost-text completion plus ArrowUp/ArrowDown
 * recall. Simplified port of desktop-cc-gui's useInputHistoryStore —
 * items are kept newest-last and per-text usage counts rank completion
 * candidates.
 */

import { readStoredBool, readStoredJson, writeStored } from "@/lib/storage";
import type { PastedTextAttachments } from "@/lib/ipc";

const ITEMS_KEY = "ccgui-next.promptHistory";
const COUNTS_KEY = "ccgui-next.promptHistoryCounts";
const ENABLED_KEY = "ccgui-next.promptHistoryEnabled";
const CHANGED_EVENT = "ccgui-next:prompt-history-changed";

const MAX_ITEMS = 200;
const MAX_TEXT_LENGTH = 300;

let cachedItems: string[] | null = null;
let cachedCounts: Record<string, number> | null = null;
// Recovery payloads stay in memory only: prompt history must never persist the
// potentially very large clipboard contents in localStorage.
const PASTE_MENTION_RE = /@(?:"[^"\r\n]*[\\/]pasted-texts[\\/]paste-[^"\r\n]+\.txt"|[^\s"]*[\\/]pasted-texts[\\/]paste-[^\s"]+\.txt)/g;
const pasteRecovery = new Map<string, PastedTextAttachments>();

function validateItems(value: unknown): string[] | null {
  if (!Array.isArray(value) || !value.every((v) => typeof v === "string")) return null;
  return value as string[];
}

function validateCounts(value: unknown): Record<string, number> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  if (!Object.values(value).every((v) => typeof v === "number")) return null;
  return value as Record<string, number>;
}

export function extractPasteMentions(text: string): string[] {
  PASTE_MENTION_RE.lastIndex = 0;
  const mentions: string[] = [];
  for (let match = PASTE_MENTION_RE.exec(text); match; match = PASTE_MENTION_RE.exec(text)) {
    mentions.push(match[0]);
  }
  PASTE_MENTION_RE.lastIndex = 0;
  return mentions;
}

function truncatePromptEntry(text: string): string {
  const trimmed = text.trim();
  if (trimmed.length <= MAX_TEXT_LENGTH) return trimmed;
  let limit = MAX_TEXT_LENGTH;
  PASTE_MENTION_RE.lastIndex = 0;
  for (let match = PASTE_MENTION_RE.exec(trimmed); match; match = PASTE_MENTION_RE.exec(trimmed)) {
    const start = match.index;
    const end = start + match[0].length;
    if (start < limit && end > limit) {
      limit = end;
      break;
    }
  }
  PASTE_MENTION_RE.lastIndex = 0;
  if (limit < trimmed.length && /[\uD800-\uDBFF]/.test(trimmed[limit - 1])) limit--;
  return trimmed.slice(0, limit).trimEnd();
}

function createPasteSnapshot(mention: string, attachment: unknown): PastedTextAttachments {
  return Object.fromEntries([[mention, structuredClone(attachment)]]) as PastedTextAttachments;
}

function prunePasteRecovery(items: string[]): void {
  const activeEntries = new Set(items);
  for (const entry of pasteRecovery.keys()) {
    if (!activeEntries.has(entry)) pasteRecovery.delete(entry);
  }
}

/** All recorded prompts, oldest first (newest is the last element). */
export function getPromptHistory(): string[] {
  if (!cachedItems) cachedItems = readStoredJson(ITEMS_KEY, validateItems) ?? [];
  return cachedItems;
}

/** Usage count per prompt text; ranks ghost-completion candidates. */
export function getPromptCounts(): Record<string, number> {
  if (!cachedCounts) cachedCounts = readStoredJson(COUNTS_KEY, validateCounts) ?? {};
  return cachedCounts;
}

export function recordPrompt(text: string, pastedTexts?: PastedTextAttachments): void {
  const entry = truncatePromptEntry(text);
  if (!entry) return;
  const items = getPromptHistory();
  const existing = items.indexOf(entry);
  if (existing !== -1) items.splice(existing, 1);
  items.push(entry);
  const entryMentions = new Set(extractPasteMentions(entry));
  if (entryMentions.size > 0) {
    const recoveredForEntry = {} as PastedTextAttachments;
    let hasAttachment = false;
    for (const mention of entryMentions) {
      const attachment =
        pastedTexts && Object.prototype.hasOwnProperty.call(pastedTexts, mention)
          ? pastedTexts[mention]
          : undefined;
      if (attachment !== undefined) {
        Object.assign(recoveredForEntry, createPasteSnapshot(mention, attachment));
        hasAttachment = true;
      }
    }
    if (hasAttachment) {
      pasteRecovery.set(entry, recoveredForEntry);
    } else {
      pasteRecovery.delete(entry);
    }
  }
  while (items.length > MAX_ITEMS) {
    items.shift();
  }
  prunePasteRecovery(items);
  const counts = getPromptCounts();
  counts[entry] = (counts[entry] ?? 0) + 1;
  writeStored(ITEMS_KEY, JSON.stringify(items));
  writeStored(COUNTS_KEY, JSON.stringify(counts));
  window.dispatchEvent(new CustomEvent(CHANGED_EVENT));
}

/** Runtime-only recovery for a recalled long-paste prompt. */
export function getPromptPasteRecovery(text: string): PastedTextAttachments | undefined {
  const entry = truncatePromptEntry(text);
  const snapshot = pasteRecovery.get(entry);
  return snapshot ? structuredClone(snapshot) : undefined;
}
/** Remove one entry (and its usage count). */
export function deletePrompt(text: string): void {
  const items = getPromptHistory();
  const index = items.indexOf(text);
  if (index === -1) return;
  items.splice(index, 1);
  prunePasteRecovery(items);
  const counts = getPromptCounts();
  delete counts[text];
  writeStored(ITEMS_KEY, JSON.stringify(items));
  writeStored(COUNTS_KEY, JSON.stringify(counts));
  window.dispatchEvent(new CustomEvent(CHANGED_EVENT));
}

/** Wipe all history and counts. */
export function clearPromptHistory(): void {
  cachedItems = [];
  cachedCounts = {};
  pasteRecovery.clear();
  writeStored(ITEMS_KEY, "[]");
  writeStored(COUNTS_KEY, "{}");
  window.dispatchEvent(new CustomEvent(CHANGED_EVENT));
}

/** Settings list: every prompt with its usage count, most-used first. */
export function getPromptHistoryWithCounts(): { text: string; count: number }[] {
  const counts = getPromptCounts();
  return getPromptHistory()
    .map((text) => ({ text, count: counts[text] ?? 1 }))
    .sort((a, b) => b.count - a.count);
}

/** Master switch for ghost completion + ArrowUp/ArrowDown recall. */
export function isPromptHistoryEnabled(): boolean {
  return readStoredBool(ENABLED_KEY, true);
}

export function setPromptHistoryEnabled(enabled: boolean): void {
  writeStored(ENABLED_KEY, enabled ? "1" : "0");
  window.dispatchEvent(new CustomEvent(CHANGED_EVENT));
}

/**
 * Subscribe to in-session history changes (fired synchronously by
 * recordPrompt). Returns an unsubscribe function.
 */
export function subscribePromptHistory(listener: () => void): () => void {
  window.addEventListener(CHANGED_EVENT, listener);
  return () => window.removeEventListener(CHANGED_EVENT, listener);
}

const INVISIBLE_CHARS_RE = /[\u200B-\u200D\uFEFF]/g;

/**
 * Best ghost completion for `query`: a history entry that starts with the
 * query (case-insensitive) and is longer than it, ranked by usage count
 * (desc) then shorter first. Returns the full entry, or null.
 */
export function findPromptCompletion(query: string, minQueryLength = 2): string | null {
  const clean = query.replace(INVISIBLE_CHARS_RE, "").trim();
  if (clean.length < minQueryLength) return null;
  const lower = clean.toLowerCase();
  const counts = getPromptCounts();
  let best: string | null = null;
  for (const item of getPromptHistory()) {
    if (item.length <= clean.length) continue;
    if (!item.toLowerCase().startsWith(lower)) continue;
    const count = counts[item] ?? 0;
    const bestCount = best !== null ? (counts[best] ?? 0) : -1;
    if (count > bestCount || (count === bestCount && best !== null && item.length < best.length)) {
      best = item;
    }
  }
  return best;
}
