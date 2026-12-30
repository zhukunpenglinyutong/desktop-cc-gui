import { newId } from "@/lib/id";
import { sessionKey, type ActiveSession } from "./persistence";
import { EMPTY_SESSION, type QueuedMessage } from "./stream";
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
  if (tab && composerSourceChanged(s, tab)) {
    set({ actionError: i18n.t("chat.sessionUnsentSourceChanged") });
    return;
  }
  return tab;
}

export function createDrainQueue(deps: MessagingDeps, sendPrompt: SendPrompt) {
  return function drainQueue(key: string, selected?: QueuedMessage, index = 0) {
    const session = deps.get().bySession[key];
    if (!session || session.streaming ||
        (!selected && (session.interrupted || session.queuePaused || session.deliveryUncertain))) return false;
    const item = session.queue[index];
    // A removal or reorder during Stop must never turn a click into a different send.
    if (!item || (selected && item !== selected)) return false;
    const tab = queueTab(deps, key);
    if (!tab) return false;
    // beginTurn removes this item only once it accepts the optimistic row.
    return sendPrompt(tab, item.text, item.images, { computerUse: item.computerUse }, item, !!selected);
  };
}

function createQueueEdits({ get, set }: MessagingDeps): Pick<
  ChatStore, "removeQueued" | "moveQueued" | "clearQueue"
> {
  return {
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
  drainQueue: ReturnType<typeof createDrainQueue>,
  interruptByKey: (key: string) => Promise<boolean>,
): Pick<ChatStore, "queueMessage" | "removeQueued" | "moveQueued" | "clearQueue" | "sendQueuedNow"> {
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

    /** Stop the running turn before sending the chosen item. Leave its
     * original position intact if either the stop or send is refused. */
    sendQueuedNow: async (id, key) => {
      const targetKey = resolveKey(key, get().active);
      if (!targetKey) return false;
      const session = get().bySession[targetKey];
      if (!session) return false;
      const index = session.queue.findIndex(entry => entry.id === id);
      if (index < 0 || !queueTab(deps, targetKey)) return false;
      const item = session.queue[index];
      if (session.streaming && !await interruptByKey(targetKey)) return false;
      const liveKey = get().bySession[targetKey]?.queue.includes(item) ? targetKey :
        Object.keys(get().bySession).find(k => get().bySession[k].queue.includes(item));
      if (!liveKey) return false;
      const current = get().bySession[liveKey];
      if (current.sendOwner !== session.sendOwner) return false;
      return drainQueue(liveKey, item, current.queue.findIndex(entry => entry === item && entry.id === id));
    },
  };
}
