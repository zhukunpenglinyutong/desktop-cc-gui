import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { writeStored } from "@/lib/storage";
import {
  PERMISSION_PREF_KEY,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import { patchSession } from "./stream";
import { nextCatalogRevision } from "./selection-persistence";
import { notifyCliConfigChanged } from "@/features/settings/providers";
import { persistSettings, updateSettings } from "@/features/settings/settings-write";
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
}

type SelectionActions = Pick<ChatStore, "setEffort" | "setModel" | "setProvider" | "pinModels">;

function createSelectionActions({ set, get, stampActiveTab }: PreferenceDeps): SelectionActions {
  return {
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
    setModel: async (engine, model) => {
      const active = get().active;
      // Stamp the tab synchronously, before persisting settings can yield
      // to a workspace switch and stamp the newly focused conversation.
      if (active?.engine === engine) {
        // Empty = "CLI default": clear the tab override so the session falls
        // back to its own history/model default again.
        stampActiveTab({ model: model || undefined });
      }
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
    },
    setProvider: async (engine, providerId) => {
      const active = get().active;
      try {
        if (active?.engine === engine && active.sessionId) {
          const requested = nextCatalogRevision();
          await ipc.rememberSessionProvider(engine, active.sessionId, providerId);
          const key = sessionKey(engine, active.sessionId, active.workspacePath);
          const current = get();
          if (current.archivedSessionKeys[key] ||
              (current.bySession[key]?.providerChoice?.requested ?? 0) > requested) return;
          patchSession(set, key, {
            activeProvider: providerId,
            providerChoice: { requested, committed: nextCatalogRevision() },
          });
          if (get().active === active) stampActiveTab({ provider: undefined });
        } else {
          await ipc.setCurrentProvider(engine, providerId);
          set({ providers: { ...get().providers, [engine]: providerId } });
          if (get().active === active && active?.engine === engine) {
            stampActiveTab({ provider: providerId || undefined });
          }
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
  };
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
  | "pinModels"
  | "setThreadLimit"
  | "setSendShortcut"
  | "setThinkingAutoCollapse"
  | "setThinkingDefaultCollapsed"
  | "setAlwaysShowReplyDetails"
  | "setWideLayout"
> {
  const { set } = deps;

  return {
    ...createSelectionActions(deps),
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
