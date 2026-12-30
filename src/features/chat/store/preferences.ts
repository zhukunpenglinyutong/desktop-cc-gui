import { forgetBinding, nextCatalogRevision } from "./selection-persistence";
import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { writeStored } from "@/lib/storage";
import {
  PERMISSION_PREF_KEY,
  WORKSPACE_MODELS_KEY,
  persistTabs,
  sameTab,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import { EMPTY_SESSION, patchSession, detachPendingLaunch } from "./stream";
import { notifyCliConfigChanged } from "@/features/settings/providers";
import { canonicalProvider, isRemoteWorkspace, sessionProvider, usesEngineDefaultProvider } from "./selection";
import { persistSettings, updateSettings } from "@/features/settings/settings-write";
import type { ChatStore } from "./types";
import type { StoreGet, StoreSet } from "./context";
import { nativeModelPick, type TabHelpers } from "./tabs";

/**
 * Preference actions: composer permission, service tiers, per-engine
 * model/effort/provider picks, and the small settings-backed toggles
 * (thread limit, send shortcut, thinking auto-collapse, 宽幕布).
 */

export interface PreferenceDeps {
  set: StoreSet;
  get: StoreGet;
  stampActiveTab: (patch: Partial<ActiveSession>) => void;
  stampTab: TabHelpers["stampTab"];
}

/** Settings edits and config reloads invalidate the same local selections.
 * Reading another window's config must never write back to its settings. */
export function defaultProviderUpdates(
  state: ChatStore,
  providers: ChatStore["providers"],
  changed: Set<string>,
): Partial<ChatStore> {
  if (!changed.size) return { providers };
  const models = { ...state.models };
  for (const engine of changed) delete models[engine];
  // A default belongs to all local workspaces. Tab bindings, not focus
  // or a dismissible error banner, decide which attempts follow it.
  const bySession = { ...state.bySession };
  const retarget = (tab: ActiveSession) => {
    if (!changed.has(tab.engine) || tab.sessionId !== null || tab.provider !== undefined ||
        isRemoteWorkspace(state, tab.workspacePath)) return tab;
    const key = sessionKey(tab.engine, null, tab.workspacePath);
    const current = state.bySession[key];
    if (current?.streaming || current?.pendingRunId) return tab;
    if (current) bySession[key] = {
      ...current,
      activeModel: undefined,
      requestedModel: undefined,
      reportedModel: undefined,
      activeProvider: undefined,
      localModelPick: undefined,
    };
    return { ...tab, model: undefined, provider: undefined, launchId: undefined };
  };
  const openTabs = state.openTabs.map(retarget);
  const activeIndex = state.active ? state.openTabs.indexOf(state.active) : -1;
  const active = activeIndex >= 0 ? openTabs[activeIndex] : state.active && retarget(state.active);
  persistTabs(openTabs, active);
  return { providers, models, bySession, openTabs, active };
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
  | "applyDefaultProvider"
  | "pinModels"
  | "setThreadLimit"
  | "setSendShortcut"
  | "setThinkingAutoCollapse"
  | "setThinkingDefaultCollapsed"
  | "setAlwaysShowReplyDetails"
  | "setWideLayout"
> {
  const { set, get, stampActiveTab, stampTab } = deps;

  // The caller has saved the new channel in CLI config. Clear the default
  // model belonging to the previous channel without touching bound tabs.
  const applyDefaultProvider = async (engine: string, id: string, previousId = get().providers[engine]) => {
    const changed = canonicalProvider(previousId) !== canonicalProvider(id);
    set((state) => {
      const providers = { ...state.providers, [engine]: id };
      return {
        ...defaultProviderUpdates(state, providers, new Set(changed ? [engine] : [])),
        providerRevisions: {
          ...state.providerRevisions,
          [engine]: (state.providerRevisions[engine] ?? 0) + 1,
        },
      };
    });
    if (changed) {
      await persistSettings((settings) => {
        const defaultModels = { ...settings.defaultModels };
        delete defaultModels[engine];
        return { defaultModels };
      });
    }
  };

  return {
    applyDefaultProvider,
    setPermission: (permission) => {
      writeStored(PERMISSION_PREF_KEY, permission);
      set({ permission });
    },
    setOmpServiceTier: async (tier) => {
      await updateSettings(() => ({ ompOpenaiServiceTier: tier }));
      set({ ompServiceTier: tier });
    },
    setCodexServiceTier: async (tier) => {
      await updateSettings(() => ({ codexServiceTier: tier }));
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
    setModel: async (engine, model, persistDefault = true) => {
      const state = get();
      const active = state.active;
      const provider = active?.engine === engine ? sessionProvider(state, active) : undefined;
      if (active?.engine === engine && active.sessionId) {
        stampTab(active, { model }, nativeModelPick(state, active, model));
      } else if (active?.engine === engine) {
        stampActiveTab({
          model,
          ...(active.sessionId === null && model && provider ? { provider } : {}),
        });
      }
      // Model choice is a property of the CONVERSATION: picking one inside a
      // session must not rewrite the engine-wide default, or a second session
      // of the same CLI would silently switch models with it. Only a pending
      // "new chat" tab on the current default channel edits that default.
      const remoteWorkspace = active && isRemoteWorkspace(state, active.workspacePath);
      if (remoteWorkspace && active) {
        const workspaceModels = { ...state.workspaceModels,
          [active.workspacePath]: { ...state.workspaceModels?.[active.workspacePath], [engine]: model } };
        writeStored(WORKSPACE_MODELS_KEY, JSON.stringify(workspaceModels));
        set({ workspaceModels });
      }
      if (persistDefault && !remoteWorkspace && (!active || (active.sessionId === null &&
          (active.engine !== engine || usesEngineDefaultProvider(state, engine, provider))))) {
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
    },
    setProvider: async (engine, providerId) => {
      const state = get();
      const active = state.active?.engine === engine ? state.active : null;
      const id = providerId.trim();
      if (!id) return;
      const changed = canonicalProvider(active ? sessionProvider(state, active) : state.providers[engine])
        !== canonicalProvider(id);
      // An empty selector asks the new channel for its default. A tab that
      // gained its native id during the config write uses the same reset.
      const resetModel = {
        activeModel: "", requestedModel: "", reportedModel: null, localModelPick: undefined,
      };
      const switchNative = async (tab: ActiveSession, sessionId: string) => {
        const requested = nextCatalogRevision();
        const key = sessionKey(engine, sessionId, tab.workspacePath);
        const superseded = () => {
          const current = get();
          return (current.bySession[key]?.providerChoice?.requested ?? 0) > requested ||
            current.archivedSessionKeys[key] ||
            !current.openTabs.some(item => sameTab(item, engine, sessionId, tab.workspacePath));
        };
        try {
          await ipc.rememberSessionProvider(engine, sessionId, id, changed);
        } catch (error) {
          if (superseded()) return false;
          throw error;
        }
        if (superseded()) return false;
        forgetBinding(key);
        const { bySession, sessions } = get();
        // Even reselecting A can have switched B → A in the database.
        // Until a post-write scan verifies ownership, use the channel
        // default instead of sending the old window's cached selector.
        stampTab(tab, { provider: undefined, model: undefined }, {
          bySession: {
            ...bySession,
            [key]: {
              ...(bySession[key] ?? EMPTY_SESSION),
              activeProvider: id,
              providerChoice: { requested, committed: nextCatalogRevision() },
              ...resetModel,
            },
          },
          sessions: sessions.map((meta) => sameTab(tab, meta.engine, meta.sessionId, meta.workspacePath)
            ? { ...meta, provider: id, model: "", modelStamp: null }
            : meta),
        });
        if (!changed) await get().refreshSessions();
        return !superseded();
      };
      try {
        if (active?.sessionId) {
          if (!await switchNative(active, active.sessionId)) return;
        } else {
          await ipc.setCurrentProvider(engine, id);
          // Its session event may have won the race with the config write.
          const adopted = active && get().openTabs.find((tab) => tab.engine === engine &&
            tab.workspacePath === active.workspacePath && tab.sessionId &&
            active.launchId !== undefined && tab.launchId === active.launchId);
          if (adopted?.sessionId) {
            await switchNative(adopted, adopted.sessionId);
          } else if (active && get().openTabs.some((tab) => tab.engine === engine &&
              tab.workspacePath === active.workspacePath && tab.sessionId === null && tab.launchId === active.launchId)) {
            const key = sessionKey(engine, null, active.workspacePath);
            // A first launch still owns its old channel, rows and events.
            // Detach that run before giving the pending tab a new selection.
            const current = get();
            const detached = changed ? detachPendingLaunch(current, key) : {};
            const bySession = detached.bySession ?? current.bySession;
            // An already rejected launch has no run to detach. Keep its
            // retryable row, attachments, queue and error on the pending key.
            stampTab(active, { provider: id, ...(changed ? { model: "", launchId: undefined } : {}) },
              changed ? {
                ...detached,
                sessions: current.sessions,
                bySession: {
                  ...bySession,
                  [key]: {
                    ...(bySession[key] ?? EMPTY_SESSION),
                    activeProvider: id,
                    ...resetModel,
                  },
                },
              } : undefined);
          }
          if (changed && active && isRemoteWorkspace(get(), active.workspacePath)) {
            const workspaceModels = { ...get().workspaceModels,
              [active.workspacePath]: { ...get().workspaceModels?.[active.workspacePath], [engine]: "" } };
            writeStored(WORKSPACE_MODELS_KEY, JSON.stringify(workspaceModels));
            set({ workspaceModels });
          }
          await applyDefaultProvider(engine, id);
          notifyCliConfigChanged();
        }
        set({ actionError: null });
      } catch (error) {
        // Migration conflicts and failed writes must not leave a checkmark
        // on a channel the backend never accepted.
        set({ actionError: errorText(error) });
      }
    },
    pinModels: async (updates, persist = true) => {
      const entries = Object.entries(updates).filter(([, model]) =>
        model.trim(),
      );
      if (entries.length === 0) return;
      const models = { ...get().models };
      for (const [engine, model] of entries) models[engine] = model;
      set({ models });
      if (!persist) return;
      await persistSettings((settings) => ({
        defaultModels: {
          ...settings.defaultModels,
          ...Object.fromEntries(entries),
        },
      }));
    },

    setThreadLimit: (limit) => {
      set({ threadLimit: Math.max(1, Math.floor(limit)) });
    },

    setSendShortcut: (shortcut) => {
      set({ sendShortcut: shortcut });
    },
    setThinkingAutoCollapse: (autoCollapse) => {
      set((s) => ({ thinkingAutoCollapse: autoCollapse, thinkingAutoRevision: s.thinkingAutoRevision + 1 }));
    },
    setThinkingDefaultCollapsed: (collapsed) => {
      set((s) => ({ thinkingDefaultCollapsed: collapsed, thinkingDefaultRevision: s.thinkingDefaultRevision + 1 }));
    },
    setAlwaysShowReplyDetails: (alwaysShow) => {
      set({ alwaysShowReplyDetails: alwaysShow });
    },
    setWideLayout: (wide) => {
      set({ wideLayout: wide });
    },
  };
}
