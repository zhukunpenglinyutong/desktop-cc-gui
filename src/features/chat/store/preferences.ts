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
    setModelChannel: async (engine, model, providerId) => {
      const active = get().active;
      const sessionScoped = active?.engine === engine && Boolean(active.sessionId);
      // Persist the channel first. If it is refused, neither half of the
      // pick changes, so the UI keeps the previous model/channel pairing
      // instead of showing B's model against A's endpoint.
      try {
        if (sessionScoped && active?.sessionId) {
          await ipc.rememberSessionProvider(engine, active.sessionId, providerId);
        } else {
          await ipc.setCurrentProvider(engine, providerId);
        }
      } catch (error) {
        set({ actionError: errorText(error) });
        return;
      }
      // Commit both halves without an await in between: a queued send can
      // never observe the new channel next to the old model.
      if (sessionScoped && active?.sessionId) {
        const key = sessionKey(engine, active.sessionId, active.workspacePath);
        // Land the pick on the session that initiated it, not on whichever
        // tab happens to be active when the write resolves.
        patchSession(set, key, {
          activeProvider: providerId,
          activeModel: model || null,
        });
        patchTab(engine, active.sessionId, active.workspacePath, {
          provider: undefined,
          model: model || undefined,
        });
      } else {
        const models = { ...get().models };
        if (model) models[engine] = model;
        else delete models[engine];
        set({
          providers: { ...get().providers, [engine]: providerId },
          models,
        });
        if (get().active === active && active?.engine === engine) {
          stampActiveTab({
            provider: providerId || undefined,
            model: model || undefined,
          });
        }
        notifyCliConfigChanged();
        try {
          await persistSettingsStrict((settings) => {
            const defaultModels = { ...settings.defaultModels };
            if (model) defaultModels[engine] = model;
            else delete defaultModels[engine];
            return { defaultModels };
          });
        } catch (error) {
          // The channel write already succeeded and the in-memory pair is
          // consistent, but the default model did not persist. Surface it
          // instead of clearing actionError as if both halves were saved.
          set({ actionError: errorText(error) });
          return;
        }
      }
      set({ actionError: null });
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
