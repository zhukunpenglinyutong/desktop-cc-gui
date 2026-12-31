import { en } from "@/i18n/en";
import { ko } from "@/i18n/ko";
import { zh } from "@/i18n/zh";
import type { Message } from "@/lib/ipc";

/** Supplemental input belongs to the running Codex turn. */
export function startsUserTurn(row: { role?: string; steerId?: string }): boolean {
  return row.role === "user" && !row.steerId;
}

/** The sending client inserts a user row. Other clients only receive the
 * run's output, whose turn identity survives tool pauses and history rebasing.
 * Cards and compaction summaries do not open a new turn. */
export function turnStartIndex(messages: readonly Message[], observedTurn?: number): number {
  for (let i = messages.length - 1; i >= 0; i--) {
    const row = messages[i];
    if (startsUserTurn(row)) return i + 1;
    if ((row.role === "assistant" || row.role === "thinking" || row.role === "tool") &&
        row.observedTurn !== observedTurn) return i + 1;
  }
  return 0;
}

/** The user row the host writes to run its own compaction. The timeline turns
 *  it into the grey curtain line instead of a bubble. */
export const COMPACT_COMMAND_TEXT = "/compact";

/** Role tag on a reloaded transcript's compaction summary row. Claude Code
 *  stamps its own `isCompactSummary`; Codex folds the summary turn onto its
 *  `compacted` record (`codex_import::Compaction`). Mirrors
 *  `COMPACT_SUMMARY_ROLE` in `src-tauri/src/history/extract.rs`; the two strings
 *  must stay identical. */
export const COMPACT_SUMMARY_ROLE = "__compact_summary__";

/** Nudge the footer sends after a threshold compaction. Identity for the
 *  renderer, so every shipped locale counts; the `Messages` type keeps the
 *  keys honest (a rename breaks the build, not the filter). */
const RESUME_TEXTS: readonly string[] = [
  zh.chat.autoCompactResume,
  en.chat.autoCompactResume,
  ko.chat.autoCompactResume,
];

/** True for the compaction command row. It stays visible — as one grey line —
 *  so a compaction remains traceable after it finished; the bubble it used to
 *  render as is what users flagged. */
export function isCompactCommandRow(
  message: Pick<Message, "role" | "text">,
): boolean {
  return message.role === "user" && message.text.trim() === COMPACT_COMMAND_TEXT;
}

/** True for the summary Claude Code writes after compacting, which a history
 *  reload parses back from the transcript. Identity is the CLI's role tag, not
 *  the body: older CLIs write no marker, and a user can paste the same header —
 *  neither may turn into, or vanish from, a bubble (issue #1603). */
export function isCompactSummaryRow(
  message: Pick<Message, "role">,
): boolean {
  return message.role === COMPACT_SUMMARY_ROLE;
}

/** True for the post-compaction nudge, which never renders: the reply it
 *  triggers is the visible part. History pages reload from the engine's
 *  transcript, where these rows carry no marker, so the texts are the
 *  identity; a re-sent nudge may carry a frozen agent block, hence the prefix
 *  test. */
export function isResumeNudgeRow(
  message: Pick<Message, "role" | "text">,
): boolean {
  if (message.role !== "user") return false;
  const text = message.text.trim();
  return RESUME_TEXTS.some((prefix) => text.startsWith(prefix));
}
