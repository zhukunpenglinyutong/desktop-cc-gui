import { useCallback, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ComposerInputHandle } from "@/components/application/ai-chat/ai-chat-composer";
import type { AiChatRepoSection, WorkspaceGroupHandler } from "@/components/application/ai-chat/sidebar-types";
import { errorText } from "@/lib/errors";
import { isWeb, pickDirectories, pickDirectory } from "@/lib/platform";
import type { ChatPageDialog } from "./ChatPageDialogs";
import { captureCenterSelection, dismissCenterSurfaces } from "./center-surfaces";
import { focusComposerWhenVisible } from "./focus-composer";
import { useChatStore } from "./store";

interface Options {
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
  collapseSidebarOnMobile: () => void;
  setDialog: (dialog: ChatPageDialog) => void;
}

export function reportWorkspaceError(error: unknown) {
  useChatStore.setState({ actionError: errorText(error) });
}

/** Keep the current surface until the destination and its engine are ready. */
export function useNewChatActions(
  { composerInputRef, collapseSidebarOnMobile, setDialog }: Options,
  sections: AiChatRepoSection[] | undefined,
  firstWorkspaceId: string | undefined,
  navigation: React.MutableRefObject<number>,
) {
  const { t } = useTranslation();
  const [revealWorkspace, setRevealWorkspace] = useState<{ id: string } | null>(null);
  const picking = useRef(false);

  const open = useCallback((path: string) => {
    const state = useChatStore.getState();
    const row = state.workspaces.find(w => w.path === path);
    if (row && state.archivedWorkspaces.includes(row.id)) return;
    navigation.current++;
    state.startNewChat(path, undefined, () => {
      dismissCenterSurfaces("keepSplit");
      if (row) setRevealWorkspace({ id: row.id });
      focusComposerWhenVisible(composerInputRef);
      collapseSidebarOnMobile();
    });
  }, [navigation, collapseSidebarOnMobile, composerInputRef]);

  const handleNewSessionInWorkspace = useCallback((id: string) => {
    const state = useChatStore.getState();
    const row = state.workspaces.find(w => w.id === id);
    if (row && !state.archivedWorkspaces.includes(id)) open(row.path);
  }, [open]);

  const add = useCallback(async (groupId: string | undefined, start: boolean) => {
    if (isWeb || picking.current) return;
    const before = useChatStore.getState();
    const group = before.workspaceGroups.find(g => g.id === groupId);
    if (groupId && !group) return;
    const token = ++navigation.current;
    const sameSurface = captureCenterSelection();
    const current = () => token === navigation.current && (!start || sameSurface());
    picking.current = true;
    try {
      const title = group ? t("chat.addToGroup", { name: group.name }) : t("chat.addWorkspace");
      // Empty group + chat has one explicit destination. The regular add
      // button and first-run onboarding keep their multi-directory behavior.
      const paths = group && start ? [await pickDirectory(title)] : await pickDirectories(title);
      if (!current() || !paths.length || !paths[0]) return;
      const [path] = await before.addWorkspaces(paths.filter((p): p is string => !!p), groupId);
      if (!path || !current()) return;
      const state = useChatStore.getState();
      const row = state.workspaces.find(w => w.path === path);
      if (groupId && (row?.groupId !== groupId || !state.workspaceGroups.some(g => g.id === groupId))) return;
      if (start) open(path);
      else if (groupId && row) setRevealWorkspace({ id: row.id });
    } catch (error) {
      reportWorkspaceError(error);
    } finally {
      picking.current = false;
    }
  }, [open, t, navigation]);

  const handleAddWorkspace = useCallback(() => add(undefined, false), [add]);
  const handleCreateGroup = useCallback((name: string) => {
    const trimmed = name.trim();
    const state = useChatStore.getState();
    if (!trimmed) return t("settings.groupNameRequired");
    if (state.workspaceGroups.some(g => g.name === trimmed)) return t("settings.groupNameDuplicate");
    void state.createWorkspaceGroup(trimmed).catch(reportWorkspaceError);
    return null;
  }, [t]);

  const handleNewSession = useCallback(() => {
    const state = useChatStore.getState();
    if (state.unavailableNewChat) return;
    const current = state.workspaces.find(w => w.path === state.active?.workspacePath);
    if (current && !state.archivedWorkspaces.includes(current.id)) return open(current.path);
    if (firstWorkspaceId) return handleNewSessionInWorkspace(firstWorkspaceId);
    return add(undefined, true);
  }, [firstWorkspaceId, handleNewSessionInWorkspace, open, add]);

  const handleGroupAction = useCallback<WorkspaceGroupHandler>((groupId, action) => {
    const section = sections?.find(s => s.id === groupId);
    if (!section) return;
    if (action === "newSession") {
      const state = useChatStore.getState();
      if (state.unavailableNewChat) return;
      // Worktrees appear in their parent's section even without their own groupId.
      const rows = section.repos.flatMap(r => [r, ...(r.worktrees ?? [])]);
      if (!rows.length) return add(groupId, true);
      const target = rows.find(r => r.path === state.active?.workspacePath) ?? rows[0];
      if (target.id) handleNewSessionInWorkspace(target.id);
      return;
    }
    if (action === "add") return add(groupId, false);
    setDialog({ kind: "workspaceGroup", groupId, action });
  }, [sections, add, handleNewSessionInWorkspace, setDialog]);

  return {
    handleAddWorkspace, handleNewSession, handleNewSessionInWorkspace, handleGroupAction, handleCreateGroup,
    revealWorkspace,
  };
}
