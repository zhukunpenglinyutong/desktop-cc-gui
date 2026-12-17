import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { writeStored } from "@/lib/storage";
import {
  PERMISSION_PREF_KEY,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import { patchSession } from "./stream";
import { notifyCliConfigChanged } from "@/features/settings/providers";
import { persistSettings, persistSettingsStrict } from "./settings-persist";
import type { ChatStore } from "./types";
import type { StoreGet, StoreSet } from "./context";

/**
 * Preference actions: composer permission, service tiers, per-engine
 * model/effort/provider picks, and the small settings-backed toggles
 * (thread limit, send shortcut, thinking auto-collapse, 宽幕布).
 */

export interface PreferenceDeps {
  set: StoreSet;
  get: StoreGet;
  stampActiveTab: (patch: Partial<ActiveSession>) => void;
  patchTab: (
    engine: string,
    sessionId: string | null,
    workspacePath: string,
    patch: Partial<ActiveSession>,
  ) => void;
}

export function createPreferenceActions(
  deps: PreferenceDeps,
): Pick<
  ChatStore,
  | "setPermission"
  | "setOmpServiceTier"
  | "setCodexServiceTier"
  | "setEffort"
  | "setModel"
  | "setProvider"
  | "setModelChannel"
  | "pinModels"
  | "setThreadLimit"
  | "setSendShortcut"
  | "setThinkingAutoCollapse"
  | "setAlwaysShowReplyDetails"
  | "setWideLayout"
> {
  const { set, get, stampActiveTab, patchTab } = deps;

  // Model+channel saves are two-part writes. Keep one queue per target so a
  // later pick cannot be overtaken by an earlier slow receipt, and retain the
  // projection order per tab and per pending engine so stale completions can
  // update neither a newer pick nor a tab the user switched to.
  const selectionQueues = new Map<string, Promise<void>>();
  const selectionOrders = new Map<string, number>();
  const committedSelections = new Map<
    string,
    { model: string; providerId: string }
  >();
  const rememberSessionSelection = async (
    engine: string,
    sessionId: string,
    model: string,
    providerId: string,
  ) => {
    if (typeof ipc.rememberSessionSelection === "function") {
      await ipc.rememberSessionSelection(
        engine,
        sessionId,
        model || null,
        providerId,
      );
      return;
    }
    await ipc.rememberSessionProvider(engine, sessionId, providerId);
    if (model) await ipc.rememberSessionModel(engine, sessionId, model);
  };
  const restoreCommitted = (
    key: string,
    sessionScoped: boolean,
    engine: string,
    sessionId: string | null,
    workspacePath: string,
  ) => {
    const committed = committedSelections.get(key);
    if (!committed) return;
    if (sessionScoped && sessionId) {
      const sessionKeyValue = sessionKey(engine, sessionId, workspacePath);
      patchSession(set, sessionKeyValue, {
        activeProvider: committed.providerId,
        requestedModel: committed.model || null,
      });
      patchTab(engine, sessionId, workspacePath, {
        provider: undefined,
        model: committed.model || undefined,
      });
      return;
    }
    const models = { ...get().models };
    if (committed.model) models[engine] = committed.model;
    else delete models[engine];
    set({
      models,
      providers: { ...get().providers, [engine]: committed.providerId },
    });
  };
  const nextOrder = (key: string): number => {
    const order = (selectionOrders.get(key) ?? 0) + 1;
    selectionOrders.set(key, order);
    return order;
  };
  const enqueueSelection = <T,>(
    key: string,
    task: () => Promise<T>,
  ): Promise<T> => {
    const previous = selectionQueues.get(key);
    let tail!: Promise<void>;
    const execute = async (): Promise<T> => {
      try {
        return await task();
      } finally {
        // Delete before the returned promise settles so an awaited save
        // leaves no stale queue entry for the next selection.
        if (selectionQueues.get(key) === tail) {
          selectionQueues.delete(key);
          committedSelections.delete(key);
        }
      }
    };
    // Start the first write immediately (same synchronous entry as the old
    // async action); only a real in-flight save defers the next one.
    const result = previous ? previous.then(execute, execute) : execute();
    tail = result.then(
      () => undefined,
      () => undefined,
    );
    selectionQueues.set(key, tail);
    return result;
  };

  const applyModelChoice = async (engine: string, model: string) => {
    const active = get().active;
    // Model choice is a property of the CONVERSATION: picking one inside a
    // session must not rewrite the engine-wide default, or a second session
    // of the same CLI would silently switch models with it. Only a pending
    // "new chat" tab (no session yet) edits the default — that tab is where
    // the next conversation's starting choice is made.
    if (!active || active.sessionId === null) {
      const models = { ...get().models };
      if (model) models[engine] = model;
      else delete models[engine];
      set({ models });
      await persistSettings((settings) => {
        const defaultModels = { ...settings.defaultModels };
        if (model) defaultModels[engine] = model;
        else delete defaultModels[engine];
        return { defaultModels };
      });
    }
    if (active?.engine === engine) {
      // Empty = "CLI default": clear the tab override so the session falls
      // back to its own history/model default again.
      stampActiveTab({ model: model || undefined });
    }
  };

  const persistProviderChoice = async (engine: string, providerId: string) => {
    const active = get().active;
    if (active?.engine === engine && active.sessionId) {
      await ipc.rememberSessionProvider(engine, active.sessionId, providerId);
      const key = sessionKey(engine, active.sessionId, active.workspacePath);
      patchSession(set, key, { activeProvider: providerId });
      if (get().active === active) stampActiveTab({ provider: undefined });
    } else {
      await ipc.setCurrentProvider(engine, providerId);
      set({ providers: { ...get().providers, [engine]: providerId } });
      if (get().active === active && active?.engine === engine) {
        stampActiveTab({ provider: providerId || undefined });
      }
      notifyCliConfigChanged();
    }
  };

  return {
    setPermission: (permission) => {
      writeStored(PERMISSION_PREF_KEY, permission);
      set({ permission });
    },
    setOmpServiceTier: async (tier) => {
      const settings = await ipc.getAppSettings();
      await ipc.updateAppSettings({ ...settings, ompOpenaiServiceTier: tier });
      set({ ompServiceTier: tier });
    },
    setCodexServiceTier: async (tier) => {
      const settings = await ipc.getAppSettings();
      await ipc.updateAppSettings({ ...settings, codexServiceTier: tier });
      set({ codexServiceTier: tier });
    },
    setEffort: async (engine, effort) => {
      const active = get().active;
      if (active?.engine === engine && active.sessionId) {
        const key = sessionKey(engine, active.sessionId, active.workspacePath);
        patchSession(set, key, { activeEffort: effort });
        void ipc.rememberSessionEffort(engine, active.sessionId, effort).catch(() => {});
        return;
      }
      set({ efforts: { ...get().efforts, [engine]: effort } });
      if (active?.engine === engine) stampActiveTab({ effort });
      await persistSettings((settings) => ({
        defaultEfforts: { ...settings.defaultEfforts, [engine]: effort },
      }));
    },
    setModel: applyModelChoice,
    setProvider: async (engine, providerId) => {
      try {
        await persistProviderChoice(engine, providerId);
        set({ actionError: null });
      } catch (error) {
        // Migration conflicts and failed writes must not leave a checkmark
        // on a channel the backend never accepted.
        set({ actionError: errorText(error) });
      }
    },
    setModelChannel: (engine, model, providerId) => {
      const active = get().active;
      // A pending tab switching engines has no backend session yet; bind the
      // model/channel to the destination tab only after the write succeeds.
      const switchPending = Boolean(
        active && active.sessionId === null && active.engine !== engine,
      );
      const target =
        active?.engine === engine
          ? active
          : switchPending && active
            ? {
                engine,
                sessionId: null,
                workspacePath: active.workspacePath,
              }
            : null;
      const sessionScoped = Boolean(target?.sessionId);
      const tabKey = target
        ? sessionKey(engine, target.sessionId, target.workspacePath)
        : null;
      const tabOrder = tabKey ? nextOrder(`tab:${tabKey}`) : 0;
      const engineOrder = sessionScoped ? 0 : nextOrder(`engine:${engine}`);
      const isCurrentTab = () =>
        tabKey !== null && selectionOrders.get(`tab:${tabKey}`) === tabOrder;
      const isCurrentEngine = () =>
        !sessionScoped && selectionOrders.get(`engine:${engine}`) === engineOrder;
      const queueKey = sessionScoped ? `session:${tabKey}` : `engine:${engine}`;

      return enqueueSelection(queueKey, async () => {
        // Persist both halves atomically. A refused write must never leave
        // B's model against A's endpoint or vice versa.
        try {
          if (sessionScoped && target?.sessionId) {
            await rememberSessionSelection(
              engine,
              target.sessionId,
              model,
              providerId,
            );
          } else {
            await ipc.setCurrentProvider(engine, providerId);
          }
        } catch (error) {
          if (sessionScoped ? isCurrentTab() : isCurrentEngine()) {
            if (sessionScoped && target?.sessionId && tabKey) {
              restoreCommitted(
                queueKey,
                true,
                engine,
                target.sessionId,
                target.workspacePath,
              );
            } else if (!sessionScoped && target) {
              restoreCommitted(
                queueKey,
                false,
                engine,
                target.sessionId,
                target.workspacePath,
              );
            }
            set({ actionError: errorText(error) });
          }
          return false;
        }

        // Commit both halves without an await in between: a queued send can
        // never observe the new channel next to the old model.
        if (sessionScoped && target?.sessionId) {
          const key = sessionKey(engine, target.sessionId, target.workspacePath);
          committedSelections.set(queueKey, { model, providerId });
          if (!isCurrentTab()) return false;
          // Land the pick on the session that initiated it, not on whichever
          // tab happens to be active when the write resolves.
          patchSession(set, key, {
            activeProvider: providerId,
            // activeModel belongs to the turn that is running right now;
            // requestedModel is what the next send resolves.
            requestedModel: model || null,
          });
          patchTab(engine, target.sessionId, target.workspacePath, {
            provider: undefined,
            model: model || undefined,
          });
          set({ actionError: null });
          return true;
        }

        let tabCurrent = isCurrentTab();
        const engineCurrent = isCurrentEngine();
        if (!tabCurrent && !engineCurrent) return false;

        if (switchPending && active) {
          // Retarget the pending tab that initiated this pick in the same
          // synchronous projection as binding its model/channel. If the user
          // moved away meanwhile, leave that other tab alone.
          const current = get().active;
          const alreadyTarget =
            current &&
            current.engine === engine &&
            current.sessionId === null &&
            current.workspacePath === active.workspacePath;
          const stillSource =
            current &&
            current.engine === active.engine &&
            current.sessionId === null &&
            current.workspacePath === active.workspacePath;
          if (!alreadyTarget && stillSource) {
            get().setActiveEngine(engine);
          } else if (!alreadyTarget) {
            tabCurrent = false;
          }
        }

        if (target && tabKey && tabCurrent) {
          patchTab(engine, target.sessionId, target.workspacePath, {
            provider: providerId || undefined,
            model: model || undefined,
          });
        }
        if (!engineCurrent) return false;

        const models = { ...get().models };
        if (model) models[engine] = model;
        else delete models[engine];
        set({
          providers: { ...get().providers, [engine]: providerId },
          models,
        });

        let persistError: unknown = null;
        try {
          await persistSettingsStrict((settings) => {
            const defaultModels = { ...settings.defaultModels };
            if (model) defaultModels[engine] = model;
            else delete defaultModels[engine];
            return { defaultModels };
          });
        } catch (error) {
          persistError = error;
        }
        notifyCliConfigChanged();
        if (persistError) {
          if (isCurrentEngine()) set({ actionError: errorText(persistError) });
          return false;
        }
        committedSelections.set(queueKey, { model, providerId });
        if (isCurrentEngine()) set({ actionError: null });
        return true;
      });
    },
    pinModels: async (updates, persist = true) => {
      const entries = Object.entries(updates);
      if (entries.length === 0) return;
      const models = { ...get().models };
      for (const [engine, model] of entries) {
        if (model.trim()) models[engine] = model;
        else delete models[engine];
      }
      set({ models });
      if (!persist) return;
      await persistSettings((settings) => {
        const defaultModels = { ...settings.defaultModels };
        for (const [engine, model] of entries) {
          if (model.trim()) defaultModels[engine] = model;
          else delete defaultModels[engine];
        }
        return { defaultModels };
      });
    },

    setThreadLimit: (limit) => {
      set({ threadLimit: Math.max(1, Math.floor(limit)) });
    },

    setSendShortcut: (shortcut) => {
      set({ sendShortcut: shortcut });
    },
    setThinkingAutoCollapse: (autoCollapse) => {
      set({ thinkingAutoCollapse: autoCollapse });
    },
    setAlwaysShowReplyDetails: (alwaysShow) => {
      set({ alwaysShowReplyDetails: alwaysShow });
    },
    setWideLayout: (wide) => {
      set({ wideLayout: wide });
    },
  };
}
