import { pastedTextMention, plainPastedText } from "@/components/application/ai-chat/pasted-text-mention";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "./store";
import { EMPTY_ATTACHMENTS, resolveAttachmentKey } from "./store/attachments";

/** Only replace the chip reserved by this paste. Drafts survive tab switches
 * and follow the same key moves as image attachments. */
export async function savePastedTextForDraft(
  sessionKey: string,
  pending: string,
  text: string,
  applyWhenReady: (apply: () => void) => void,
): Promise<void> {
  const since = useChatStore.getState().composerAttachmentMoves.seq;
  let mention: string | null;
  try {
    mention = pastedTextMention(await ipc.savePastedText(text));
  } catch {
    mention = null;
  }

  applyWhenReady(() => useChatStore.setState((state) => {
    const key = resolveAttachmentKey(state.composerAttachmentMoves, sessionKey, since);
    if (key === null) return state;
    const draft = state.drafts[key] ?? "";
    const start = draft.indexOf(pending);
    if (start < 0) return state;

    const before = draft.slice(0, start);
    const after = draft.slice(start + pending.length);
    const inserted = mention
      ? (/\S$/.test(before) ? " " : "") + mention + (/^\s/.test(after) ? "" : " ")
      : plainPastedText(text);
    const drafts = { ...state.drafts, [key]: before + inserted + after };
    if (!mention) return { drafts };

    const current = state.composerAttachments[key] ?? EMPTY_ATTACHMENTS;
    const pastedTexts = { ...current.pastedTexts, [mention]: { inserted, original: text } };
    return { drafts, composerAttachments: { ...state.composerAttachments, [key]: { ...current, pastedTexts } } };
  }));
}

/** Keep the caret on the same side of a replaced paste chip. */
export function caretAfterPasteEdit(previous: string, next: string, caret: number): number {
  let start = 0;
  let end = previous.length;
  let nextEnd = next.length;
  while (start < end && start < nextEnd && previous[start] === next[start]) start++;
  while (end > start && nextEnd > start && previous[end - 1] === next[nextEnd - 1]) {
    end--;
    nextEnd--;
  }
  if (caret <= start) return caret;
  return caret >= end ? caret + nextEnd - end : nextEnd;
}
