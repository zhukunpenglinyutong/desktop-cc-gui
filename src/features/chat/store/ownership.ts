import { parseDraftSessionKey, sameTab, sessionKey } from "./persistence";
import type { ChatStore } from "./types";

export interface OwnershipLease {
  isCurrent(): boolean;
  release(): void;
}

/** One identity per watched lifetime. A late release cannot retire a new
 * owner of the same key, and unwatched keys need no generation history. */
export function createOwnershipRegistry() {
  const owners = new Map<string, { watchers: number }>();
  function watch(key: string): OwnershipLease {
    const owner = owners.get(key) ?? { watchers: 0 };
    owners.set(key, owner);
    owner.watchers++;
    let released = false;
    return {
      isCurrent: () => !released && owners.get(key) === owner,
      release() {
        if (released) return;
        released = true;
        if (--owner.watchers === 0 && owners.get(key) === owner) owners.delete(key);
      },
    };
  }
  return {
    watch,
    invalidate: (key: string) => { owners.delete(key); },
    has: (key: string) => owners.has(key),
    keys: () => owners.keys(),
    count: () => owners.size,
  };
}

const tabs = createOwnershipRegistry();
const drafts = createOwnershipRegistry();
export const watchTab = tabs.watch;
export const watchDraft = drafts.watch;
export const invalidateTab = tabs.invalidate;
export const invalidateDraft = drafts.invalidate;

export function ownershipCountsForTests() {
  return { tabs: tabs.count(), drafts: drafts.count() };
}

function retire(key: string) {
  invalidateTab(key);
  invalidateDraft(key);
}

/** Observe the committed transition, including replacements made by fork,
 * archive and native-id adoption outside the tab actions. */
export function onOwnershipChange(state: ChatStore, prev: ChatStore) {
  if (!tabs.count() && !drafts.count()) return;
  if (state.openTabs !== prev.openTabs) {
    for (const tab of prev.openTabs) {
      const { engine, sessionId, workspacePath } = tab;
      const key = sessionKey(engine, sessionId, workspacePath);
      if (!tabs.has(key) && !drafts.has(key)) continue;
      if (!state.openTabs.some((next) => sameTab(next, engine, sessionId, workspacePath))) {
        retire(key);
      }
    }
  }
  const moves = state.composerAttachmentMoves;
  if (moves !== prev.composerAttachmentMoves) {
    for (const move of moves.log) {
      if (move.seq <= prev.composerAttachmentMoves.seq) continue;
      if ("removed" in move) {
        // Editing a queued row replaces the draft and its outstanding
        // uploads, but the tab still owns any unchanged queue head.
        for (const key of move.removed) {
          if (move.draftOnly) invalidateDraft(key);
          else retire(key);
        }
        if (move.workspace !== undefined) {
          for (const key of [...tabs.keys(), ...drafts.keys()]) {
            if (parseDraftSessionKey(key)?.workspacePath === move.workspace) retire(key);
          }
        }
      } else {
        retire(move.from);
        // Unbound input merges into the first tab without replacing it.
        if (move.from) retire(move.to);
      }
    }
  }
  if (state.drafts === prev.drafts && state.composerAttachments === prev.composerAttachments &&
      state.bySession === prev.bySession) return;
  for (const key of drafts.keys()) {
    const before = prev.bySession[key];
    const after = state.bySession[key];
    if (state.drafts[key] !== prev.drafts[key] ||
        state.composerAttachments[key]?.images !== prev.composerAttachments[key]?.images ||
        before?.continuation !== after?.continuation ||
        before?.rewindAttachments !== after?.rewindAttachments) {
      invalidateDraft(key);
    }
  }
}
