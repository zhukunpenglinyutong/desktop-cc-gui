import { ipc, type WorkspaceGroup } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import i18n from "@/lib/i18n";
import { newId } from "@/lib/id";
import { prunePrompts } from "@/features/prompts/prompt-store";
import { pruneMentionIndex } from "@/components/application/ai-chat/mention-files";
import { pruneSlashCommands } from "@/components/application/ai-chat/slash-commands";
import { parseDraftSessionKey, persistTabs, sessionKey, type ActiveSession } from "./persistence";
import { persistSettings, queueSettingsEdit, updateSettings } from "@/features/settings/settings-write";
import { dropComposerState } from "./attachments";
import { withoutPendingPlanReviews } from "./plan-review";
import type { ChatStore } from "./types";
import type { StoreGet, StoreSet } from "./context";

/**
 * Workspace and sidebar management: workspace list ops and the sidebar's
 * groups / aliases / archived section (all persisted in app settings).
 */

export interface WorkspaceDeps {
  set: StoreSet;
  get: StoreGet;
  activateTab: (tab: ActiveSession | null) => void;
  forgetClosedTabs: (keys: Set<string>) => void;
}

function directoryActions({ get, set }: WorkspaceDeps): Pick<
  ChatStore, "refreshWorkspaces" | "addWorkspaces" | "reorderWorkspaces" | "setWorkspacePinned"
> {
  return {
    refreshWorkspaces: async () => {
      const workspaces = await ipc.listWorkspaces().catch(() => null);
      if (workspaces) set({ workspaces });
    },

    addWorkspaces: async (paths, groupId) => {
      // 「添加工作区」支持一次多选多个目录：逐个 upsert，成功后只重读一次列表
      // （N 次 refreshWorkspaces 会让侧栏逐条闪出来）。单个目录失败不阻断其余
      // 目录——用户选的是 N 个，成功 N-1 个仍是进步；失败原因汇总进 actionError
      // （ErrorBanner 是 whitespace-pre-wrap，多条按行显示）。返回真正登记成功的
      // 路径，调用方据此决定要不要接着开会话——失败只留 actionError、路径列表为
      // 空，零工作区的「新建会话」就不会开出一个指向未登记目录的待发会话。
      const unique = [
        ...new Set(paths.map((path) => path.trim()).filter(Boolean)),
      ];
      if (unique.length === 0) return [];
      const added: string[] = [];
      const groupExists = () => get().workspaceGroups.some(g => g.id === groupId);
      const failures: string[] = [];
      for (const path of unique) {
        try {
          if (groupId && !groupExists()) throw new Error(i18n.t("chat.groupUnavailable"));
          const current = get();
          const existing = current.workspaces.find(w => w.path === path);
          if (existing && current.archivedWorkspaces.includes(existing.id)) {
            throw new Error(i18n.t("chat.workspaceArchived", { path }));
          }
          // Adding a directory must not silently move an existing project's history.
          if (groupId && existing && (existing.groupId !== groupId || existing.parentId)) {
            throw new Error(i18n.t("chat.workspaceAlreadyAdded", { path }));
          }
          await ipc.addWorkspace(path);
          added.push(path);
        } catch (error) {
          failures.push(errorText(error));
        }
      }
      if (added.length > 0) await get().refreshWorkspaces();
      // An upsert can return a provisional id. Use the registered row after
      // the single list refresh and only start chats for confirmed assignments.
      const ready: string[] = [];
      for (const path of added) {
        try {
          const state = get();
          const row = state.workspaces.find(w => w.path === path);
          if (row && state.archivedWorkspaces.includes(row.id)) {
            throw new Error(i18n.t("chat.workspaceArchived", { path }));
          }
          if (groupId) {
            if (!groupExists()) throw new Error(i18n.t("chat.groupUnavailable"));
            if (!row || row.parentId) throw new Error(i18n.t("chat.workspaceUnavailable"));
            if (row.groupId && row.groupId !== groupId) throw new Error(i18n.t("chat.workspaceAlreadyAdded", { path }));
            if (row.groupId !== groupId) {
              try {
                await state.assignWorkspaceGroup(row.id, groupId);
              } catch (error) {
                throw new Error(i18n.t("chat.workspaceGroupFailed", { path, message: errorText(error) }));
              }
            }
            const live = get();
            if (!groupExists() || live.archivedWorkspaces.includes(row.id) ||
                !live.workspaces.some(w => w.id === row.id && w.groupId === groupId)) {
              throw new Error(i18n.t("chat.workspaceUnavailable"));
            }
          }
          ready.push(path);
        } catch (error) {
          failures.push(errorText(error));
        }
      }
      set({ actionError: failures.length > 0 ? failures.join("\n") : null });
      return ready;
    },

    reorderWorkspaces: async (ids) => {
      // Optimistic: listed ids first in the given order, the rest keep their
      // relative order after them.
      const order = new Map(ids.map((id, index) => [id, index]));
      set((s) => ({
        workspaces: [...s.workspaces].sort(
          (a, b) =>
            (order.get(a.id) ?? Number.MAX_SAFE_INTEGER) -
            (order.get(b.id) ?? Number.MAX_SAFE_INTEGER),
        ),
      }));
      try {
        await ipc.reorderWorkspaces(ids);
      } catch {
        await get().refreshWorkspaces();
      }
    },

    setWorkspacePinned: async (id, pinned) => {
      const previous = get().workspaces.find((w) => w.id === id)?.pinned ?? false;
      set((s) => ({
        workspaces: s.workspaces.map((w) => w.id === id ? { ...w, pinned } : w),
      }));
      try {
        await ipc.setWorkspacePinned(id, pinned);
        set({ actionError: null });
      } catch (error) {
        set((s) => ({
          workspaces: s.workspaces.map((w) => w.id === id ? { ...w, pinned: previous } : w),
        }));
        await get().refreshWorkspaces();
        set({ actionError: i18n.t("chat.pinWorkspaceFailed", { message: errorText(error) }) });
      }
    },
  };
}

function removedSessionKeys(current: ChatStore, removedPath: string): Set<string> {
  // Evict cached session state belonging to the removed workspace:
  // real session keys come from the list cache, pending-chat keys
  // carry the path in the key itself.
  const dead = new Set<string>();
  for (const sess of current.sessions) {
    if (sess.workspacePath === removedPath) {
      dead.add(sessionKey(sess.engine, sess.sessionId, ""));
    }
  }
  for (const tab of current.openTabs) {
    if (tab.workspacePath === removedPath) dead.add(sessionKey(tab.engine, tab.sessionId, removedPath));
  }
  for (const [key, reviews] of Object.entries(current.pendingPlanReviewsByKey)) {
    if (reviews.some((review) => review.workspacePath === removedPath)) dead.add(key);
  }
  for (const key of [
    ...Object.keys(current.bySession),
    ...Object.keys(current.drafts),
    ...Object.keys(current.unseen),
    // A pending chat may hold only pictures: no draft, no session yet.
    ...Object.keys(current.composerAttachments),
  ]) {
    if (parseDraftSessionKey(key)?.workspacePath === removedPath) {
      dead.add(key);
    }
  }
  // A native session key omits the path. Keep shared state while a
  // second workspace still has the same conversation open.
  for (const tab of current.openTabs) {
    if (tab.workspacePath !== removedPath) {
      dead.delete(sessionKey(tab.engine, tab.sessionId, tab.workspacePath));
    }
  }
  return dead;
}

function dropWorkspaceSessions(
  { set, get, activateTab, forgetClosedTabs }: WorkspaceDeps,
  removedPath: string,
) {
  const dead = removedSessionKeys(get(), removedPath);
  if (dead.size > 0) {
    forgetClosedTabs(dead);
    set((s) => {
      const bySession = { ...s.bySession };
      const drafts = { ...s.drafts };
      const unseen = { ...s.unseen };
      for (const key of dead) {
        delete bySession[key];
        delete drafts[key];
        delete unseen[key];
      }
      return {
        bySession,
        pendingPlanReviewsByKey: withoutPendingPlanReviews(s.pendingPlanReviewsByKey, dead),
        drafts,
        unseen,
        ...dropComposerState(s, dead, removedPath),
      };
    });
  } else {
    // A closed, still-empty draft may have a picker or import in flight.
    set((s) => dropComposerState(s, dead, removedPath));
  }
  const openTabs = get().openTabs.filter(
    (t) => t.workspacePath !== removedPath,
  );
  set({ openTabs });
  const active = get().active;
  if (active && active.workspacePath === removedPath) {
    activateTab(openTabs[0] ?? null);
  } else {
    persistTabs(openTabs, active);
  }
}

function removeWorkspaceAction(deps: WorkspaceDeps): ChatStore["removeWorkspace"] {
  const { get, set } = deps;
  return async (id) => {
    try {
      const removedPath = get().workspaces.find((w) => w.id === id)?.path;
      await ipc.removeWorkspace(id);
      await get().refreshWorkspaces();
      set({ actionError: null });
      if (!removedPath) return;
      // The composer's per-root picker caches die with the workspace.
      pruneMentionIndex(removedPath);
      pruneSlashCommands(removedPath);
      prunePrompts(removedPath);
      dropWorkspaceSessions(deps, removedPath);
    } catch (error) {
      set({ actionError: errorText(error) });
    }
  };
}

function groupNameActions({ get, set }: WorkspaceDeps): Pick<
  ChatStore, "createWorkspaceGroup" | "renameWorkspaceGroup"
> {
  return {
    createWorkspaceGroup: async (name) => {
      const trimmed = name.trim();
      if (!trimmed) throw new Error(i18n.t("settings.groupNameRequired"));
      const current = get().workspaceGroups;
      if (current.some((g) => g.name === trimmed)) {
        throw new Error(i18n.t("settings.groupNameDuplicate"));
      }
      const group: WorkspaceGroup = {
        id: newId(),
        name: trimmed,
        sortOrder:
          current.reduce((max, g) => Math.max(max, g.sortOrder ?? -1), -1) + 1,
      };
      const saved = await updateSettings((settings) => {
        const groups = settings.workspaceGroups ?? [];
        if (groups.some(g => g.name === trimmed)) throw new Error(i18n.t("settings.groupNameDuplicate"));
        return { workspaceGroups: [...groups, group] };
      });
      set({ workspaceGroups: saved.workspaceGroups ?? [] });
      return group;
    },
    renameWorkspaceGroup: async (id, name) => {
      const trimmed = name.trim();
      if (!trimmed) throw new Error(i18n.t("settings.groupNameRequired"));
      const current = get().workspaceGroups;
      if (current.some((g) => g.id !== id && g.name === trimmed)) {
        throw new Error(i18n.t("settings.groupNameDuplicate"));
      }
      const saved = await updateSettings((settings) => {
        const groups = settings.workspaceGroups ?? [];
        if (!groups.some(g => g.id === id)) throw new Error(i18n.t("chat.groupUnavailable"));
        if (groups.some(g => g.id !== id && g.name === trimmed)) throw new Error(i18n.t("settings.groupNameDuplicate"));
        return { workspaceGroups: groups.map(g => g.id === id ? { ...g, name: trimmed } : g) };
      });
      set({ workspaceGroups: saved.workspaceGroups ?? [] });
      return true;
    },
  };
}

function groupLayoutActions({ get, set }: WorkspaceDeps): Pick<
  ChatStore, "reorderWorkspaceGroups" | "deleteWorkspaceGroup" | "assignWorkspaceGroup"
> {
  return {
    reorderWorkspaceGroups: async (orderedIds) => {
      const current = get().workspaceGroups;
      const byId = new Map(current.map((g) => [g.id, g]));
      const ordered = orderedIds
        .map((id) => byId.get(id))
        .filter((g): g is WorkspaceGroup => Boolean(g));
      // Groups missing from the submitted order keep trailing positions.
      const orderedIdSet = new Set(orderedIds);
      const rest = current.filter((g) => !orderedIdSet.has(g.id));
      const workspaceGroups = [...ordered, ...rest].map((g, i) => ({
        ...g,
        sortOrder: i,
      }));
      set({ workspaceGroups });
      await persistSettings(() => ({ workspaceGroups }));
    },
    deleteWorkspaceGroup: async (id) => {
      const saved = await updateSettings(settings => ({
        workspaceGroups: (settings.workspaceGroups ?? []).filter(g => g.id !== id),
      }));
      const affected = get().workspaces.filter(w => w.groupId === id);
      set({
        workspaceGroups: saved.workspaceGroups ?? [],
        workspaces: get().workspaces.map(w => w.groupId === id ? { ...w, groupId: null } : w),
      });
      // Never remove a workspace or its sessions when deleting a group.
      await Promise.all(affected.map(w => ipc.setWorkspaceGroup(w.id, null)));
    },
    assignWorkspaceGroup: async (workspaceId, groupId) => {
      if (groupId && !get().workspaceGroups.some(g => g.id === groupId)) {
        throw new Error(i18n.t("chat.groupUnavailable"));
      }
      const previous = get().workspaces.find(w => w.id === workspaceId);
      if (!previous) throw new Error(i18n.t("chat.workspaceUnavailable"));
      set({
        workspaces: get().workspaces.map((w) =>
          w.id === workspaceId ? { ...w, groupId } : w,
        ),
      });
      try {
        await ipc.setWorkspaceGroup(workspaceId, groupId);
      } catch (error) {
        set(s => ({
          workspaces: s.workspaces.map(w => w.id === workspaceId && w.groupId === groupId
            ? { ...w, groupId: previous.groupId } : w),
        }));
        throw error;
      }
    },
  };
}

function preferenceActions({ get, set }: WorkspaceDeps): Pick<
  ChatStore, "setWorkspaceDefaultEngine" | "setWorkspaceAlias" | "setWorkspaceArchived"
> {
  return {
    setWorkspaceDefaultEngine: async (workspaceId, engine) => {
      const workspaceDefaultEngines = await queueSettingsEdit(() => ipc.setWorkspaceDefaultEngine(workspaceId, engine));
      set({ workspaceDefaultEngines });
    },
    setWorkspaceAlias: async (workspaceId, alias) => {
      // An alias equal to the folder name is no alias at all — same rule the
      // sidebar display applies — so it clears the entry instead of storing.
      const name = get().workspaces.find((w) => w.id === workspaceId)?.name;
      const trimmed = alias?.trim() ?? "";
      const resolved = trimmed && trimmed !== name ? trimmed : null;
      const workspaceAliases = { ...get().workspaceAliases };
      if (resolved) workspaceAliases[workspaceId] = resolved;
      else delete workspaceAliases[workspaceId];
      set({ workspaceAliases });
      await persistSettings((settings) => {
        const next = { ...(settings.workspaceAliases ?? {}) };
        if (resolved) next[workspaceId] = resolved;
        else delete next[workspaceId];
        return { workspaceAliases: next };
      });
    },
    setWorkspaceArchived: async (workspaceIds, archived) => {
      const ids = typeof workspaceIds === "string" ? [workspaceIds] : workspaceIds;
      const result = await persistSettings((settings) => {
        const next = new Set(settings.archivedWorkspaces);
        const previousSize = next.size;
        for (const id of ids) {
          if (archived) next.add(id);
          else next.delete(id);
        }
        return next.size === previousSize ? null : { archivedWorkspaces: [...next] };
      });
      if (result.ok) {
        set({ archivedWorkspaces: result.settings.archivedWorkspaces ?? [], actionError: null });
      } else {
        set({ actionError: i18n.t("chat.archiveWorkspaceFailed", { message: errorText(result.error) }) });
      }
    },
  };
}

export function createWorkspaceActions(
  deps: WorkspaceDeps,
): Pick<
  ChatStore,
  | "refreshWorkspaces"
  | "addWorkspaces"
  | "reorderWorkspaces"
  | "setWorkspacePinned"
  | "removeWorkspace"
  | "createWorkspaceGroup"
  | "renameWorkspaceGroup"
  | "reorderWorkspaceGroups"
  | "deleteWorkspaceGroup"
  | "assignWorkspaceGroup"
  | "setWorkspaceDefaultEngine"
  | "setWorkspaceAlias"
  | "setWorkspaceArchived"
> {
  return {
    ...directoryActions(deps),
    removeWorkspace: removeWorkspaceAction(deps),
    ...groupNameActions(deps),
    ...groupLayoutActions(deps),
    ...preferenceActions(deps),
  };
}
