import type { Message } from "@/lib/ipc";
import { findPlanMessage } from "./plan-review";
import { displayMessageText } from "../codex-memory-citation";
import { classifyCodexTurn, isTurnBoundary } from "../codex-turn";

/**
 * What a settled turn hands to its OS notification (src/lib/notifications.ts).
 * A turn is everything after the last user row: the rows before it belong to
 * earlier turns, whose leftovers must not speak for this one.
 */

/** Index of the current turn's first row (0 when no user row exists). */
function turnStart(messages: readonly Message[], engine?: string): number {
  for (let i = messages.length - 1; i >= 0; i--) {
    if (isTurnBoundary(messages[i], engine)) return i + 1;
  }
  return 0;
}

function turnReplyIndex(messages: readonly Message[], engine: string | undefined, keepUsage: boolean): number {
  const start = turnStart(messages, engine);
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
export function turnStatsIndex(messages: readonly Message[], engine: string): number {
  return turnReplyIndex(messages, engine, true);
}

export function turnReplyText(messages: readonly Message[], engine?: string): string {
  const index = turnReplyIndex(messages, engine, false);
  return index < 0 ? "" : displayMessageText(messages[index], engine);
}

/** Whether this turn ended on a card the user still has to act on: a
 *  question, a plan awaiting review, or a grant card nothing came after.
 *  notifyTurnComplete skips its own notice when that card's notice actually
 *  went out. */
export function turnAwaitsUser(messages: readonly Message[]): boolean {
  const start = turnStart(messages);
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
