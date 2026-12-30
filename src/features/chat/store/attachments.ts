import type { PastedTextAttachments } from "@/lib/ipc";

/**
 * Per-session composer attachments: the images waiting to be sent with the
 * next message of one conversation, plus their chip thumbnails.
 *
 * Keyed by sessionKey beside `drafts` for the same reason drafts are: one
 * ChatConversation instance serves every session the tab strip (and every
 * split pane) shows, so anything the user attached has to belong to the
 * conversation it was attached in — never to the component instance. The
 * hook used to hold this in local useState, which leaked A's chips into B.
 *
 * With no tab open the composer is still editable and writes to the unbound
 * key ("", like `UNBOUND_DRAFT_KEY`); startNewChat hands that slice to the
 * chat it opens.
 *
 * Leaf module: no store imports, so tabs / messaging / engine-events can
 * migrate and drop this state beside the drafts they already move, without a
 * runtime cycle back into the store.
 */

import { parseDraftSessionKey } from "./persistence";

/** Chip thumbnail plus the metadata shown beside it: a preview data URL, the
 *  display name, and pixel dimensions / byte size recovered from it. */
export interface AttachmentPreview {
  url: string;
  name: string;
  width?: number;
  height?: number;
  size?: number;
}

/** One session's pending attachments. `error` is the paste/import banner,
 *  scoped the same way: a rejection in session A must not paint session B. */
export interface ComposerAttachments {
  /** Original text for each converted mention still in the draft. */
  pastedTexts?: PastedTextAttachments;
  images: string[];
  previews: Record<string, AttachmentPreview>;
  error: string | null;
}

/** Path → attachments for every session that has attached (or failed to
 *  attach) something. Sessions absent from the map have no attachments. */
export type ComposerAttachmentsByKey = Record<string, ComposerAttachments>;

/** One session's attested-empty slice: the selector's stable answer for a
 *  session that has never attached anything (a fresh object per read would
 *  re-render every subscriber on every store write). */
export const EMPTY_ATTACHMENTS: ComposerAttachments = {
  images: [],
  previews: {},
  error: null,
};

/** Shared empty record: the store's initial value and the migration helper's
 *  "nothing to do" answer, so subscribers keep their reference. */
export const NO_COMPOSER_ATTACHMENTS: ComposerAttachmentsByKey = {};

/** True when a session slice carries nothing worth remembering: no images, no
 *  thumbnails, no banner. Such a slice is dropped from the map instead of
 *  stored, so the record only holds sessions that actually have attachments. */
export function isEmptyAttachments(value: ComposerAttachments | undefined): boolean {
  return (
    value === undefined ||
    (value.images.length === 0 &&
      Object.keys(value.previews).length === 0 &&
      Object.keys(value.pastedTexts ?? {}).length === 0 &&
      value.error === null)
  );
}

/**
 * Move one session's attachments to another key, exactly like drafts follow a
 * pending tab to its native id. The destination wins on a preview collision
 * (it is the conversation the user is looking at); images are concatenated
 * without duplicates. A same-key move leaves the record untouched.
 */
export function moveComposerAttachments(
  rec: ComposerAttachmentsByKey | undefined,
  fromKey: string,
  toKey: string,
): ComposerAttachmentsByKey {
  if (fromKey === toKey || !rec) return rec ?? NO_COMPOSER_ATTACHMENTS;
  const from = rec[fromKey];
  if (isEmptyAttachments(from)) return rec;
  const to = rec[toKey];
  const next = { ...rec };
  delete next[fromKey];
  if (!to) {
    next[toKey] = from;
    return next;
  }
  next[toKey] = mergeAttachments(to, from);
  return next;
}

/** Preserve the first list's order. Existing previews and errors win. */
export function mergeAttachments(to: ComposerAttachments, from: ComposerAttachments): ComposerAttachments {
  const images = [...to.images];
  const seen = new Set(images);
  for (const path of from.images) {
    if (seen.has(path)) continue;
    seen.add(path);
    images.push(path);
  }
  return {
    images,
    previews: { ...from.previews, ...to.previews },
    ...(from.pastedTexts || to.pastedTexts
      ? { pastedTexts: { ...from.pastedTexts, ...to.pastedTexts } }
      : {}),
    error: to.error ?? from.error,
  };
}

/** One key change of a conversation (pending tab → native id, engine
 *  retarget, the no-tab composer opening its first chat), numbered in the
 *  order the store applied it. */
export type ComposerAttachmentMove =
  | { from: string; to: string; seq: number }
  | { removed: ReadonlySet<string>; workspace?: string; seq: number };

/**
 * Recent key changes, kept for uploads still in flight. A paste or import
 * notes `seq` when it starts; when the file lands it replays only the moves
 * made after that point. Writing to the key captured at start is not enough:
 * the tab may have adopted its native id meanwhile, and the old pending key
 * then belongs to the next new chat (one pending tab per workspace + engine),
 * which would inherit the picture.
 */
export interface ComposerAttachmentMoves {
  seq: number;
  log: ComposerAttachmentMove[];
  /** Live text reservations follow key moves even when a batch exceeds the
   * image upload log. A reused key or a copied marker cannot claim a save. */
  pendingPastes?: ReadonlyMap<string, { key: string; id: symbol }>;
}

export const NO_ATTACHMENT_MOVES: ComposerAttachmentMoves = { seq: 0, log: [] };

/** A picker can stay open longer than the log. Never guess across a gap. */
const ATTACHMENT_MOVE_LOG_LIMIT = 32;

/** Only live operations need an owner. Keep the common no-paste path allocation-free. */
export function updatePasteOwners(
  moves: ComposerAttachmentMoves,
  nextKey: (key: string, pending: string) => string | null,
): ComposerAttachmentMoves {
  if (!moves.pendingPastes) return moves;
  let updated;
  for (const [pending, owner] of moves.pendingPastes) {
    const key = nextKey(owner.key, pending);
    if (key === owner.key) continue;
    updated ??= new Map(moves.pendingPastes);
    if (key === null) updated.delete(pending);
    else updated.set(pending, { ...owner, key });
  }
  return updated ? { ...moves, pendingPastes: updated.size ? updated : undefined } : moves;
}

/** Append fromKey → toKey to the move log (a same-key move is no move).
 *  Tolerates a missing log like moveComposerAttachments tolerates a missing
 *  record: engine-event tests drive the handlers with partial store shapes. */
export function recordAttachmentMove(
  moves: ComposerAttachmentMoves | undefined,
  fromKey: string,
  toKey: string,
): ComposerAttachmentMoves {
  const base = moves ?? NO_ATTACHMENT_MOVES;
  if (fromKey === toKey) return base;
  const seq = base.seq + 1;
  const log = [...base.log, { from: fromKey, to: toKey, seq }];
  const moved = updatePasteOwners(base, key => key === fromKey ? toKey : key);
  return { ...moved, seq, log: log.slice(-ATTACHMENT_MOVE_LOG_LIMIT) };
}

/** Where an upload that started under `key` at move `since` must land:
 *  follow, in order, each later move of the key it is currently on. */
export function resolveAttachmentKey(
  moves: ComposerAttachmentMoves | undefined,
  key: string,
  since: number,
): string | null {
  if (!moves) return key;
  if (since < moves.seq - moves.log.length) return null;
  let current = key;
  for (const move of moves.log) {
    if (move.seq <= since) continue;
    if ("removed" in move) {
      if (move.removed.has(current) ||
          (move.workspace !== undefined && parseDraftSessionKey(current)?.workspacePath === move.workspace)) return null;
    } else if (move.from === current) current = move.to;
  }
  return current;
}

/** The store slices a key change touches. */
export interface ComposerAttachmentState {
  composerAttachments: ComposerAttachmentsByKey;
  composerAttachmentMoves: ComposerAttachmentMoves;
}

/** Move a conversation's attachments to its new key and record the move —
 *  even when nothing has landed yet, so a picture still being saved follows
 *  the tab instead of waiting on the old key. */
export function moveComposerState(
  s: Partial<ComposerAttachmentState>,
  fromKey: string,
  toKey: string,
): ComposerAttachmentState {
  return {
    composerAttachments: moveComposerAttachments(s.composerAttachments, fromKey, toKey),
    composerAttachmentMoves: recordAttachmentMove(
      s.composerAttachmentMoves,
      fromKey,
      toKey,
    ),
  };
}

/** Drop attachments for keys whose sessions are gone (delete / archive /
 *  removed workspace). Keys not present keep their reference. */
export function withoutComposerAttachments(
  rec: ComposerAttachmentsByKey | undefined,
  keys: Iterable<string>,
): ComposerAttachmentsByKey {
  if (!rec) return NO_COMPOSER_ATTACHMENTS;
  let next = rec;
  for (const key of keys) {
    if (!(key in next)) continue;
    if (next === rec) next = { ...rec };
    delete next[key];
  }
  return next;
}

/** Retire even empty keys. The first attachment may still be in a file
 * picker or IPC when the session disappears. A whole batch is one event. */
export function dropComposerState(
  s: ComposerAttachmentState,
  keys: Iterable<string>,
  workspace?: string,
): ComposerAttachmentState {
  const removed = new Set(keys);
  const base = updatePasteOwners(s.composerAttachmentMoves, key =>
    removed.has(key) || (workspace !== undefined && parseDraftSessionKey(key)?.workspacePath === workspace)
      ? null : key);
  const seq = base.seq + 1;
  return {
    composerAttachments: withoutComposerAttachments(s.composerAttachments, removed),
    composerAttachmentMoves: removed.size || workspace !== undefined
      ? { ...base, seq, log: [...base.log, { removed, workspace, seq }].slice(-ATTACHMENT_MOVE_LOG_LIMIT) }
      : base,
  };
}
