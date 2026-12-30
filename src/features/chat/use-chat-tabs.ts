import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import FileText from "lucide-react/dist/esm/icons/file-text";
import GitBranch from "lucide-react/dist/esm/icons/git-branch";
import Globe from "lucide-react/dist/esm/icons/globe";
import LayoutGrid from "lucide-react/dist/esm/icons/layout-grid";
import Bot from "lucide-react/dist/esm/icons/bot";
import Network from "lucide-react/dist/esm/icons/network";
import Sparkles from "lucide-react/dist/esm/icons/sparkles";
import { BROWSER_TAB_PREFIX, useBrowserStore, type BrowserTab } from "@/features/browser/store";
import { browserTabLabel } from "@/features/browser/address";
import { useBetaFeature } from "@/features/settings/beta-features";
import { MISSION_WORKBENCH_TAB_KEY, useMissionStore } from "@/features/mission/store";
import { PLUGIN_HUB_TAB_KEY, usePluginHubStore } from "@/features/plugins/hub/store";
import { SUBAGENTS_WORKBENCH_TAB_KEY, useSubagentWorkbenchStore } from "@/features/subagents/store";
import { centerTabRegistry, useRegistry } from "@ccgui/plugin-sdk";
import type { LucideIcon } from "lucide-react";
import { PLUGIN_TAB_PREFIX, usePluginTabsStore } from "@/features/plugins/runtime/center-tabs";
import { RELEASE_NOTES_TAB_KEY, useReleaseNotesTabStore } from "@/features/update/notes-tab";
import { fileName, useFilesStore } from "@/features/files/store";
import { useGitStore, type DiffTarget } from "@/features/git/store";
import type { SessionMeta } from "@/lib/ipc";
import { catalogThreadId, sessionsByKey } from "./store/session-utils";
import { sessionTitle } from "@/lib/session-title";
import { sessionKey, useChatStore, type ActiveSession } from "./store";
import type { ChatPageDialog } from "./ChatPageDialogs";
import { DIFF_TAB_KEY, FILE_TAB_PREFIX, useChatTabHandlers } from "./use-chat-tab-handlers";

// Stable empty list for a hidden beta entry: keeps the tab memos from
// recomputing on every render while the flag is off.
const NO_BROWSER_TABS: BrowserTab[] = [];

export interface UseChatTabsResult {
  tabItems: Array<{
    key: string;
    label: string;
    title?: string;
    icon?: LucideIcon;
    engine?: string;
    streaming: boolean;
    retrying?: boolean;
    unseen?: boolean;
    unread?: string;
    dirty?: boolean;
    session?: ActiveSession;
  }>;
  activeTabKey: string | null;
  handleTabSelect: (tabKey: string) => void;
  handleTabClose: (tabKey: string) => void;
  handleTabCloseAll: () => void;
  handleTabCloseInactive: (targetKey?: string) => void;
  handleTabCloseLeft: (targetKey: string) => void;
  handleTabCloseRight: (targetKey: string) => void;
  handleTabReorder: (draggedKey: string, targetKey: string, before: boolean) => void;
  sessionById: ReadonlyMap<string, SessionMeta>;
  openFiles: string[];
  activeFilePath: string | null;
  browserTabs: BrowserTab[];
  activeBrowserId: string | null;
  pluginTabs: string[];
  activePluginTabId: string | null;
  pluginHubOpen: boolean;
  pluginHubActive: boolean;
  missionOpen: boolean;
  missionActive: boolean;
  notesOpen: boolean;
  notesActive: boolean;
  subagentsOpen: boolean;
  subagentsActive: boolean;
  diffView: { workspacePath: string; target: DiffTarget } | null;
  closeDiff: () => void;
}

function useTabSources() {
  const { t } = useTranslation();
  const { active, openTabs, sessions, unseen } = useChatStore(
    useShallow((s) => ({
      active: s.active,
      openTabs: s.openTabs,
      sessions: s.sessions,
      unseen: s.unseen,
    })),
  );
  const { focusTab, closeTab, moveTab } = useChatStore(
    useShallow((s) => ({
      focusTab: s.focusTab,
      closeTab: s.closeTab,
      moveTab: s.moveTab,
    })),
  );
  // Open file tabs render alongside the session tabs in the center area.
  const { openFiles, fileStates, activeFilePath, dirtyPaths, activateFile, clearActiveFile, closeFile, moveOpenFile } =
    useFilesStore(
      useShallow((s) => ({
        openFiles: s.openFiles,
        fileStates: s.fileStates,
        activeFilePath: s.activeFilePath,
        dirtyPaths: s.dirtyPaths,
        activateFile: s.activateFile,
        clearActiveFile: s.clearActiveFile,
        closeFile: s.closeFile,
        moveOpenFile: s.moveOpenFile,
      })),
    );
  // Center diff, opened from the changes panel's file rows.
  const diffView = useGitStore((s) => s.diffView);
  const closeDiff = useGitStore((s) => s.closeDiff);
  // Plugin center tabs (SDK 0.3.12 ui:center-tab): definitions in the SDK
  // registry, open instances in the plugin tabs store. Stale ids (plugin
  // unloaded with a tab open) drop read-side via registry membership.
  const { pluginTabs, activePluginTabIdRaw, activatePluginTab, deactivatePluginTab, closePluginTab, movePluginTab } =
    usePluginTabsStore(
      useShallow((s) => ({
        pluginTabs: s.tabs,
        activePluginTabIdRaw: s.activeId,
        activatePluginTab: s.activate,
        deactivatePluginTab: s.deactivate,
        closePluginTab: s.closeTab,
        movePluginTab: s.moveTab,
      })),
    );
  const centerTabDefs = useRegistry(centerTabRegistry);
  // Browser tabs share the strip too; keyed by id behind BROWSER_TAB_PREFIX.
  const { browserTabs, activeBrowserId, activateBrowserTab, deactivateBrowserTab, closeBrowserTab, moveBrowserTab } =
    useBrowserStore(
      useShallow((s) => ({
        browserTabs: s.tabs,
        activeBrowserId: s.activeId,
        activateBrowserTab: s.activate,
        deactivateBrowserTab: s.deactivate,
        closeBrowserTab: s.closeTab,
        moveBrowserTab: s.moveTab,
      })),
    );
  // 任务工作台中心页签（单实例）：开关与激活态都在 mission store。
  const missionOpen = useMissionStore((s) => s.open);
  const missionActive = useMissionStore((s) => s.active);
  // 插件中心页签（原生单实例）：侧栏「插件」入口的落地页。
  const hubOpen = usePluginHubStore((s) => s.open);
  const hubActive = usePluginHubStore((s) => s.active);
  // 版本更新说明页签（原生单实例）：更新检查发现新版本时自动打开，升级后首启
  // 也可能带着未读标记出现（见 upgrade-announcement.ts）。
  const notesOpen = useReleaseNotesTabStore((s) => s.open);
  const notesActive = useReleaseNotesTabStore((s) => s.active);
  const notesUnread = useReleaseNotesTabStore((s) => s.unreadVersion);
  // 子智能体工作台中心页签（原生单实例，常驻开放，不走内测开关）。
  const subagentsOpen = useSubagentWorkbenchStore((s) => s.open);
  const subagentsActive = useSubagentWorkbenchStore((s) => s.active);
  // 内测入口关闭时对应的中心面整体隐藏（store 状态保留，重新开启即恢复）。
  const browserEntryEnabled = useBetaFeature("newBrowser");
  const missionEntryEnabled = useBetaFeature("missionWorkbench");
  const visibleBrowserTabs = browserEntryEnabled ? browserTabs : NO_BROWSER_TABS;
  const visibleActiveBrowserId = browserEntryEnabled ? activeBrowserId : null;
  const visibleMissionOpen = missionEntryEnabled && missionOpen;
  const visibleMissionActive = missionEntryEnabled && missionActive;
  return {
    t, active, openTabs, sessions, unseen, focusTab, closeTab, moveTab,
    openFiles, fileStates, activeFilePath, dirtyPaths, activateFile, clearActiveFile, closeFile, moveOpenFile,
    diffView, closeDiff, centerTabDefs,
    pluginTabs, activePluginTabIdRaw, activatePluginTab, deactivatePluginTab, closePluginTab, movePluginTab,
    browserTabs, activateBrowserTab, deactivateBrowserTab, closeBrowserTab, moveBrowserTab,
    hubOpen, hubActive, notesOpen, notesActive, notesUnread,
    visibleBrowserTabs, visibleActiveBrowserId, visibleMissionOpen, visibleMissionActive, subagentsOpen, subagentsActive,
  };
}

type TabSources = ReturnType<typeof useTabSources>;

function useSessionItems({ t, sessions, openTabs, unseen }: TabSources) {
  // Flat streaming map: its reference changes only when a session actually
  // starts/stops streaming, so these selectors do not rescan bySession on
  // every per-frame stream flush.
  const streamingByKey = useChatStore((s) => s.streamingByKey);
  const retryingByKey = useChatStore((s) => s.retryingByKey);
  const sessionById = sessionsByKey(sessions);
  const sessionTabItems = useMemo(
    () =>
      openTabs.map((tab) => {
        const key = sessionKey(tab.engine, tab.sessionId, tab.workspacePath);
        const meta = tab.sessionId ? sessionById.get(catalogThreadId(sessionById, key, tab.workspacePath)) : undefined;
        return {
          key,
          // 会话身份随页签带下去：向下拖出页签条即分屏（split/drag.tsx）。
          session: tab,
          engine: tab.engine,
          label: meta ? sessionTitle(meta, "") || t("chat.untitledSession") : t("chat.newChat"),
          streaming: streamingByKey[key] === true,
          retrying: retryingByKey[key] === true,
          unseen: unseen[`${tab.engine}/${tab.sessionId}`] ?? false,
          tab,
        };
      }),
    [openTabs, sessionById, streamingByKey, retryingByKey, t, unseen],
  );
  return { sessionById, sessionTabItems };
}

function useDocumentItems({
  t, openFiles, fileStates, dirtyPaths, pluginTabs, centerTabDefs,
  activePluginTabIdRaw, visibleBrowserTabs,
}: TabSources) {
  // File tabs trail the session tabs in the same strip.
  const fileTabItems = useMemo(
    () =>
      openFiles.map((path) => ({
        key: FILE_TAB_PREFIX + path,
        label: fileStates[path]?.name ?? fileName(path),
        title: fileStates[path]?.sourcePath ?? path,
        icon: FileText,
        streaming: false,
        dirty: !!dirtyPaths[path],
      })),
    [openFiles, fileStates, dirtyPaths],
  );
  // Plugin tabs trail the browser tabs in the same strip.
  const pluginTabItems = useMemo(
    () =>
      pluginTabs.flatMap((id) => {
        const def = centerTabDefs.find((d) => d.id === id);
        if (!def) return [];
        const title = def.title();
        return [
          {
            key: PLUGIN_TAB_PREFIX + id,
            label: title,
            title,
            // SDK 插件图标是宽松 ComponentType；宿主页签条按 Lucide 渲染。
            icon: def.icon as LucideIcon | undefined,
            streaming: false,
          },
        ];
      }),
    [pluginTabs, centerTabDefs],
  );
  // The active plugin tab only counts while its definition still exists.
  const activePluginTabId =
    activePluginTabIdRaw && centerTabDefs.some((d) => d.id === activePluginTabIdRaw)
      ? activePluginTabIdRaw
      : null;
  // Browser tabs trail the file tabs in the same strip.
  const browserTabItems = useMemo(
    () =>
      visibleBrowserTabs.map((tab) => ({
        key: BROWSER_TAB_PREFIX + tab.id,
        label: browserTabLabel(tab, t("browser.newTab")),
        title: tab.url,
        icon: Globe,
        streaming: false,
      })),
    [visibleBrowserTabs, t],
  );
  return { fileTabItems, pluginTabItems, activePluginTabId, browserTabItems };
}

function useSingletonItems({ t, hubOpen, visibleMissionOpen, subagentsOpen, notesOpen, notesUnread }: TabSources) {
  // 插件中心页签插在 SDK 插件页签之后、任务工作台之前。
  const hubTabItems = useMemo(
    () =>
      hubOpen
        ? [
            {
              key: PLUGIN_HUB_TAB_KEY,
              label: t("plugins.hub.title"),
              title: t("plugins.hub.title"),
              icon: LayoutGrid as LucideIcon,
              streaming: false,
            },
          ]
        : [],
    [hubOpen, t],
  );
  // 任务工作台页签插在插件页签之后、差异页签之前。
  const missionTabItems = useMemo(
    () =>
      visibleMissionOpen
        ? [
            {
              key: MISSION_WORKBENCH_TAB_KEY,
              label: t("mission.title"),
              title: t("mission.title"),
              icon: Network as LucideIcon,
              streaming: false,
            },
          ]
        : [],
    [visibleMissionOpen, t],
  );
  // 子智能体工作台页签紧跟在任务工作台之后、版本更新说明之前。
  const subagentsTabItems = useMemo(
    () =>
      subagentsOpen
        ? [
            {
              key: SUBAGENTS_WORKBENCH_TAB_KEY,
              label: t("subagents.title"),
              title: t("subagents.title"),
              icon: Bot as LucideIcon,
              streaming: false,
            },
          ]
        : [],
    [subagentsOpen, t],
  );
  // 版本更新说明页签排在最尾：它由更新检查自动弹出，不插到用户自己的页签中间。
  const notesTabItems = useMemo(
    () =>
      notesOpen
        ? [
            {
              key: RELEASE_NOTES_TAB_KEY,
              label: t("changelog.title"),
              title: t("changelog.title"),
              icon: Sparkles as LucideIcon,
              streaming: false,
              // 升级后首启的未读标记：页签挂强调色圆点，关掉页签即消失。
              unread: notesUnread ? t("changelog.newVersion") : undefined,
            },
          ]
        : [],
    [notesOpen, notesUnread, t],
  );
  return { hubTabItems, missionTabItems, subagentsTabItems, notesTabItems };
}

/** The active center tab key: diff wins, then the mutually exclusive
 *  browser/plugin/file surfaces, then the chat session. A browser tab and
 *  a file tab are never active at once (handleTabSelect enforces it), so
 *  this precedence is only a tie-breaker for restores. */
function activeCenterTabKey({
  diffView,
  activeBrowserId,
  activePluginTabId,
  hubActive,
  missionActive,
  notesActive,
  subagentsActive,
  activeFilePath,
  active,
}: {
  diffView: unknown;
  activeBrowserId: string | null;
  activePluginTabId: string | null;
  hubActive: boolean;
  missionActive: boolean;
  notesActive: boolean;
  subagentsActive: boolean;
  activeFilePath: string | null;
  active: ActiveSession | null;
}): string | null {
  if (diffView) return DIFF_TAB_KEY;
  if (activeBrowserId) return BROWSER_TAB_PREFIX + activeBrowserId;
  if (activePluginTabId) return PLUGIN_TAB_PREFIX + activePluginTabId;
  if (hubActive) return PLUGIN_HUB_TAB_KEY;
  if (missionActive) return MISSION_WORKBENCH_TAB_KEY;
  if (subagentsActive) return SUBAGENTS_WORKBENCH_TAB_KEY;
  if (notesActive) return RELEASE_NOTES_TAB_KEY;
  if (activeFilePath) return FILE_TAB_PREFIX + activeFilePath;
  return active ? sessionKey(active.engine, active.sessionId, active.workspacePath) : null;
}

/** Center tab strip data: session/file/diff tab items, the active key, and
 * the select/close/reorder handlers routing each tab kind to its store.
 * Sidebar/tab-strip slices are low-frequency — they change only on
 * navigation or a list refresh. */
export function useChatTabs({
  setDialog,
}: {
  setDialog: (dialog: ChatPageDialog) => void;
}): UseChatTabsResult {
  const sources = useTabSources();
  const {
    active, diffView, closeDiff, activeFilePath, openFiles, visibleActiveBrowserId, visibleBrowserTabs,
    pluginTabs, hubOpen, hubActive, visibleMissionOpen, visibleMissionActive, subagentsActive, subagentsOpen, notesOpen, notesActive,
  } = sources;
  const { sessionById, sessionTabItems } = useSessionItems(sources);
  const { fileTabItems, pluginTabItems, activePluginTabId, browserTabItems } = useDocumentItems(sources);
  const { hubTabItems, missionTabItems, subagentsTabItems, notesTabItems } = useSingletonItems(sources);
  const tabItems = useMemo(
    () => [
      ...sessionTabItems,
      ...fileTabItems,
      ...browserTabItems,
      ...pluginTabItems,
      ...hubTabItems,
      ...missionTabItems,
      ...subagentsTabItems,
      ...notesTabItems,
      ...(diffView
        ? [
            {
              key: DIFF_TAB_KEY,
              label: fileName(diffView.target.file),
              title: diffView.target.file,
              icon: GitBranch,
              streaming: false,
            },
          ]
        : []),
    ],
    [sessionTabItems, fileTabItems, browserTabItems, pluginTabItems, hubTabItems, missionTabItems, subagentsTabItems, notesTabItems, diffView],
  );
  const activeTabKey = activeCenterTabKey({
    diffView,
    activeBrowserId: visibleActiveBrowserId,
    activePluginTabId,
    hubActive,
    missionActive: visibleMissionActive,
    subagentsActive,
    notesActive,
    activeFilePath,
    active,
  });
  const handlers = useChatTabHandlers({
    ...sources, tabItems, sessionTabItems, activeTabKey, setDialog,
  });

  return {
    tabItems,
    activeTabKey,
    ...handlers,
    sessionById,
    openFiles,
    activeFilePath,
    // Hidden beta surfaces report empty/inactive so ChatCenterPane unmounts
    // them; the handlers below keep the raw store values for close actions.
    browserTabs: visibleBrowserTabs,
    activeBrowserId: visibleActiveBrowserId,
    pluginTabs,
    activePluginTabId,
    pluginHubOpen: hubOpen,
    pluginHubActive: hubActive,
    missionOpen: visibleMissionOpen,
    missionActive: visibleMissionActive,
    subagentsOpen,
    subagentsActive,
    notesOpen,
    notesActive,
    diffView,
    closeDiff,
  };
}
