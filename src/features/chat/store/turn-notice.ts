import type { Message } from "@/lib/ipc";
import { findPlanMessage } from "./plan-review";
import { displayMessageText } from "../codex-memory-citation";
import { classifyCodexTurn } from "../codex-turn";

function turnReplyIndex(messages: readonly Message[], start: number, engine: string, keepUsage: boolean): number {
  if (engine === "codex") {
    const visible = classifyCodexTurn(messages, start, messages.length);
    if (visible >= 0 || !keepUsage) return visible;
  }
  for (let i = messages.length - 1; i >= start; i--) {
    const m = messages[i];
    if (m.role === "assistant" && (keepUsage || m.text.trim())) return i;
  }
  return -1;
}

/** A turn with only a placeholder still owns its accounting record. */
export function turnStatsIndex(messages: readonly Message[], start: number, engine: string): number {
  return turnReplyIndex(messages, start, engine, true);
}

export function turnReplyText(messages: readonly Message[], start: number, engine: string): string {
  const index = turnReplyIndex(messages, start, engine, false);
  return index < 0 ? "" : displayMessageText(messages[index], engine);
}

/** Whether this turn ended on a card the user still has to act on: a
 *  question, a plan awaiting review, or a grant card nothing came after.
 *  notifyTurnComplete skips its own notice when that card's notice actually
 *  went out. */
export function turnAwaitsUser(messages: readonly Message[], start: number): boolean {
  for (let i = start; i < messages.length; i++) {
    const m = messages[i];
    if (m.role === "question" && m.question?.status === "pending") return true;
    if (m.planReview?.status === "awaiting_review") return true;
  }
  return endsOnPendingGrant(messages, start);
}

/** A denial does not stop the turn: the CLI works around it and keeps going,
 *  so a grant card followed by more output says nothing about the end. Only
 *  the trailing grant cards count, e.g. Claude's stdio denials, which surface
 *  on the result line right before done. */
function endsOnPendingGrant(messages: readonly Message[], start: number): boolean {
  for (let i = messages.length - 1; i >= start && messages[i].role === "grant"; i--) {
    if (messages[i].grant?.status === "pending") return true;
  }
  return false;
}

/** Status of one plan revision's card, or undefined before it is rendered. */
export function planRevisionStatus(
  messages: readonly Message[],
  planId: string,
  revision: number,
): string | undefined {
  const index = findPlanMessage(messages as Message[], planId, revision);
  return index >= 0 ? messages[index].planReview?.status : undefined;
}
