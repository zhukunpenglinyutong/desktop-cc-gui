import type { Message } from "@/lib/ipc";

// Standalone punctuation between tools (e.g. "·") has no bubble to carry a
// footer. Keep emoji-only answers, including those without letters or digits.
const CONTENT_RE = /[\p{L}\p{N}\p{Extended_Pictographic}]/u;

export function isVisibleAssistantReply(message: Pick<Message, "role" | "text">): boolean {
  return message.role === "assistant" && CONTENT_RE.test(message.text);
}
