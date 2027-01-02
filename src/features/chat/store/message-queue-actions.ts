import { newId } from "@/lib/id";
import { sameTab, sessionKey, type ActiveSession } from "./persistence";
import { EMPTY_SESSION, patchSession, resolveSessionProvider, type QueuedMessage } from "./stream";
import { composerSourceChanged, historyRoute } from "./session-utils";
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
    editQueued: (id, text, key, convert, pane) => {
      const target = resolveKey(key, get().active);
      const queue = get().bySession[target]?.queue;
      if (!queue?.some(item => item.id === id && ownsQueueItem(get(), target, item, pane))) return;
      patchSession(set, target, {
        queue: queue.map(item => item.id === id ? { ...item, editText: text, ...(convert === undefined ? {} : { convertToText: convert }) } : item),
      });
    },
    finishQueuedEdit: (id, save, key, pane) => {
      const target = resolveKey(key, get().active);
      const session = get().bySession[target];
      const item = session?.queue.find(entry => entry.id === id);
      if (!item || item.editText === undefined || !ownsQueueItem(get(), target, item, pane)) return;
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
    resolveFailedQueueItem: (key, id, restore, pane) => {
      const session = get().bySession[key];
      const item = session?.failedQueue?.find(entry => entry.id === id);
      if (!item || !ownsQueueItem(get(), key, item, pane)) return;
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

function ownsQueueItem(state: ChatStore, key: string, item: QueuedMessage, pane?: ActiveSession) {
  const candidates = state.openTabs.filter(tab => keyOfTarget(tab, null) === key);
  const tab = pane ?? (keyOfTarget(state.active, null) === key ? state.active : undefined)
    ?? (candidates.length === 1 ? candidates[0] : undefined);
  if (!tab) return !pane && !candidates.length && !item.source;
  if (keyOfTarget(tab, null) !== key) return false;
  if (pane && !candidates.some(t => sameTab(t, pane.engine, pane.sessionId, pane.workspacePath))) return false;
  return item.source ? item.source.engine === tab.engine && item.source.workspacePath === tab.workspacePath
    : candidates.length <= 1;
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
  cleanup?: () => void;
  target: ActiveSession;
  discarded: boolean;
  revoked?: boolean;
  cancel?: () => void;
};

export function createQueueState({ get, set, queuePermissions, reservedInputs }: MessagingDeps) {
  const launches = new Set<Launch>();
  const resolvingBots = new Set<string>();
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
    const session = get().bySession[key];
    if (!session?.queue.length) return;
    const current = session.queue;
    const reserved = reservedInputs?.(session);
    let paused = false;
    const queue = current.map(item => {
      if (!item.source || (item.manualOnly && !reserved?.includes(item)) || !changed(item.source)) return item;
      paused = true;
      return { ...item, manualOnly: true };
    });
    if (paused) patchSession(set, key, {
      queue,
      ...(!get().bySession[key]?.deliveryUncertain && { error: i18n.t("chat.queuePaused") }),
    });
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
    const { visible, saved, revision } = sourcePermissions(tab);
    const selected = visible === "manual" || saved === "manual" ? "manual"
      : visible === "plan" || saved === "plan" ? "plan"
      : saved === "bypass" ? visible : saved;
    return {
      engine, workspacePath, provider: providerOf(tab), revision,
      permission: effectivePermission(state.engines, engine, selected),
    };
  }

  function sourceTab(key: string, source?: QueuedMessage["source"], selectionOnly = false) {
    const state = get();
    const candidates = state.openTabs.filter(t => sessionKey(t.engine, t.sessionId, t.workspacePath) === key);
    const tab = source
      ? candidates.find(t => t.engine === source.engine && t.workspacePath === source.workspacePath)
      : candidates.length === 1 ? candidates[0] : undefined;
    if (tab && !selectionOnly && composerSourceChanged(state, tab)) return;
    if (!tab || !source) return tab;
    if (source.provider !== undefined && providerOf(tab) !== source.provider) return;
    const { visible, saved, revision } = sourcePermissions(tab);
    if (source.revision !== undefined && source.revision !== revision) return;
    return saved === visible && effectivePermission(state.engines, tab.engine, saved) === source.permission
      ? tab : undefined;
  }

  function historyChanged(key: string, source?: QueueSource) {
    const tab = get().openTabs.find(candidate => keyOfTarget(candidate, null) === key &&
      (!source || source.workspacePath === candidate.workspacePath));
    if (!tab || !composerSourceChanged(get(), tab)) return false;
    set({ actionError: i18n.t("chat.sessionUnsentSourceChanged") });
    return true;
  }

  return { launches, resolvingBots, origins, preparing, stops, checkingQueue, pendingStop, pauseQueue, sourceTab, historyChanged, origin };
}

export type QueueState = ReturnType<typeof createQueueState>;

export function createDrainQueue({ get, set, hasPendingInput }: MessagingDeps, sendPrompt: SendPrompt, state: QueueState) {
  const { preparing, checkingQueue, sourceTab, origin } = state;
  /** After a turn ends, send the oldest queued message for that session. */
  return function drainQueue(key: string, confirmedItem?: QueuedMessage) {
    const s = get();
    const session = s.bySession[key];
    if (!session || session.streaming || session.interrupted || !session.queue.length || preparing.has(key) || state.resolvingBots.has(key)) return false;
    if (!confirmedItem && (session.deliveryUncertain || hasPendingInput?.(session))) return false;
    const [head, ...rest] = session.queue;
    if ((head.manualOnly && head !== confirmedItem) || head.blocked) return false;
    if (state.historyChanged(key, head.source)) return false;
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
  { get, set, reservedInputs }: Pick<MessagingDeps, "get" | "set" | "reservedInputs">,
  drainQueue: ReturnType<typeof createDrainQueue>,
): Pick<
  ChatStore, "removeQueued" | "moveQueued" | "clearQueue"
> {
  function update(key: string, queue: QueuedMessage[]) {
    const session = get().bySession[key];
    if (!session || (queue.length === session.queue.length && queue.every((item, i) => item === session.queue[i]))) return;
    const head = session.queue[0];
    const unblocked = head !== queue[0] && (head?.blocked || head?.manualOnly || head?.waitingForEdit);
    const clearPause = !queue[0]?.manualOnly && session.error === i18n.t("chat.queuePaused");
    patchSession(set, key, {
      queue,
      ...(!session.deliveryUncertain && (clearPause || (head?.blocked && unblocked)) && { error: null }),
    });
    if (unblocked && !session.interrupted) void drainQueue(key);
  }

  return {
    removeQueued: (id, key, pane) => {
      const target = resolveKey(key, get().active);
      const session = get().bySession[target];
      if (!session) return;
      update(target, session.queue.filter(item => item.id !== id || !ownsQueueItem(get(), target, item, pane)));
    },
    moveQueued: (id, direction, key, pane) => {
      const targetKey = resolveKey(key, get().active);
      const prev = get().bySession[targetKey];
      if (!prev) return;
      const index = prev.queue.findIndex(item => item.id === id);
      const reserved = reservedInputs?.(prev);
      const visible = (item: QueuedMessage) => !reserved?.includes(item) && ownsQueueItem(get(), targetKey, item, pane);
      if (index < 0 || !visible(prev.queue[index])) return;
      const step = direction === "up" ? 1 : -1;
      let target = index + step;
      while (prev.queue[target] && !visible(prev.queue[target])) target += step;
      if (!prev.queue[target]) return;
      const queue = [...prev.queue];
      [queue[index], queue[target]] = [queue[target], queue[index]];
      update(targetKey, queue);
    },
    clearQueue: (key, pane) => {
      const target = resolveKey(key, get().active);
      const session = get().bySession[target];
      if (!session) return;
      const reserved = reservedInputs?.(session);
      update(target, session.queue.filter(item => reserved?.includes(item) || !ownsQueueItem(get(), target, item, pane)));
    },
  };
}

export function createQueueActions(
  { get, set, reservedInputs }: MessagingDeps,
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
              historySource: prev.historySource ?? (session.sessionId
                ? historyRoute(s, session.engine, session.sessionId, session.workspacePath)
                : undefined),
              queue: [
                ...prev.queue,
                item,
              ],
            },
          },
        };
      });
    },

    ...createQueueEdits({ get, set, reservedInputs }, drainQueue),

    /** Stop the running turn before sending the chosen item. Leave its
     * original position intact if either the stop or send is refused. */
    sendQueuedNow: async (id, key, pane) => {
      let targetKey = resolveKey(key, get().active);
      if (!targetKey || pendingStop(targetKey) || state.resolvingBots.has(targetKey)) return false;
      const session = get().bySession[targetKey];
      const selected = session?.queue.find(entry => entry.id === id);
      if (!selected || !session || reservedInputs?.(session)?.includes(selected) || selected.editText !== undefined || !ownsQueueItem(get(), targetKey, selected, pane)) return false;
      // A manual retry can acknowledge a previous permission change. Check the
      // current revision again after Stop, before accepting the replacement.
      if (state.historyChanged(targetKey, selected.source)) return false;
      const tab = sourceTab(targetKey, selected.source && { ...selected.source, revision: undefined });
      if (!tab) {
        patchSession(set, targetKey, { error: i18n.t("chat.queuePaused") });
        return false;
      }
      const confirmed = origin(tab);
      preparing.delete(targetKey);
      if (session.streaming) {
        const owner = await stopTurn(targetKey, true, confirmed);
        if (!owner) return false;
        targetKey = owner;
      }
      const current = get().bySession[targetKey];
      if (!current || state.historyChanged(targetKey, confirmed) || !sourceTab(targetKey, confirmed)) return false;
      if (current.streaming || current.queue.find(entry => entry.id === id) !== selected) return false;
      // Local validation may have restored a cancelled prompt ahead of the original queue.
      const offset = current.queue.indexOf(session.queue[0]);
      if (offset < 0 || current.queue.slice(0, offset).some(item => !item.manualOnly) ||
          session.queue.some((item, index) => current.queue[index + offset] !== item)) return false;
      const { blocked, ...retry } = selected;
      const item = { ...retry, source: confirmed };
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
