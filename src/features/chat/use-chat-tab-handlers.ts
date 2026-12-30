import { SUBAGENTS_WORKBENCH_TAB_KEY, useSubagentWorkbenchStore } from "@/features/subagents/store";
import { useCallback } from "react";
import { BROWSER_TAB_PREFIX, type BrowserTab } from "@/features/browser/store";
import { PLUGIN_TAB_PREFIX } from "@/features/plugins/runtime/center-tabs";
import { MISSION_WORKBENCH_TAB_KEY, useMissionStore } from "@/features/mission/store";
import { PLUGIN_HUB_TAB_KEY, usePluginHubStore } from "@/features/plugins/hub/store";
import { RELEASE_NOTES_TAB_KEY, useReleaseNotesTabStore } from "@/features/update/notes-tab";
import type { ActiveSession } from "./store";
import type { ChatPageDialog } from "./ChatPageDialogs";

// File tabs share the session tab strip; their keys are prefixed so select /
// close handlers can route them to the files store instead of the chat store.
export const FILE_TAB_PREFIX = "file:";
// The changes diff opens as a center tab too; a single instance at a time.
export const DIFF_TAB_KEY = "diff:";

/** One session tab's strip item; the handlers route on `key` and act on
 *  `tab`. */
interface SessionTabItem {
  key: string;
  engine: string;
  label: string;
  streaming: boolean;
  unseen: boolean;
  tab: ActiveSession;
}

/** Tab-kind routing shared by select/close/reorder: keys carry a prefix so
 *  each kind lands in its own store. */
type TabKind = "session" | "file" | "browser" | "plugin" | "hub" | "mission" | "subagents" | "notes";

function tabKindOf(key: string): TabKind {
  if (key.startsWith(BROWSER_TAB_PREFIX)) return "browser";
  if (key.startsWith(PLUGIN_TAB_PREFIX)) return "plugin";
  if (key === PLUGIN_HUB_TAB_KEY) return "hub";
  if (key === MISSION_WORKBENCH_TAB_KEY) return "mission";
  if (key === SUBAGENTS_WORKBENCH_TAB_KEY) return "subagents";
  if (key === RELEASE_NOTES_TAB_KEY) return "notes";
  if (key.startsWith(FILE_TAB_PREFIX)) return "file";
  return "session";
}

/** Index a dragged tab lands at: after-target drops shift one past the
 *  target, and dragging downward pulls the vacated slot back one. */
function dropTargetIndex(from: number, target: number, before: boolean): number {
  const to = target + (before ? 0 : 1);
  return from >= 0 && from < to ? to - 1 : to;
}

interface ChatTabHandlerDeps {
  setDialog: (dialog: ChatPageDialog) => void;
  tabItems: Array<{ key: string }>;
  sessionTabItems: SessionTabItem[];
  activeTabKey: string | null;
  // Session tabs (chat store).
  focusTab: (engine: string, sessionId: string | null, workspacePath: string) => void;
  closeTab: (engine: string, sessionId: string | null, workspacePath: string) => void;
  moveTab: (engine: string, sessionId: string | null, workspacePath: string, toIndex: number) => void;
  // File tabs (files store).
  openFiles: string[];
  dirtyPaths: Record<string, true>;
  activateFile: (path: string) => void;
  clearActiveFile: () => void;
  closeFile: (path: string) => void;
  moveOpenFile: (path: string, toIndex: number) => void;
  // Diff tab (git store).
  closeDiff: () => void;
  // Browser tabs (browser store).
  browserTabs: BrowserTab[];
  activateBrowserTab: (id: string) => void;
  deactivateBrowserTab: () => void;
  closeBrowserTab: (id: string) => void;
  moveBrowserTab: (id: string, toIndex: number) => void;
  // Plugin center tabs (plugin tabs store).
  pluginTabs: string[];
  activatePluginTab: (id: string) => void;
  deactivatePluginTab: () => void;
  closePluginTab: (id: string) => void;
  movePluginTab: (id: string, toIndex: number) => void;
}

function useTabSelection(deps: ChatTabHandlerDeps) {
  const {
    sessionTabItems, focusTab, activateFile, clearActiveFile, closeDiff, activateBrowserTab,
    deactivateBrowserTab, activatePluginTab, deactivatePluginTab,
  } = deps;
  const handleTabSelect = useCallback(
    (tabKey: string) => {
      // The diff tab is already the active center view while diffView is set.
      if (tabKey === DIFF_TAB_KEY) return;
      // Selecting any other tab dismisses the diff so the tab shows.
      closeDiff();
      const kind = tabKindOf(tabKey);
      if (kind === "hub") {
        clearActiveFile();
        deactivateBrowserTab();
        deactivatePluginTab();
        useMissionStore.getState().deactivate();
        useSubagentWorkbenchStore.getState().deactivate();
        useReleaseNotesTabStore.getState().deactivate();
        usePluginHubStore.getState().activate();
        return;
      }
      if (kind === "mission") {
        clearActiveFile();
        deactivateBrowserTab();
        deactivatePluginTab();
        usePluginHubStore.getState().deactivate();
        useSubagentWorkbenchStore.getState().deactivate();
        useReleaseNotesTabStore.getState().deactivate();
        useMissionStore.getState().activate();
        return;
      }
      if (kind === "subagents") {
        clearActiveFile();
        deactivateBrowserTab();
        deactivatePluginTab();
        usePluginHubStore.getState().deactivate();
        useMissionStore.getState().deactivate();
        useReleaseNotesTabStore.getState().deactivate();
        useSubagentWorkbenchStore.getState().activate();
        return;
      }
      if (kind === "notes") {
        clearActiveFile();
        deactivateBrowserTab();
        deactivatePluginTab();
        usePluginHubStore.getState().deactivate();
        useMissionStore.getState().deactivate();
        useSubagentWorkbenchStore.getState().deactivate();
        useReleaseNotesTabStore.getState().activate();
        return;
      }
      useMissionStore.getState().deactivate();
      useSubagentWorkbenchStore.getState().deactivate();
      usePluginHubStore.getState().deactivate();
      useReleaseNotesTabStore.getState().deactivate();
      if (kind === "browser") {
        clearActiveFile();
        deactivatePluginTab();
        activateBrowserTab(tabKey.slice(BROWSER_TAB_PREFIX.length));
        return;
      }
      deactivateBrowserTab();
      if (kind === "plugin") {
        clearActiveFile();
        activatePluginTab(tabKey.slice(PLUGIN_TAB_PREFIX.length));
        return;
      }
      deactivatePluginTab();
      if (kind === "file") {
        activateFile(tabKey.slice(FILE_TAB_PREFIX.length));
        return;
      }
      clearActiveFile();
      const item = sessionTabItems.find((i) => i.key === tabKey);
      if (item) focusTab(item.tab.engine, item.tab.sessionId, item.tab.workspacePath);
    },
    [sessionTabItems, focusTab, activateFile, clearActiveFile, closeDiff, activateBrowserTab, deactivateBrowserTab, activatePluginTab, deactivatePluginTab],
  );
  return handleTabSelect;
}

function useTabClose(deps: ChatTabHandlerDeps) {
  const {
    setDialog, sessionTabItems, closeTab, dirtyPaths, closeFile, closeDiff, closeBrowserTab,
    closePluginTab,
  } = deps;
  const handleTabClose = useCallback(
    (tabKey: string) => {
      if (tabKey === DIFF_TAB_KEY) {
        closeDiff();
        return;
      }
      const kind = tabKindOf(tabKey);
      if (kind === "hub") {
        usePluginHubStore.getState().close();
        return;
      }
      if (kind === "mission") {
        useMissionStore.getState().close();
        return;
      }
      if (kind === "subagents") {
        useSubagentWorkbenchStore.getState().close();
        return;
      }
      if (kind === "notes") {
        useReleaseNotesTabStore.getState().close();
        return;
      }
      if (kind === "browser") {
        closeBrowserTab(tabKey.slice(BROWSER_TAB_PREFIX.length));
        return;
      }
      if (kind === "plugin") {
        closePluginTab(tabKey.slice(PLUGIN_TAB_PREFIX.length));
        return;
      }
      if (kind === "file") {
        const path = tabKey.slice(FILE_TAB_PREFIX.length);
        if (dirtyPaths[path]) setDialog({ kind: "closeFile", path });
        else closeFile(path);
        return;
      }
      const item = sessionTabItems.find((i) => i.key === tabKey);
      if (item) closeTab(item.tab.engine, item.tab.sessionId, item.tab.workspacePath);
    },
    [sessionTabItems, closeTab, closeFile, dirtyPaths, closeDiff, setDialog, closeBrowserTab, closePluginTab],
  );
  return handleTabClose;
}

function useTabReorder(deps: ChatTabHandlerDeps) {
  const {
    sessionTabItems, moveTab, openFiles, moveOpenFile, browserTabs, moveBrowserTab, pluginTabs,
    movePluginTab,
  } = deps;
  // Drag-reorder stays within each tab-kind group (sessions, files,
  // browsers each reorder in their own store); cross-group drops are
  // ignored.
  const handleTabReorder = useCallback(
    (draggedKey: string, targetKey: string, before: boolean) => {
      if (draggedKey === DIFF_TAB_KEY || targetKey === DIFF_TAB_KEY) return;
      const kind = tabKindOf(draggedKey);
      if (kind !== tabKindOf(targetKey)) return;
      // 任务工作台、子智能体工作台、插件中心与版本更新说明是单实例页签，不参与拖拽排序。
      if (kind === "mission" || kind === "subagents" || kind === "hub" || kind === "notes") return;
      if (kind === "browser") {
        const draggedId = draggedKey.slice(BROWSER_TAB_PREFIX.length);
        const targetId = targetKey.slice(BROWSER_TAB_PREFIX.length);
        const from = browserTabs.findIndex((t) => t.id === draggedId);
        const target = browserTabs.findIndex((t) => t.id === targetId);
        moveBrowserTab(draggedId, dropTargetIndex(from, target, before));
        return;
      }
      if (kind === "plugin") {
        const draggedId = draggedKey.slice(PLUGIN_TAB_PREFIX.length);
        const targetId = targetKey.slice(PLUGIN_TAB_PREFIX.length);
        const from = pluginTabs.indexOf(draggedId);
        const target = pluginTabs.indexOf(targetId);
        movePluginTab(draggedId, dropTargetIndex(from, target, before));
        return;
      }
      if (kind === "file") {
        const draggedPath = draggedKey.slice(FILE_TAB_PREFIX.length);
        const targetPath = targetKey.slice(FILE_TAB_PREFIX.length);
        const from = openFiles.indexOf(draggedPath);
        const target = openFiles.indexOf(targetPath);
        moveOpenFile(draggedPath, dropTargetIndex(from, target, before));
        return;
      }
      const from = sessionTabItems.findIndex((i) => i.key === draggedKey);
      const target = sessionTabItems.findIndex((i) => i.key === targetKey);
      const dragged = sessionTabItems[from]?.tab;
      if (!dragged || target < 0) return;
      moveTab(dragged.engine, dragged.sessionId, dragged.workspacePath, dropTargetIndex(from, target, before));
    },
    [openFiles, moveOpenFile, sessionTabItems, moveTab, browserTabs, moveBrowserTab, pluginTabs, movePluginTab],
  );
  return handleTabReorder;
}

function useCloseTabsByKey(deps: ChatTabHandlerDeps) {
  const {
    setDialog, sessionTabItems, closeTab, openFiles, dirtyPaths, closeFile, closeDiff,
    browserTabs, closeBrowserTab, pluginTabs, closePluginTab,
  } = deps;
  // Close a specific list of tab keys with the unified invariant:
  // - Close matching singleton tabs (diff, mission, hub, notes)
  // - Close matching session tabs (unless streaming)
  // - Close matching browser and plugin tabs
  // - Close matching clean files; prompt on the first dirty file
  const closeKeys = useCallback(
    (keysToClose: string[]) => {
      const keysSet = new Set(keysToClose);
      if (keysSet.has(DIFF_TAB_KEY)) closeDiff();
      if (keysSet.has(MISSION_WORKBENCH_TAB_KEY)) useMissionStore.getState().close();
      if (keysSet.has(SUBAGENTS_WORKBENCH_TAB_KEY)) useSubagentWorkbenchStore.getState().close();
      if (keysSet.has(PLUGIN_HUB_TAB_KEY)) usePluginHubStore.getState().close();
      if (keysSet.has(RELEASE_NOTES_TAB_KEY)) useReleaseNotesTabStore.getState().close();
      for (const item of sessionTabItems) {
        if (keysSet.has(item.key) && !item.streaming) {
          closeTab(item.tab.engine, item.tab.sessionId, item.tab.workspacePath);
        }
      }
      for (const tab of browserTabs) {
        if (keysSet.has(BROWSER_TAB_PREFIX + tab.id)) {
          closeBrowserTab(tab.id);
        }
      }
      for (const id of pluginTabs) {
        if (keysSet.has(PLUGIN_TAB_PREFIX + id)) {
          closePluginTab(id);
        }
      }
      const matchingFiles = openFiles.filter((path) => keysSet.has(FILE_TAB_PREFIX + path));
      const dirty = matchingFiles.filter((path) => dirtyPaths[path]);
      for (const path of matchingFiles) {
        if (!dirtyPaths[path]) closeFile(path);
      }
      if (dirty[0]) setDialog({ kind: "closeFile", path: dirty[0] });
    },
    [
      closeDiff,
      sessionTabItems,
      closeTab,
      browserTabs,
      closeBrowserTab,
      pluginTabs,
      closePluginTab,
      openFiles,
      dirtyPaths,
      closeFile,
      setDialog,
    ],
  );
  return closeKeys;
}

/** Select/close/reorder/close-all/close-inactive for the center tab strip.
 *  Each tab kind routes to its own store behind its key prefix; the kinds
 *  are mutually exclusive in the center area (selecting one deactivates the
 *  others). */
export function useChatTabHandlers(deps: ChatTabHandlerDeps) {
  const { tabItems, activeTabKey } = deps;
  const handleTabSelect = useTabSelection(deps);
  const handleTabClose = useTabClose(deps);
  const handleTabReorder = useTabReorder(deps);
  const closeKeys = useCloseTabsByKey(deps);
  const handleTabCloseAll = useCallback(() => {
    closeKeys(tabItems.map((t) => t.key));
  }, [closeKeys, tabItems]);

  const handleTabCloseInactive = useCallback(
    (targetKey?: string) => {
      const preserve = targetKey ?? activeTabKey;
      if (!preserve || !tabItems.some((t) => t.key === preserve)) return;
      closeKeys(tabItems.map((t) => t.key).filter((k) => k !== preserve));
    },
    [activeTabKey, closeKeys, tabItems],
  );

  const handleTabCloseLeft = useCallback(
    (targetKey: string) => {
      const index = tabItems.findIndex((t) => t.key === targetKey);
      if (index <= 0) return;
      closeKeys(tabItems.slice(0, index).map((t) => t.key));
    },
    [closeKeys, tabItems],
  );

  const handleTabCloseRight = useCallback(
    (targetKey: string) => {
      const index = tabItems.findIndex((t) => t.key === targetKey);
      if (index < 0 || index >= tabItems.length - 1) return;
      closeKeys(tabItems.slice(index + 1).map((t) => t.key));
    },
    [closeKeys, tabItems],
  );
  return {
    handleTabSelect,
    handleTabClose,
    handleTabCloseAll,
    handleTabCloseInactive,
    handleTabCloseLeft,
    handleTabCloseRight,
    handleTabReorder,
  };
}
