import { newId } from "@/lib/id";
import { sameTab, sessionKey, type ActiveSession } from "./persistence";
import { EMPTY_SESSION, patchSession, resolveSessionProvider, type QueuedMessage } from "./stream";
import type { ChatStore } from "./types";
import type { MessagingDeps } from "./messaging";
import i18n from "@/lib/i18n";
import { effectivePermission } from "./permissions";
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

export function createQueuedEditActions(
  { get, set }: MessagingDeps,
  drainQueue: ReturnType<typeof createDrainQueue>,
): Pick<ChatStore, "editQueued" | "finishQueuedEdit" | "resolveFailedQueueItem"> {
  return {
    editQueued: (id, text, key, convert) => {
      const target = resolveKey(key, get().active);
      const queue = get().bySession[target]?.queue;
      if (!queue?.some(item => item.id === id)) return;
      patchSession(set, target, {
        queue: queue.map(item => item.id === id ? { ...item, editText: text, ...(convert === undefined ? {} : { convertToText: convert }) } : item),
      });
    },
    finishQueuedEdit: (id, save, key) => {
      const target = resolveKey(key, get().active);
      const session = get().bySession[target];
      const item = session?.queue.find(entry => entry.id === id);
      if (!item || item.editText === undefined) return;
      const { editText, waitingForEdit, convertToText, ...original } = item;
      if (save && !editText.trim() && !item.images.length) return;
      const converted = save && convertToText && original.computerUse;
      const updated = save ? {
        ...original, text: editText, ...(converted && { computerUse: false, blocked: false }),
      } : original;
      patchSession(set, target, {
        queue: session.queue.map(entry => entry.id === id ? updated : entry),
      });
      if ((waitingForEdit || (converted && original.blocked)) && !session.interrupted) drainQueue(target);
    },
    resolveFailedQueueItem: (key, id, restore) => {
      const session = get().bySession[key];
      const item = session?.failedQueue?.find(entry => entry.id === id);
      if (!item) return;
      patchSession(set, key, {
        failedQueue: session.failedQueue?.filter(entry => entry.id !== id),
        ...(restore ? { queue: [...session.queue, { ...item, manualOnly: true }] } : {}),
      });
    },
  };
}

/** 已经算好 key 的调用点直接用 key，没给就回退到激活会话。 */
export function resolveKey(key: string | undefined, active: ActiveSession | null): string {
  return key ?? keyOfTarget(null, active);
}

export type QueueSource = NonNullable<QueuedMessage["source"]>;
export interface QueueLaunch {
  item: QueuedMessage;
  source: QueueSource;
  valid: boolean;
  ready: () => boolean;
  check: () => boolean;
}

export type Launch = {
  pluginKey?: string;
  target: ActiveSession;
  discarded: boolean;
  revoked?: boolean;
  cancel?: () => void;
};

export function createQueueState({ get, set, queuePermissions }: MessagingDeps) {
  const launches = new Set<Launch>();
  const origins = new WeakMap<object, NonNullable<QueuedMessage["source"]>>();
  const preparing = new Map<string, QueuedMessage>();
  type StopRequest = { currentKey: () => string | null; source?: QueueSource; valid: boolean };
  const stops = new Set<StopRequest>();
  const checkingQueue = new Map<string, { source: QueueSource; valid: boolean }>();

  function pendingStop(key: string) {
    for (const stop of stops) if (stop.currentKey() === key) return stop;
  }

  function pauseQueue(key: string, changed: (source: QueueSource) => boolean) {
    const stop = pendingStop(key);
    if (stop?.source && changed(stop.source)) stop.valid = false;
    const checking = checkingQueue.get(key);
    if (checking && changed(checking.source)) checking.valid = false;
    const current = get().bySession[key]?.queue;
    if (!current?.length) return;
    let paused = false;
    const queue = current.map(item => {
      if (item.manualOnly || !item.source || !changed(item.source)) return item;
      paused = true;
      return { ...item, manualOnly: true };
    });
    if (paused) patchSession(set, key, { queue, error: i18n.t("chat.queuePaused") });
  }

  function sourcePermissions(tab: ActiveSession) {
    const { permission } = get();
    return queuePermissions?.(tab, permission) ?? { visible: permission, saved: permission };
  }

  function providerOf(tab: ActiveSession) {
    const state = get();
    const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
    return resolveSessionProvider(tab, state.bySession[key], state.providers[tab.engine]) ?? null;
  }

  function origin(tab: ActiveSession) {
    const { engine, workspacePath } = tab;
    const state = get();
    // Until the other window's change is visible, honor read-only in either
    // window and require both selections to agree on full access.
    const { visible, saved } = sourcePermissions(tab);
    const selected = visible === "manual" || saved === "bypass" ? visible : saved;
    return {
      engine, workspacePath, provider: providerOf(tab),
      permission: effectivePermission(state.engines, engine, selected),
    };
  }

  function sourceTab(key: string, source?: QueuedMessage["source"]) {
    const state = get();
    const candidates = state.openTabs.filter(t => sessionKey(t.engine, t.sessionId, t.workspacePath) === key);
    const tab = source
      ? candidates.find(t => t.engine === source.engine && t.workspacePath === source.workspacePath)
      : candidates.length === 1 ? candidates[0] : undefined;
    if (!tab || !source) return tab;
    if (source.provider !== undefined && providerOf(tab) !== source.provider) return;
    const { visible, saved } = sourcePermissions(tab);
    return saved === visible && effectivePermission(state.engines, tab.engine, saved) === source.permission
      ? tab : undefined;
  }

  return { launches, origins, preparing, stops, checkingQueue, pendingStop, pauseQueue, sourceTab, origin };
}

export type QueueState = ReturnType<typeof createQueueState>;

export function createDrainQueue({ get, set }: MessagingDeps, sendPrompt: SendPrompt, state: QueueState) {
  const { preparing, checkingQueue, sourceTab, origin } = state;
  /** After a turn ends, send the oldest queued message for that session. */
  return function drainQueue(key: string, confirmedItem?: QueuedMessage) {
    const s = get();
    const session = s.bySession[key];
    if (!session || session.streaming || session.interrupted || !session.queue.length || preparing.has(key)) return false;
    if (session.deliveryUncertain && !confirmedItem) return false;
    const [head, ...rest] = session.queue;
    if ((head.manualOnly && head !== confirmedItem) || head.blocked) return false;
    const tab = sourceTab(key, head.source);
    if (!tab) {
      patchSession(set, key, { queue: [{ ...head, manualOnly: true }, ...rest], error: i18n.t("chat.queuePaused") });
      return false;
    }
    if (head.editText !== undefined) {
      patchSession(set, key, { queue: [{ ...head, waitingForEdit: true }, ...rest] });
      return false;
    }
    preparing.set(key, head);
    const launch: QueueLaunch = {
      item: head, valid: true, source: head.source ?? origin(tab),
      check: () => launch.valid && !!sourceTab(key, launch.source),
      ready: () => {
        const current = get().bySession[key];
        if (preparing.get(key) !== head) return false;
        preparing.delete(key);
        if (!current || current.streaming || current.interrupted || current.queue[0] !== head) {
          if (current && current.queue[0] !== head) void drainQueue(key);
          return false;
        }
        if (launch.check()) return true;
        patchSession(set, key, { queue: [{ ...head, manualOnly: true }, ...current.queue.slice(1)], error: i18n.t("chat.queuePaused") });
        return false;
      },
    };
    checkingQueue.set(key, launch);
    return sendPrompt(tab, head.text, head.images, {
      computerUse: head.computerUse,
      queueLaunch: launch,
    }).catch(error => {
      const session = get().bySession[key];
      if (session?.queue[0] === head) patchSession(set, key, {
        error: String(error), queue: [{ ...head, manualOnly: true }, ...session.queue.slice(1)],
      });
      return false;
    }).finally(() => {
      if (preparing.get(key) === head) preparing.delete(key);
      if (checkingQueue.get(key) === launch) checkingQueue.delete(key);
    });
  };
}

function createQueueEdits(
  { get, set }: Pick<MessagingDeps, "get" | "set">,
  drainQueue: ReturnType<typeof createDrainQueue>,
): Pick<
  ChatStore, "removeQueued" | "moveQueued" | "clearQueue"
> {
  return {
    removeQueued: (id, key) => {
      const target = resolveKey(key, get().active);
      const session = get().bySession[target];
      if (!session) return;
      const head = session.queue[0];
      patchSession(set, target, {
        queue: session.queue.filter(item => item.id !== id),
        ...(head?.id === id && head.blocked ? { error: null } : {}),
      });
      if (head?.id === id && (head.blocked || head.manualOnly || head.waitingForEdit) && !session.interrupted) drainQueue(target);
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
  { get, set }: MessagingDeps,
  state: QueueState,
  drainQueue: ReturnType<typeof createDrainQueue>,
  stopTurn: (key: string, confirm: boolean, source?: QueueSource) => Promise<string | null>,
): Pick<ChatStore, "queueMessage" | "sendQueuedNow"> & ReturnType<typeof createQueueEdits> {
  const { origin, sourceTab, pendingStop, preparing } = state;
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
        const tab = s.openTabs.find(candidate =>
          sameTab(candidate, session.engine, session.sessionId, session.workspacePath)) ?? session;
        const item: QueuedMessage = {
          id: newId(), text, images, source: origin(tab), queuedAt: Date.now(),
          computerUse: options?.computerUse === true,
        };
        const prev = s.bySession[key] ?? EMPTY_SESSION;
        return {
          bySession: {
            ...s.bySession,
            [key]: {
              ...prev,
              queue: [
                ...prev.queue,
                item,
              ],
            },
          },
        };
      });
    },

    ...createQueueEdits({ get, set }, drainQueue),

    /** Jump the queue with one message. An engine takes one prompt at a time,
     *  so "now" means stopping the turn in flight; the row moves to the head
     *  and the stop's own park is lifted, so the exit drain sends this message
     *  instead of waiting the turn out. The rows behind it follow on the next
     *  settle. */
    sendQueuedNow: async (id, key) => {
      let targetKey = resolveKey(key, get().active);
      if (!targetKey || pendingStop(targetKey)) return false;
      const session = get().bySession[targetKey];
      const selected = session?.queue.find(entry => entry.id === id);
      if (!selected || !session || selected.editText !== undefined) return false;
      const tab = sourceTab(targetKey, selected.source);
      if (!tab) {
        patchSession(set, targetKey, { error: i18n.t("chat.queuePaused") });
        return false;
      }
      preparing.delete(targetKey);
      if (session.streaming) {
        const owner = await stopTurn(targetKey, true, selected.source ?? origin(tab));
        if (!owner) return false;
        targetKey = owner;
      }
      const current = get().bySession[targetKey];
      if (!current || !sourceTab(targetKey, selected.source)) return false;
      if (current.streaming || current.queue.find(entry => entry.id === id) !== selected) return false;
      // Local validation may have restored a cancelled prompt ahead of the original queue.
      const offset = current.queue.indexOf(session.queue[0]);
      if (offset < 0 || current.queue.slice(0, offset).some(item => !item.manualOnly) ||
          session.queue.some((item, index) => current.queue[index + offset] !== item)) return false;
      const { blocked, ...item } = selected;
      set((s) => {
        const prev = s.bySession[targetKey] ?? EMPTY_SESSION;
        return {
          bySession: {
            ...s.bySession,
            [targetKey]: {
              ...prev,
              queue: [item, ...prev.queue.filter((entry) => entry.id !== id)],
              interrupted: false, deliveryUncertain: false,
            },
          },
        };
      });
      return drainQueue(targetKey, item);
    },
  };
}
