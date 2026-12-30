import { dropComposerState, EMPTY_ATTACHMENTS } from "./attachments";
import { watchTab } from "./ownership";
import { watchSelectedBot } from "@/features/bots/selected-bot";
import { patchSession } from "./stream";
import { newId } from "@/lib/id";
import { sessionKey, type ActiveSession } from "./persistence";
import { EMPTY_SESSION } from "./stream";
import { composerSourceChanged, historyRoute } from "./session-utils";
import i18n from "@/lib/i18n";
import type { ChatStore } from "./types";
import type { MessagingDeps } from "./messaging";
import type { SendPrompt } from "./message-send";

/** 会话 key：调用方给了目标就用它，否则回退到当前激活会话。
 *  分屏后每个格子都有自己的输入框与队列，不能再无脑用全局 active。 */
export function keyOfTarget(
  target: ActiveSession | null | undefined,
  active: ActiveSession | null,
): string {
  const session = target ?? active;
  return session
    ? sessionKey(session.engine, session.sessionId, session.workspacePath)
    : "";
}

/** 已经算好 key 的调用点直接用 key，没给就回退到激活会话。 */
export function resolveKey(key: string | undefined, active: ActiveSession | null): string {
  return key ?? keyOfTarget(null, active);
}

/** Validate before stopping a running turn and again after the stop awaits IPC.
 * A queue belongs to the same source as its cached transcript. */
function queueTab({ get, set }: MessagingDeps, key: string) {
  const s = get();
  const tab = s.openTabs.find(t => sessionKey(t.engine, t.sessionId, t.workspacePath) === key);
  if (s.archivedSessionKeys[key]) return;
  if (tab && composerSourceChanged(s, tab)) {
    set({ actionError: i18n.t("chat.sessionUnsentSourceChanged") });
    return;
  }
  return tab;
}

export function createDrainQueue(deps: MessagingDeps, sendPrompt: SendPrompt, interruptByKey: (key: string) => Promise<void>) {
  const { get, set, subscribe } = deps;
  // Observe only keys with outstanding preparations. A head can be replaced
  // by a store update outside the queue actions, or leave and return during
  // the same Stop/preset await. Tail mutations preserve the head reference.
  type QueuePreparation = {
    generation: number;
    users: number;
    unsubscribe: () => void;
    drain?: symbol;
    waiting?: PromiseWithResolvers<void>;
  };
  const preparations = new Map<string, QueuePreparation>();
  function trackQueue(key: string) {
    const existing = preparations.get(key);
    if (existing) {
      existing.users++;
      return existing;
    }
    let head = get().bySession[key]?.queue[0];
    const entry: QueuePreparation = {
      generation: 0,
      users: 1,
      unsubscribe: subscribe(() => {
        const next = get().bySession[key]?.queue[0];
        if (next !== head) {
          head = next;
          entry.generation++;
          entry.waiting?.resolve();
        }
      }),
    };
    preparations.set(key, entry);
    return entry;
  }

  function invalidateQueuePreparation(key: string) {
    const entry = preparations.get(key);
    if (!entry) return;
    preparations.delete(key);
    entry.generation++;
    entry.unsubscribe();
    entry.waiting?.resolve();
  }

  /** Automatic drains only run when idle. Explicit requests keep their own
   * ownership across Stop and any earlier drain still resolving its preset. */
  async function drainQueue(key: string, expectedId?: string): Promise<boolean> {
    const s = get();
    const session = s.bySession[key];
    const head = session?.queue[0];
    if (!head || session.loading || s.forkingByKey[key]) return false;
    if (expectedId === undefined) {
      if (session.streaming || s.streamingByKey[key] || session.interrupted || session.deliveryUncertain ||
          preparations.get(key)?.drain) return false;
    } else if (head.id !== expectedId) return false;
    const tab = queueTab(deps, key);
    if (!tab) return false;
    const entry = trackQueue(key);
    if (expectedId !== undefined) {
      // A repeat click on the same object supersedes its earlier request too.
      entry.generation++;
      entry.waiting?.resolve();
    }
    const { generation } = entry;
    const owner = watchTab(key);
    const bot = watchSelectedBot(tab.workspacePath, tab.sessionId, tab.engine);
    const isCurrent = () => {
      const state = get();
      const current = state.bySession[key];
      return entry.generation === generation && owner.isCurrent() && bot.isCurrent()
        && current?.queue[0] === head && !current.loading && !current.streaming
        && !state.streamingByKey[key] && !state.forkingByKey[key]
        && queueTab(deps, key)?.workspacePath === tab.workspacePath;
    };
    const lock = Symbol();
    const unlock = () => {
      if (entry.drain === lock) {
        entry.drain = undefined;
        entry.waiting?.resolve();
      }
    };
    try {
      if (session.streaming || s.streamingByKey[key]) {
        try {
          await interruptByKey(key);
        } catch (error) {
          // The stop action has already surfaced the retryable failure.
          if (error instanceof Error && error.message === "run_stop_failed") return false;
          throw error;
        }
        if (!isCurrent()) return false;
      }
      if (entry.drain) {
        // Keep at most the latest explicit click behind a slow preset.
        entry.waiting?.resolve();
        const waiting = Promise.withResolvers<void>();
        entry.waiting = waiting;
        await waiting.promise;
        if (entry.waiting !== waiting) return false;
        entry.waiting = undefined;
      }
      if (entry.drain || !isCurrent()) return false;
      entry.drain = lock;
      return await sendPrompt(tab, head.text, head.images, {
        computerUse: head.computerUse,
        isCurrent,
        onAccepted: () => {
          // An early terminal event may drain the next item before IPC returns.
          unlock();
          const queue = get().bySession[key]?.queue;
          if (queue?.[0] === head) patchSession(set, key, { queue: queue.slice(1) });
        },
      }, head);
    } finally {
      unlock();
      bot.release();
      owner.release();
      if (--entry.users === 0 && preparations.get(key) === entry) invalidateQueuePreparation(key);
    }
  }
  return { drainQueue, invalidateQueuePreparation };
}

function createQueueEdits({ get, set }: MessagingDeps): Pick<
  ChatStore, "editQueued" | "removeQueued" | "moveQueued" | "clearQueue"
> {
  return {
    editQueued: (id, key) => {
      const state = get();
      const session = state.bySession[key];
      const item = session?.queue.find((row) => row.id === id);
      if (!item) return false;
      if (state.drafts[key] || state.composerAttachments[key]?.images.length) {
        state.setSessionError(key, i18n.t("chat.queuedEditDraftBusy"));
        return false;
      }
      // Replace the draft and retire its pending uploads in one transition.
      const { composerAttachments, composerAttachmentMoves } = dropComposerState(state, [key], undefined, { draftOnly: true });
      set({
        bySession: { ...state.bySession, [key]: { ...session, queue: session.queue.filter((row) => row !== item) } },
        drafts: { ...state.drafts, [key]: item.computerUse ? "/ccgui-cua " + item.text : item.text },
        composerAttachmentMoves,
        composerAttachments: item.images.length
          ? { ...composerAttachments, [key]: { ...EMPTY_ATTACHMENTS, images: item.images } }
          : composerAttachments,
      });
      return true;
    },

    removeQueued: (id, key) => {
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return;
      set((s) => {
        const prev = s.bySession[targetKey];
        if (!prev) return {};
        return {
          bySession: {
            ...s.bySession,
            [targetKey]: {
              ...prev,
              queue: prev.queue.filter((item) => item.id !== id),
            },
          },
        };
      });
    },
    /** Reorder one queued message a single step. The card paints newest
     *  first, so "up" walks the row toward the end of the send order (sent
     *  later) and "down" toward the head (sent sooner); a move past either
     *  end is a no-op. */
    moveQueued: (id, direction, key) => {
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return;
      set((s) => {
        const prev = s.bySession[targetKey];
        if (!prev) return {};
        const index = prev.queue.findIndex((item) => item.id === id);
        if (index < 0) return {};
        const target = direction === "up" ? index + 1 : index - 1;
        if (target < 0 || target >= prev.queue.length) return {};
        const queue = [...prev.queue];
        [queue[index], queue[target]] = [queue[target], queue[index]];
        return {
          bySession: {
            ...s.bySession,
            [targetKey]: { ...prev, queue },
          },
        };
      });
    },
    clearQueue: (key) => {
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return;
      set((s) => {
        const prev = s.bySession[targetKey];
        if (!prev || prev.queue.length === 0) return {};
        return {
          bySession: {
            ...s.bySession,
            [targetKey]: { ...prev, queue: [] },
          },
        };
      });
    },
  };
}

export function createQueueActions(
  deps: MessagingDeps,
  drainQueue: ReturnType<typeof createDrainQueue>["drainQueue"],
): Pick<ChatStore, "queueMessage" | "editQueued" | "removeQueued" | "moveQueued" | "clearQueue" | "sendQueuedNow"> {
  const { get, set } = deps;
  return {
    queueMessage: (text, images, options, target) => {
      const session = target === undefined ? get().active : target;
      if (!session || (!text.trim() && images.length === 0)) return;
      const key = sessionKey(
        session.engine,
        session.sessionId,
        session.workspacePath,
      );
      set((s) => {
        const prev = s.bySession[key] ?? EMPTY_SESSION;
        return {
          bySession: {
            ...s.bySession,
            [key]: {
              ...prev,
              historySource: prev.historySource ?? (session.sessionId
                ? historyRoute(s, session.engine, session.sessionId, session.workspacePath)
                : undefined),
              queue: [
                ...prev.queue,
                {
                  id: newId(),
                  text,
                  images,
                  queuedAt: Date.now(),
                  computerUse: options?.computerUse === true,
                },
              ],
            },
          },
        };
      });
    },

    ...createQueueEdits(deps),

    /** Promote synchronously. Stop and preset resolution must both
     * succeed before the promoted object can leave the queue. */
    sendQueuedNow: async (id, key) => {
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return false;
      const session = get().bySession[targetKey];
      if (!session || session.loading || get().forkingByKey[targetKey]) return false;
      const item = session.queue.find((entry) => entry.id === id);
      const tab = queueTab(deps, targetKey);
      if (!item || !tab) return false;
      // Capture the generation after promoting the chosen item, before Stop.
      const promoted = [item, ...session.queue.filter(entry => entry !== item)];
      patchSession(set, targetKey, { queue: promoted });
      const sent = await drainQueue(targetKey, id);
      // A different transcript cannot authorize reordering this queue.
      // Never roll back a later click or an intervening user edit.
      const latest = get();
      if (!sent && latest.bySession[targetKey]?.queue === promoted && composerSourceChanged(latest, tab)) {
        patchSession(set, targetKey, { queue: session.queue });
      }
      return sent;
    },
  };
}
