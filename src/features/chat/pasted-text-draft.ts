import {
  createPastedText,
  pastePadding,
  pastedTextMention,
  plainPastedText,
  registerIssuedPastedTextMention,
} from "@/components/application/ai-chat/pasted-text-mention";
import { ipc, type PastedTextAttachments } from "@/lib/ipc";
import { pasteMentionMatches } from "./prompt-history";
import { sessionKey, useChatStore } from "./store";
import { EMPTY_ATTACHMENTS, updatePasteOwners } from "./store/attachments";
import { canAttachPastedText } from "./store/permissions";

function pasteSpan(
  text: string,
  at: number,
  mention: string,
  paste: PastedTextAttachments[string],
) {
  const { left, right } = pastePadding(mention, paste);
  const start = left && text[at - 1] === " " ? at - 1 : at;
  let end = at + mention.length;
  if (right && text[end] === " ") end++;
  return { start, end };
}

/** Undo only the separators this paste generated, even after history trimming. */
export function restorePastedText(text: string, mention: string, paste: PastedTextAttachments[string]): string {
  const at = text.indexOf(mention);
  if (at < 0) return text;
  const { start, end } = pasteSpan(text, at, mention, paste);
  return text.slice(0, start) + plainPastedText(paste.original) + text.slice(end);
}

/** Remote recall expands the original draft once, never the recovered clipboard bytes. */
export function restorePastedDraft(text: string, pastes: PastedTextAttachments): string {
  const parts: string[] = [];
  let offset = 0;
  for (const match of pasteMentionMatches(text, pastes)) {
    const paste = pastes[match[0]];
    const { start, end } = pasteSpan(text, match.index, match[0], paste);
    parts.push(text.slice(offset, start), plainPastedText(paste.original));
    offset = end;
  }
  return parts.join("") + text.slice(offset);
}

/** Reserve this exact marker until the save is applied, cancelled or deleted. */
export async function savePastedTextForDraft(
  draftKey: string,
  pending: string,
  text: string,
  applyWhenReady: (apply: () => void) => void,
): Promise<void> {
  const { drafts, composerAttachmentMoves: moves } = useChatStore.getState();
  if (!drafts[draftKey]?.includes(pending) || moves.pendingPastes?.has(pending)) return;
  const id = Symbol();
  const pendingPastes = new Map(moves.pendingPastes);
  pendingPastes.set(pending, { key: draftKey, id });
  useChatStore.setState({ composerAttachmentMoves: { ...moves, pendingPastes } });

  const initial = useChatStore.getState();
  if (initial.composerAttachmentMoves.pendingPastes?.get(pending)?.id !== id) return;
  // A split pane's tab need not be the globally focused tab. Recheck its
  // live workspace and engine after the placeholder input was processed.
  const matches = (tab: NonNullable<typeof initial.active>) =>
    sessionKey(tab.engine, tab.sessionId, tab.workspacePath) === draftKey;
  const tab = initial.active && matches(initial.active) ? initial.active : initial.openTabs.find(matches);
  let mention: string | null = null;
  if (tab && canAttachPastedText(initial.engines, tab, initial.permission, initial.workspaces)) {
    try {
      mention = pastedTextMention(await ipc.savePastedText(text));
    } catch {
      // Failed saves fall back to literal text at the reserved position.
    }
  }

  // Check again inside the callback: composition can defer it past an ID
  // adoption, a deletion, or a second paste that reuses the same draft key.
  if (useChatStore.getState().composerAttachmentMoves.pendingPastes?.get(pending)?.id !== id) return;
  applyWhenReady(() => useChatStore.setState((state) => {
    const owner = state.composerAttachmentMoves.pendingPastes?.get(pending);
    if (owner?.id !== id) return state;
    const { key } = owner;
    const composerAttachmentMoves = updatePasteOwners(state.composerAttachmentMoves,
      (key, marker) => marker === pending ? null : key);
    const draft = state.drafts[key] ?? "";
    const start = draft.indexOf(pending);
    if (start < 0) return { composerAttachmentMoves };
    const before = draft.slice(0, start);
    const after = draft.slice(start + pending.length);
    if (!mention || after.includes(pending)) {
      // Multiple copies inside the owner cannot identify a single chip.
      // Restore the clipboard once and retire all copies of this reservation.
      return {
        composerAttachmentMoves,
        drafts: { ...state.drafts, [key]: before + plainPastedText(text) + after.replaceAll(pending, "") },
      };
    }

    registerIssuedPastedTextMention(mention);
    const paste = createPastedText(mention, text, { left: /\S$/.test(before), right: !/^\s/.test(after) });
    const current = state.composerAttachments[key] ?? EMPTY_ATTACHMENTS;
    const pastedTexts = { ...current.pastedTexts, [mention]: paste };
    return {
      composerAttachmentMoves,
      drafts: { ...state.drafts, [key]: before + paste.inserted + after },
      composerAttachments: { ...state.composerAttachments, [key]: { ...current, pastedTexts } },
    };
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
