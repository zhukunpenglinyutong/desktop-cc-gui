import type { Message } from "@/lib/ipc";

interface PendingInteractions {
  question: { message: Message; count: number } | null;
  hasDirectoryGrant: boolean;
}

// Immutable histories can be shared by the monitor, composer and dock. A
// background update must neither rescan another tab nor retain old histories.
const byHistory = new WeakMap<Message[], PendingInteractions>();

/** Only for snapshots preserving every question and grant by reference.
 * Don't scan for a result nobody has requested yet. */
export function carryPendingInteractions(previous: Message[], next: Message[]) {
  const cached = byHistory.get(previous);
  if (cached) byHistory.set(next, cached);
}

export function pendingInteractions(messages: Message[]): PendingInteractions {
  const cached = byHistory.get(messages);
  if (cached) return cached;

  let question: PendingInteractions["question"] = null;
  let hasDirectoryGrant = false;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (message.role === "grant" && message.grant?.status === "pending" && message.path) {
      hasDirectoryGrant = true;
    }
    if (message.role !== "question" || message.question?.status !== "pending") continue;
    // The newest pending question selects the turn. Within that turn,
    // Tool approvals precede ordinary questions in arrival order.
    if (!question) {
      question = { message, count: message.question.permission ? 1 : 0 };
    } else if (message.question.permission && message.question.runId === question.message.question?.runId) {
      question.message = message;
      question.count++;
    }
  }
  const result = { question, hasDirectoryGrant };
  byHistory.set(messages, result);
  return result;
}
