import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { writeStored } from "@/lib/storage";
import {
  PERMISSION_PREF_KEY,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import { EMPTY_SESSION, patchSession } from "./stream";
import { isOfficialProvider, notifyCliConfigChanged, PSEUDO_LOCAL } from "@/features/settings/providers";
import { sessionProvider, usesEngineDefaultProvider } from "./selection";
import { persistSettings } from "./settings-persist";
import type { ChatStore } from "./types";
import type { StoreGet, StoreSet } from "./context";
import type { TabHelpers } from "./tabs";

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
  | "setWideLayout"
> {
  const { set, get, stampActiveTab, stampTab } = deps;
  const canonicalProvider = (id?: string) => isOfficialProvider(id ?? "") ? PSEUDO_LOCAL : id;


  // The caller has saved the new channel in CLI config. Clear the default
  // model belonging to the previous channel without touching bound tabs.
  const applyDefaultProvider = async (engine: string, id: string, previousId = get().providers[engine]) => {
    const changed = canonicalProvider(previousId) !== canonicalProvider(id);
    if (changed) {
      await persistSettings((settings) => {
        const defaultModels = { ...settings.defaultModels };
        delete defaultModels[engine];
        return { defaultModels };
      });
    }
    set((state) => {
      const providers = { ...state.providers, [engine]: id };
      if (!changed) return { providers };
      const models = { ...state.models };
      delete models[engine];
      return { providers, models };
    });
  };

  return {
    applyDefaultProvider,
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
    setModel: async (engine, model, persistDefault = true) => {
      const state = get();
      const active = state.active;
      const provider = active?.engine === engine ? sessionProvider(state, active) : undefined;
      if (active?.engine === engine) {
        stampActiveTab({
          model: model || undefined,
          ...(active.sessionId === null && model && provider ? { provider } : {}),
        });
      }
      // Model choice is a property of the CONVERSATION: picking one inside a
      // session must not rewrite the engine-wide default, or a second session
      // of the same CLI would silently switch models with it. Only a pending
      // "new chat" tab on the current default channel edits that default.
      const remoteWorkspace = active && state.workspaces.some((ws) => ws.path === active.workspacePath && ws.meta?.wsl != null);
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
      try {
        if (active?.sessionId) {
          const { sessionId, workspacePath } = active;
          await ipc.rememberSessionProvider(engine, sessionId, id, changed);
          const key = sessionKey(engine, sessionId, workspacePath);
          const { bySession, sessions } = get();
          // An empty selector asks the new channel for its default. Both the
          // cached session and the sidebar row must override the old transcript.
          stampTab(active, { provider: undefined, ...(changed ? { model: undefined } : {}) }, {
            bySession: {
              ...bySession,
              [key]: {
                ...(bySession[key] ?? EMPTY_SESSION),
                activeProvider: id,
                ...(changed ? { activeModel: "", requestedModel: "" } : {}),
              },
            },
            sessions: sessions.map((meta) => meta.engine === engine && meta.sessionId === sessionId
              ? { ...meta, provider: id, ...(changed ? { model: "" } : {}) }
              : meta),
          });
        } else {
          await ipc.setCurrentProvider(engine, id);
          await applyDefaultProvider(engine, id);
          if (active) stampTab(active, { provider: id, ...(changed ? { model: "" } : {}) });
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
      set({ thinkingAutoCollapse: autoCollapse });
    },
    setWideLayout: (wide) => {
      set({ wideLayout: wide });
    },
  };
}
