import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ComposerInputHandle } from "@/components/application/ai-chat/ai-chat-composer";
import type { AiChatRepoSection, WorkspaceGroupHandler } from "@/components/application/ai-chat/sidebar-types";
import { useFilesStore } from "@/features/files/store";
import { errorText } from "@/lib/errors";
import { isWeb, pickDirectories, pickDirectory } from "@/lib/platform";
import type { ChatPageDialog } from "./ChatPageDialogs";
import { captureCenterSelection, dismissCenterSurfaces } from "./center-surfaces";
import { focusComposerWhenVisible } from "./focus-composer";
import { useChatStore } from "./store";

interface Options {
  activeTabKey?: string | null;
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
  collapseSidebarOnMobile: () => void;
  setDialog: (dialog: ChatPageDialog) => void;
}

export function reportWorkspaceError(error: unknown) {
  useChatStore.setState({ actionError: errorText(error) });
}

/** The chooser is transient. Keep the current tab and its surface intact until
 * startNewChat accepts a workspace (including a possible engine prompt). */
export function useNewChatActions(
  { activeTabKey, composerInputRef, collapseSidebarOnMobile, setDialog }: Options,
  sections: AiChatRepoSection[] | undefined,
  visibleCount: number,
  request: React.MutableRefObject<number>,
) {
  const { t } = useTranslation();
  const [workspacePicker, setPicker] = useState<{ groupId: string | null; createdGroupId?: string } | null>(null);
  const [revealWorkspace, setRevealWorkspace] = useState<{ id: string } | null>(null);
  const picking = useRef(false);
  const closeWorkspacePicker = useCallback(() => {
    request.current++;
    setPicker(null);
  }, [request]);
  // A tab key alone cannot identify a navigation. The same conversation
  // can receive its native id, and a file can switch placement mid-picker.
  const fileSplit = useFilesStore(s => s.fileSplit);
  const sameSelection = useRef<() => boolean>();
  useLayoutEffect(() => {
    if (sameSelection.current && !sameSelection.current()) closeWorkspacePicker();
    sameSelection.current = captureCenterSelection();
  }, [activeTabKey, fileSplit, closeWorkspacePicker]);

  const scope = workspacePicker?.groupId;
  useEffect(() => {
    if (scope && !sections?.some(s => s.id === scope)) closeWorkspacePicker();
  }, [scope, sections, closeWorkspacePicker]);

  const open = useCallback((path: string) => {
    const state = useChatStore.getState();
    const row = state.workspaces.find(w => w.path === path);
    if (row && state.archivedWorkspaces.includes(row.id)) return;
    state.startNewChat(path, undefined, () => {
      closeWorkspacePicker();
      dismissCenterSurfaces("keepSplit");
      if (row) setRevealWorkspace({ id: row.id });
      focusComposerWhenVisible(composerInputRef);
      collapseSidebarOnMobile();
    });
  }, [closeWorkspacePicker, collapseSidebarOnMobile, composerInputRef]);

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
    const token = ++request.current;
    const sameSurface = captureCenterSelection();
    const current = () => token === request.current && (!start || sameSurface());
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
  }, [open, t, request]);

  const handleAddWorkspace = useCallback(() => add(undefined, false), [add]);
  const choose = useCallback((groupId: string | null) => {
    request.current++;
    setPicker({ groupId });
    collapseSidebarOnMobile();
  }, [collapseSidebarOnMobile, request]);
  // Keep validation in the inline editor. After a successful creation the
  // fresh empty group should be reachable even in a long or filtered list.
  const handleCreateGroup = useCallback((name: string) => {
    const trimmed = name.trim();
    const state = useChatStore.getState();
    if (!trimmed) return t("settings.groupNameRequired");
    if (state.workspaceGroups.some(g => g.name === trimmed)) return t("settings.groupNameDuplicate");
    const token = ++request.current;
    void state.createWorkspaceGroup(trimmed).then(group => {
      if (!isWeb && group && token === request.current) {
        setPicker({ groupId: null, createdGroupId: group.id });
        collapseSidebarOnMobile();
      }
    }).catch(reportWorkspaceError);
    return null;
  }, [collapseSidebarOnMobile, t, request]);

  const needsWorkspaceChoice = !!sections?.length || visibleCount > 1;
  const handleNewSession = useCallback(() => {
    const state = useChatStore.getState();
    if (state.unavailableNewChat) return;
    if (needsWorkspaceChoice) return choose(null);
    const only = state.workspaces.find(w => !state.archivedWorkspaces.includes(w.id));
    if (only) return open(only.path);
    return add(undefined, true);
  }, [needsWorkspaceChoice, choose, open, add]);

  const handleGroupAction = useCallback<WorkspaceGroupHandler>((groupId, action) => {
    const section = sections?.find(s => s.id === groupId);
    if (!section) return;
    if (action === "newSession") {
      const rows = section.repos.flatMap(r => [r, ...(r.worktrees ?? [])]);
      if (!rows.length) return add(groupId, true);
      if (rows.length === 1 && rows[0].id) return handleNewSessionInWorkspace(rows[0].id);
      return choose(groupId);
    }
    if (action === "add") return add(groupId, false);
    setDialog({ kind: "workspaceGroup", groupId, action });
  }, [sections, add, choose, handleNewSessionInWorkspace, setDialog]);

  return {
    handleAddWorkspace, handleNewSession, handleNewSessionInWorkspace, handleGroupAction, handleCreateGroup,
    workspacePicker, closeWorkspacePicker, needsWorkspaceChoice, revealWorkspace,
  };
}
