import type { Message } from "@/lib/ipc";
import { displayMessageText } from "./codex-memory-citation";
import { isResumeNudgeRow } from "./internal-rows";

const CONTENT_RE = /[\p{L}\p{N}\p{Extended_Pictographic}]/u;

export function isProcessRole(role: string): role is "tool" | "thinking" | "context_summary" {
  return role === "tool" || role === "thinking" || role === "context_summary";
}

export function isPlaceholderMessage(message: Message, text = message.text): boolean {
  if (message.role !== "assistant") return false;
  if (message.assistantPhase === "final_answer" || message.assistantPhase === "partial_answer") {
    return !text.trim();
  }
  return !CONTENT_RE.test(text);
}

export function isTurnBoundary(message: Message, engine?: string): boolean {
  return message.role === "user" && (engine !== "codex" || !isResumeNudgeRow(message));
}

/** Return the last visible answer and optionally collect the commentary to fold.
 * Without an explicit final answer, the last visible assistant item stays open. */
export function classifyCodexTurn(messages: readonly Message[], start: number, end: number, folded?: Set<number>): number {
  let lastAssistant = -1;
  let lastAnswer = -1;
  let hasFinalAnswer = false;
  let laterProcess = false;
  for (let i = end - 1; i >= start; i--) {
    const message = messages[i];
    if (isProcessRole(message.role)) laterProcess = true;
    if (message.role !== "assistant" || isPlaceholderMessage(message, displayMessageText(message, "codex"))) continue;
    if (lastAssistant < 0) lastAssistant = i;
    const phase = message.assistantPhase;
    if (phase === "final_answer") hasFinalAnswer = true;
    if (phase === "commentary" || (!phase && laterProcess)) folded?.add(i);
    else if (lastAnswer < 0) lastAnswer = i;
  }
  if (hasFinalAnswer) return lastAnswer;
  folded?.delete(lastAssistant);
  return lastAssistant;
}

export function codexCommentaryIndices(messages: readonly Message[], streaming: boolean): Set<number> {
  const folded = new Set<number>();
  let start = 0;
  for (let end = 1; end <= messages.length; end++) {
    if (end < messages.length && !isTurnBoundary(messages[end], "codex")) continue;
    if (end < messages.length || !streaming) classifyCodexTurn(messages, start, end, folded);
    start = end;
  }
  return folded;
}
