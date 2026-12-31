import { resolveAttachmentKey } from "./attachments";
import { ipc } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { writeStored } from "@/lib/storage";
import {
  PERMISSION_PREF_KEY,
  sessionKey,
  type ActiveSession,
} from "./persistence";
import { patchSession, resolveLaunchModel } from "./stream";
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
  stampActiveTab: (patch: Partial<ActiveSession>, target?: ActiveSession) => void;
}

type SelectionActions = Pick<ChatStore, "setEffort" | "setModel" | "setProvider" | "pinModels">;

function createSelectionActions({ set, get, stampActiveTab }: PreferenceDeps): SelectionActions {
  const pendingProviders = new Map<string, number>();
  return {
    setEffort: async (engine, effort, active = get().active ?? undefined) => {
      if (effort === "persistent" && (engine !== "codex" || active?.engine !== engine)) return;
      if (active?.engine === engine && (engine === "codex" || active.sessionId)) {
        const key = sessionKey(engine, active.sessionId, active.workspacePath);
        const session = get().bySession[key];
        // A later default-model change in another draft must not invalidate this choice.
        const model = effort === "persistent"
          ? resolveLaunchModel(active, session, get().models[engine])
          : undefined;
        if (!active.sessionId || model) {
          stampActiveTab({
            ...(model ? { model } : {}),
            ...(!active.sessionId ? { effort } : {}),
          }, active);
        }
        if (engine === "codex" && session?.streaming) patchSession(set, key, { nextEffort: effort });
        else if (active.sessionId || session?.nextEffort) {
          patchSession(set, key, { activeEffort: effort, nextEffort: undefined });
        }
        if (active.sessionId) {
          if (model && engine === "codex") {
            patchSession(set, key, { requestedModel: model });
            void ipc.rememberSessionModel(engine, active.sessionId, model).catch(() => {});
          }
          void ipc.rememberSessionEffort(engine, active.sessionId, effort).catch(() => {});
        }
        return;
      }
      set({ efforts: { ...get().efforts, [engine]: effort } });
      if (active?.engine === engine) stampActiveTab({ effort });
      await persistSettings((settings) => ({
        defaultEfforts: { ...settings.defaultEfforts, [engine]: effort },
      }));
    },
    setModel: async (engine, model, active = get().active ?? undefined, supportsPersistent) => {
      if (active && engine !== active.engine) {
        const sourceKey = sessionKey(active.engine, active.sessionId, active.workspacePath);
        set({ nextChatModel: model ? { sourceKey, workspacePath: active.workspacePath, engine, model, supportsPersistent } : undefined });
        if (active.sessionId) return;
      }
      // Model choice is a property of the CONVERSATION: picking one inside a
      // session must not rewrite the engine-wide default, or a second session
      // of the same CLI would silently switch models with it. Only a pending
      // "new chat" tab (no session yet) edits the default — that tab is where
      // the next conversation's starting choice is made.
      if (active?.engine === engine) stampActiveTab({ model: model || undefined }, active);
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
          const requested = nextCatalogRevision();
          const since = get().composerAttachmentMoves?.seq ?? 0;
          const draft = active?.engine === engine && !active.sessionId
            ? sessionKey(engine, null, active.workspacePath) : null;
          pendingProviders.set(engine, requested);
          await ipc.setCurrentProvider(engine, providerId);
          if (pendingProviders.get(engine) !== requested) return;
          set({ providers: { ...get().providers, [engine]: providerId } });
          const owner = draft && resolveAttachmentKey(get().composerAttachmentMoves, draft, since);
          if (active && owner && owner === draft) {
            stampActiveTab({ provider: providerId || undefined }, active);
          } else if (owner?.startsWith(engine + "/") && !get().archivedSessionKeys[owner] &&
              (get().bySession[owner]?.providerChoice?.requested ?? 0) < requested) {
            const id = owner.slice(engine.length + 1);
            await ipc.rememberSessionProvider(engine, id, providerId);
            if (pendingProviders.get(engine) !== requested || !get().bySession[owner] || get().archivedSessionKeys[owner] ||
                (get().bySession[owner]?.providerChoice?.requested ?? 0) > requested) return;
            patchSession(set, owner, {
              activeProvider: providerId, providerChoice: { requested, committed: nextCatalogRevision() },
            });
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
  const { set, get, stampActiveTab } = deps;

  return {
    ...createSelectionActions(deps),
    setPermission: (permission, target = get().active ?? undefined) => {
      if (!target && get().activeEngine === "codex") return;
      if (target?.engine === "codex") {
        stampActiveTab({ permission }, target);
        return;
      }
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
