import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { writeStored } from "@/lib/storage";
import {
  PERMISSION_PREF_KEY,
  WORKSPACE_MODELS_KEY,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import { EMPTY_SESSION, patchSession, detachPendingLaunch } from "./stream";
import { isOfficialProvider, notifyCliConfigChanged, PSEUDO_LOCAL } from "@/features/settings/providers";
import { isRemoteWorkspace, sessionProvider, usesEngineDefaultProvider } from "./selection";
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
  | "setThinkingDefaultCollapsed"
  | "setAlwaysShowReplyDetails"
  | "setWideLayout"
> {
  const { set, get, stampActiveTab, stampTab } = deps;
  const canonicalProvider = (id?: string) => isOfficialProvider(id ?? "") ? PSEUDO_LOCAL : id;


  // The caller has saved the new channel in CLI config. Clear the default
  // model belonging to the previous channel without touching bound tabs.
  const applyDefaultProvider = async (engine: string, id: string, previousId = get().providers[engine]) => {
    const changed = canonicalProvider(previousId) !== canonicalProvider(id);
    set((state) => {
      const providers = { ...state.providers, [engine]: id };
      if (!changed) return { providers };
      const models = { ...state.models };
      delete models[engine];
      const active = state.active?.engine === engine ? state.active : null;
      if (!active || active.sessionId !== null) return { providers, models };
      const key = sessionKey(engine, null, active.workspacePath);
      const current = state.bySession[key];
      // A failed first launch has no native session to own its selector. Only
      // a tab that was following the old engine default may be retargeted;
      // an explicit provider must remain bound, even when it was deleted.
      if (!current?.error || current.streaming) return { providers, models };
      const tab = state.openTabs.find((candidate) =>
        candidate.engine === engine && candidate.sessionId === null && candidate.workspacePath === active.workspacePath,
      );
      const explicitProvider = tab?.provider !== undefined ||
        (current.activeProvider !== undefined &&
          canonicalProvider(current.activeProvider ?? undefined) !== canonicalProvider(previousId));
      if (explicitProvider) return { providers, models };
      const bySession = {
        ...state.bySession,
        [key]: {
          ...current,
          activeModel: undefined,
          requestedModel: undefined,
          reportedModel: undefined,
          activeProvider: undefined,
        },
      };
      const openTabs = state.openTabs.map((tab) =>
        tab.engine === engine && tab.sessionId === null && tab.workspacePath === active.workspacePath
          ? { ...tab, model: undefined, provider: undefined, launchId: undefined }
          : tab,
      );
      const nextActive = state.active && state.active.sessionId === null &&
        state.active.engine === engine && state.active.workspacePath === active.workspacePath
        ? { ...state.active, model: undefined, provider: undefined, launchId: undefined }
        : state.active;
      return { providers, models, bySession, openTabs, active: nextActive };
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
                ...(changed ? { activeModel: "", requestedModel: "", reportedModel: null } : {}),
              },
            },
            sessions: sessions.map((meta) => meta.engine === engine && meta.sessionId === sessionId
              ? { ...meta, provider: id, ...(changed ? { model: "" } : {}) }
              : meta),
          });
        } else {
          await ipc.setCurrentProvider(engine, id);
          // Its session event may have won the race with the config write.
          const adopted = active && get().openTabs.find((tab) => tab.engine === engine &&
            tab.workspacePath === active.workspacePath && tab.sessionId &&
            active.launchId !== undefined && tab.launchId === active.launchId);
          if (adopted?.sessionId) {
            await ipc.rememberSessionProvider(engine, adopted.sessionId, id, changed);
            const key = sessionKey(engine, adopted.sessionId, adopted.workspacePath);
            stampTab(adopted, { provider: undefined, ...(changed ? { model: undefined } : {}) }, {
              bySession: { ...get().bySession, [key]: { ...(get().bySession[key] ?? EMPTY_SESSION),
                activeProvider: id, ...(changed ? { activeModel: "", requestedModel: "", reportedModel: null } : {}) } },
              sessions: get().sessions.map((meta) => meta.engine === engine && meta.sessionId === adopted.sessionId
                ? { ...meta, provider: id, ...(changed ? { model: "" } : {}) } : meta),
            });
          } else if (active && get().openTabs.some((tab) => tab.engine === engine &&
              tab.workspacePath === active.workspacePath && tab.sessionId === null && tab.launchId === active.launchId)) {
            const key = sessionKey(engine, null, active.workspacePath);
            // A first launch still owns its old channel, rows and events.
            // Detach that run before giving the pending tab a new selection.
            if (changed) set((s) => {
              const detached = detachPendingLaunch(s, key);
              const bySession = { ...(detached.bySession ?? s.bySession) };
              bySession[key] = { ...EMPTY_SESSION, requestedModel: "", activeModel: "" };
              return { ...detached, bySession };
            });
            stampTab(active, { provider: id, ...(changed ? { model: "", launchId: undefined } : {}) });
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
