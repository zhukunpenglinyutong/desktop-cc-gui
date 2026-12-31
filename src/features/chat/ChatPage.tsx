import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { canExportActiveSession, resolveExportTarget, resolveExportTargetByIdentity } from "./export-target";
import type { SessionMeta } from "@/lib/ipc";
import { sessionKey, useChatStore } from "./store";
import { SessionTabStrip } from "./components/SessionTabStrip";
import { ErrorBanner } from "./components/ErrorBanner";
import { AppStatusBar } from "@/components/application/app-status-bar/app-status-bar";
import { isWeb } from "@/lib/platform";
import { useTitlebarStyle } from "@/features/settings/titlebar";
import { useBetaFeature } from "@/features/settings/beta-features";
import PanelLeftOpen from "lucide-react/dist/esm/icons/panel-left-open";
import { TerminalDock } from "@/features/terminal/TerminalDock";
import { useTerminalStore } from "@/features/terminal/store";
import { useGitStore } from "@/features/git/store";
import { cx } from "@/utils/cx";
import { useMediaQuery } from "@/hooks/use-media-query";
import { useLayoutPanels } from "./use-layout-panels";
import {
  useChatPageLifecycle,
  useChatShortcutHandlers,
  useLayoutCommands,
} from "./use-chat-page-effects";
import { useChatTabs } from "./use-chat-tabs";
import { useChatSidebar } from "./use-chat-sidebar";
import { ChatPageDialogs, type ChatPageDialog } from "./ChatPageDialogs";
import { ChatPanelHeader } from "./ChatPanelHeader";
import { PANEL_TOGGLE_CLASSES } from "./panel-toggle-classes";
import { WorkspacePicker } from "./WorkspacePicker";
import { ChatSidebarFrame } from "./ChatSidebarFrame";
import { ChatSidePanel } from "./ChatSidePanel";
import { ChatCenterPane } from "./ChatCenterPane";
import { SplitDragProvider } from "./split/drag";
import { useComposerBridge } from "./split/composer-bridge";
import { resolvePanelLayout } from "./panel-layout";
import { useConversationMode } from "@/features/plugins/conversation/use-conversation-mode";
// Side-effect import: registers the builtin files/changes tabs into
// panelTabRegistry (plan §4.2 #4).
import "./panel-tabs";

// Windows keeps its native titlebar (titleBarStyle Overlay is macOS-only), so
// the caption row sits directly on the app background with no visual break —
// draw a hairline under it. Web mode has browser chrome; skip there.
const NEEDS_TITLEBAR_HAIRLINE =
  !isWeb &&
  typeof navigator !== "undefined" &&
  /windows/i.test(navigator.userAgent);

// Below Tailwind's xl breakpoint the side panel and the chat column cannot
// both be comfortable, so the panel defaults to collapsed there. It stays
// expandable: the titlebar toggle renders at every width.
const PANEL_MEDIA = "(max-width: 1279px)";

function useResponsivePanels(onExportActiveSession?: () => void) {
  const layout = useLayoutPanels();
  const { panelWidth, panelCollapsed, togglePanelCollapsed, toggleSidebarCollapsed } = layout;
  // Narrow windows default to a collapsed panel. The override is local and
  // deliberately NOT persisted: toggling while narrow must not clobber the
  // wide-window preference, and every breakpoint crossing re-applies the
  // default while an explicit expand sticks until the next crossing.
  const narrowPanel = useMediaQuery(PANEL_MEDIA);
  const [narrowPanelExpanded, setNarrowPanelExpanded] = useState(false);
  useEffect(() => {
    setNarrowPanelExpanded(false);
  }, [narrowPanel]);
  const panelCollapsedEffective = narrowPanel
    ? !narrowPanelExpanded
    : panelCollapsed;
  const handleTogglePanel = useCallback(() => {
    if (narrowPanel) setNarrowPanelExpanded((prev) => !prev);
    else togglePanelCollapsed();
  }, [narrowPanel, togglePanelCollapsed]);
  // Panel width is clamped against the row actually available. Measured off
  // the center row rather than window.innerWidth because the sidebar overlays
  // the content below md instead of taking layout space.
  const centerRowRef = useRef<HTMLDivElement>(null);
  const [centerRowWidth, setCenterRowWidth] = useState(0);
  useEffect(() => {
    const el = centerRowRef.current;
    if (!el) return;
    const ro = new ResizeObserver(() =>
      setCenterRowWidth(el.getBoundingClientRect().width),
    );
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  // The persisted width can exceed what is available in the current row.
  // Wide and native layouts reserve a readable chat column; a narrow remote
  // browser overlays the panel instead so its contents are never halved.
  const { panelWidth: panelWidthEffective, overlay: panelOverlay } =
    resolvePanelLayout({
      storedWidth: panelWidth,
      centerRowWidth,
      narrowPanel,
      isWeb,
    });

  useLayoutCommands(handleTogglePanel, toggleSidebarCollapsed, onExportActiveSession);
  return {
    ...layout, panelCollapsedEffective, handleTogglePanel, centerRowRef,
    panelWidthEffective, panelOverlay,
  };
}

type PageLayout = ReturnType<typeof useResponsivePanels>;
type Sidebar = ReturnType<typeof useChatSidebar>;
type Tabs = ReturnType<typeof useChatTabs>;

interface ChatFrameProps {
  layout: PageLayout;
  sidebar: Sidebar;
  newBrowser: Sidebar["handleNewBrowser"] | undefined;
}

function PageSidebar({ layout, sidebar, newBrowser }: ChatFrameProps) {
  const betaMissionWorkbench = useBetaFeature("missionWorkbench");
  const {
    sidebarCollapsed, toggleSidebarCollapsed, sidebarWidth, dragging, handleResizeStart,
    sidebarRef, sidebarResizerRef,
  } = layout;
  const {
    active, repos, sections, archivedRepos, handleAddWorkspace, handleThreadSelect,
    handleThreadAction, handleCopyThreadId, handleRemoveWorkspace, handleWorkspaceAlias,
    handleSetWorkspaceArchived, handleSetWorkspacePinned, handleNewSession,
    handleNewSessionInWorkspace, handleOpenPlugins, handleOpenMission,
    handleReorderWorkspaces, handleDropWorkspaceToSection, handleCreateGroup, handleNewWorktree,
    handleDeleteWorktree,
  } = sidebar;
  return (
    <ChatSidebarFrame
      active={active}
      collapsed={sidebarCollapsed}
      width={sidebarWidth}
      dragging={dragging}
      sidebarRef={sidebarRef}
      resizerRef={sidebarResizerRef}
      onResizeStart={handleResizeStart("sidebar")}
      onClose={toggleSidebarCollapsed}
      repos={repos}
      sections={sections}
      onThreadSelect={handleThreadSelect}
      onThreadAction={handleThreadAction}
      onCopyThreadId={handleCopyThreadId}
      onAddWorkspace={handleAddWorkspace}
      onRemoveWorkspace={handleRemoveWorkspace}
      onWorkspaceAlias={handleWorkspaceAlias}
      onSetWorkspaceArchived={handleSetWorkspaceArchived}
      onSetWorkspacePinned={handleSetWorkspacePinned}
      archivedRepos={archivedRepos}
      onNewSessionInWorkspace={handleNewSessionInWorkspace}
      onNewSession={handleNewSession}
      workspaceChoice={sidebar.workspacePicker ? "open" : sidebar.needsWorkspaceChoice ? "available" : undefined}
      revealWorkspace={sidebar.revealWorkspace}
      onGroupAction={sidebar.handleGroupAction}
      onNewBrowser={newBrowser}
      onOpenPlugins={handleOpenPlugins}
      onOpenMission={betaMissionWorkbench ? handleOpenMission : undefined}
      onReorderWorkspaces={handleReorderWorkspaces}
      onDropWorkspaceToSection={handleDropWorkspaceToSection}
      onCreateGroup={handleCreateGroup}
      onNewWorktree={handleNewWorktree}
      onDeleteWorktree={handleDeleteWorktree}
    />
  );
}

function PageTabs({
  layout,
  tabs,
  sidebar,
  newBrowser,
  onExportSession,
  onExportActiveSession,
}: ChatFrameProps & {
  tabs: Tabs;
  onExportSession: (session: SessionMeta) => void;
  onExportActiveSession: () => void;
}) {
  const { t } = useTranslation();
  const {
    panelTab, setPanelTab, sidebarCollapsed, toggleSidebarCollapsed,
    dragging, panelHeaderRef, panelCollapsedEffective, handleTogglePanel, panelWidthEffective,
  } = layout;
  const {
    active, handleNewSession,
  } = sidebar;
  const {
    tabItems, activeTabKey, handleTabSelect, handleTabClose, handleTabCloseAll,
    handleTabCloseInactive, handleTabCloseLeft, handleTabCloseRight, handleTabReorder,
  } = tabs;
  const activeSessionKey = active
    ? sessionKey(active.engine, active.sessionId, active.workspacePath)
    : "";
  // Low-frequency slices: flip only on empty/non-empty transitions or source
  // changes, so stream deltas never re-render ChatPage.
  const activeHasMessages = useChatStore((s) =>
    activeSessionKey ? (s.bySession[activeSessionKey]?.messages.length ?? 0) > 0 : false,
  );
  const activeHistorySource = useChatStore((s) =>
    activeSessionKey ? s.bySession[activeSessionKey]?.historySource : undefined,
  );
  const exportSessions = useChatStore((s) => s.sessions);
  const hiddenRemoteSessions = useChatStore((s) => s.hiddenRemoteSessions);
  const activeExportSession = useMemo<SessionMeta | null>(() => {
    if (!active?.sessionId) return null;
    const bySession = activeSessionKey
      ? { [activeSessionKey]: { hasMessages: activeHasMessages, historySource: activeHistorySource } }
      : undefined;
    const resolved = resolveExportTargetByIdentity(
      { engine: active.engine, sessionId: active.sessionId, workspacePath: active.workspacePath },
      { sessions: exportSessions, hiddenRemoteSessions, bySession, active },
    );
    return resolved.status === "ok" ? resolved.session : null;
  }, [active, activeSessionKey, exportSessions, hiddenRemoteSessions, activeHasMessages, activeHistorySource]);
  const conversationMode = useConversationMode(active);
  const inConversationMode = Boolean(
    active && (conversationMode.mode || conversationMode.exitBlocked),
  );
  // Both panes may be visible. Export belongs to the selected session tab.
  const isChatSurface = !sidebar.workspacePicker && !inConversationMode && activeTabKey === activeSessionKey;
  return (
    <SessionTabStrip
      tabs={tabItems}
      activeKey={sidebar.workspacePicker ? null : activeTabKey}
      onSelect={key => {
        sidebar.closeWorkspacePicker();
        handleTabSelect(key);
      }}
      onClose={handleTabClose}
      onCloseAll={handleTabCloseAll}
      onCloseInactive={handleTabCloseInactive}
      onCloseLeft={handleTabCloseLeft}
      onCloseRight={handleTabCloseRight}
      onExportSession={onExportSession}
      closeLabel={t("common.close")}
      onReorder={handleTabReorder}
      onNew={handleNewSession}
      onNewBrowser={newBrowser}
      trafficLightInset={sidebarCollapsed && !isWeb}
      leading={
        sidebarCollapsed ? (
          <button
            type="button"
            title={t("chat.expandSidebar")}
            aria-label={t("chat.expandSidebar")}
            onClick={toggleSidebarCollapsed}
            className={PANEL_TOGGLE_CLASSES}
          >
            <PanelLeftOpen className="size-4" aria-hidden />
          </button>
        ) : undefined
      }
      actions={
        active ? (
          <ChatPanelHeader
            workspacePath={active.workspacePath}
            panelTab={panelTab}
            onPanelTabChange={setPanelTab}
            panelCollapsed={panelCollapsedEffective}
            onTogglePanelCollapsed={handleTogglePanel}
            panelWidth={panelWidthEffective}
            panelHeaderRef={panelHeaderRef}
            dragging={dragging}
            showExportSession={isChatSurface}
            canExportSession={Boolean(activeExportSession)}
            onExportSession={onExportActiveSession}
          />
        ) : undefined
      }
    />
  );
}

interface ContentProps {
  layout: PageLayout;
  tabs: Tabs;
  sidebar: Sidebar;
  composerInputRef: ReturnType<typeof useComposerBridge>;
}

function PageContent({ layout, tabs, sidebar, composerInputRef }: ContentProps) {
  const engines = useChatStore((s) => s.engines);
  const diffStatus = useGitStore((s) =>
    s.diffView ? s.statusByWorkspace[s.diffView.workspacePath] : undefined,
  );
  const {
    panelTab, dragging, handleResizeStart, panelRef,
    panelCollapsedEffective, panelWidthEffective, panelOverlay, centerRowRef,
  } = layout;
  const {
    active, workspaces, startNewChat,
  } = sidebar;
  const {
    openFiles, activeFilePath, browserTabs, activeBrowserId, pluginTabs, activePluginTabId,
    pluginHubOpen, pluginHubActive, missionOpen, missionActive, notesOpen, notesActive, diffView,
    closeDiff,
  } = tabs;
  const chatKey = active && sessionKey(active.engine, active.sessionId, active.workspacePath);
  return (
    <div
      id="center-tabpanel"
      role="tabpanel"
      ref={centerRowRef}
      className="relative flex min-h-0 min-w-0 flex-1 overflow-hidden"
    >
      {/* Keep editor, split panes and chat mounted while choosing a destination. */}
      <div
        className={cx("flex min-h-0 min-w-0", sidebar.workspacePicker ? "invisible absolute inset-0" : "relative flex-1")}
        {...(sidebar.workspacePicker ? { inert: "" } : {})}
      >
        <ChatCenterPane
          covered={Boolean(sidebar.workspacePicker)}
          chatTitle={tabs.tabItems.find((item) => item.key === chatKey)?.label}
          active={active}
          engines={engines}
          workspaces={workspaces}
          startNewChat={startNewChat}
          composerInputRef={composerInputRef}
          openFiles={openFiles}
          activeFilePath={activeFilePath}
          browserTabs={browserTabs}
          activeBrowserId={activeBrowserId}
          pluginTabs={pluginTabs}
          activePluginTabId={activePluginTabId}
          pluginHubOpen={pluginHubOpen}
          pluginHubActive={pluginHubActive}
          missionOpen={missionOpen}
          missionActive={missionActive}
          notesOpen={notesOpen}
          notesActive={notesActive}
          diffView={diffView}
          diffStatus={diffStatus}
          closeDiff={closeDiff}
        />
      </div>
      {sidebar.workspacePicker && (
        <WorkspacePicker
          key={sidebar.workspacePicker.createdGroupId ?? sidebar.workspacePicker.groupId ?? ""}
          groupId={sidebar.workspacePicker.groupId}
          createdGroupId={sidebar.workspacePicker.createdGroupId}
          repos={sidebar.repos}
          sections={sidebar.sections}
          onSelect={sidebar.handleNewSessionInWorkspace}
          onGroupAction={sidebar.handleGroupAction}
          onClose={sidebar.closeWorkspacePicker}
        />
      )}
      <ChatSidePanel
        active={active}
        panelRef={panelRef}
        panelWidth={panelWidthEffective}
        panelCollapsed={panelCollapsedEffective}
        dragging={dragging}
        panelTab={panelTab}
        onResizeStart={handleResizeStart("panel")}
        overlay={panelOverlay}
      />
    </div>
  );
}

export default function ChatPage() {
  const { t } = useTranslation();
  const titlebarStyle = useTitlebarStyle();
  // Store actions/slices are stable or low-frequency references. The
  // high-frequency session/draft subscriptions live in ChatConversation
  // (components/ChatConversation.tsx).
  const init = useChatStore((s) => s.init);
  const actionError = useChatStore((s) => s.actionError);
  const dismissActionError = useChatStore((s) => s.dismissActionError);
  const gitRefresh = useGitStore((s) => s.refresh);
  // Terminal dock: toggled from the header open-actions cluster (and ⌘J).
  const toggleTerminal = useTerminalStore((s) => s.toggle);
  const [dialog, updateDialog] = useState<ChatPageDialog | null>(null);
  const savingExport = useRef(false);
  const onSavingChange = useCallback((saving: boolean) => { savingExport.current = saving; }, []);
  const setDialog = useCallback((next: ChatPageDialog | null) => {
    if (savingExport.current) return;
    if (next?.kind === "exportMarkdown") {
      const resolved = resolveExportTarget(next.session, useChatStore.getState());
      if (resolved.status === "invalid") {
        useChatStore.setState({ actionError: t("chat.exportMarkdown.sourceError") });
        return;
      }
      if (resolved.status === "empty") {
        useChatStore.setState({ actionError: t("chat.exportMarkdown.noSessionHint") });
        return;
      }
      updateDialog({ kind: "exportMarkdown", session: resolved.session });
      return;
    }
    updateDialog(next);
  }, [t]);
  const openExportSessionDialog = useCallback(
    (session: SessionMeta) => setDialog({ kind: "exportMarkdown", session }),
    [setDialog],
  );
  // Keep command-palette handler reference stable across session scans and
  // switches while resolving live store state at invocation time.
  const handleExportActiveSession = useCallback(() => {
    const store = useChatStore.getState();
    const current = store.active;
    if (!current?.sessionId) {
      useChatStore.setState({ actionError: t("chat.exportMarkdown.noSessionHint") });
      return;
    }
    const resolved = resolveExportTargetByIdentity(
      { engine: current.engine, sessionId: current.sessionId, workspacePath: current.workspacePath },
      store,
    );
    if (resolved.status === "ok" && canExportActiveSession(resolved.session, current)) {
      setDialog({ kind: "exportMarkdown", session: resolved.session });
    } else if (resolved.status === "invalid") {
      useChatStore.setState({ actionError: t("chat.exportMarkdown.sourceError") });
    } else {
      useChatStore.setState({ actionError: t("chat.exportMarkdown.noSessionHint") });
    }
  }, [setDialog, t]);
  // 全局 composer ref 是一层「读到当前聚焦栏」的桥：单栏就是原来那一个输入框，
  // 分屏后落到聚焦格（空格子没有输入框时为空，不抢焦点）。
  const composerInputRef = useComposerBridge();
  const layout = useResponsivePanels(handleExportActiveSession);
  const tabs = useChatTabs({ setDialog });
  const { sessionById, activeTabKey, handleTabClose } = tabs;
  const { collapseSidebarOnMobile, dragging } = layout;
  const sidebar = useChatSidebar({
    sessionById,
    activeTabKey,
    collapseSidebarOnMobile,
    composerInputRef,
    setDialog,
  });
  const { active, handleNewSession, handleNewBrowser } = sidebar;
  // 内测功能（设置 → 其他 → 内测功能，默认关闭）：入口按开关显示/隐藏。
  const betaNewBrowser = useBetaFeature("newBrowser");
  const newBrowser = !isWeb && betaNewBrowser ? handleNewBrowser : undefined;

  // ⌘W: close the tab in view, same path as the tab strip's × (a dirty file
  // still routes through the save-confirm dialog — unsaved edits are never
  // dropped silently).
  const { workspacePicker, closeWorkspacePicker } = sidebar;
  const closeActiveTab = useCallback(() => {
    if (workspacePicker) closeWorkspacePicker();
    else if (activeTabKey) handleTabClose(activeTabKey);
  }, [activeTabKey, handleTabClose, workspacePicker, closeWorkspacePicker]);

  useChatPageLifecycle(init, gitRefresh, active?.workspacePath);
  useChatShortcutHandlers(
    active?.workspacePath,
    toggleTerminal,
    handleNewSession,
    closeActiveTab,
  );

  return (
    <SplitDragProvider>
    <div
      className={cx(
        "relative flex h-dvh w-full overflow-hidden bg-background-secondary-default",
        // Phones with `viewport-fit=cover` (index.html) lay the app under the
        // status bar/notch: without the inset the tab strip — and with it the
        // only way to switch sessions — sits behind the iOS chrome, which is
        // where it kept disappearing (Chrome for iOS especially). Zero on
        // desktop, so this only moves pixels on a notched device.
        "pt-[env(safe-area-inset-top)]",
        // Same for the home indicator: it overlays AppStatusBar otherwise.
        "pb-[env(safe-area-inset-bottom)]",
        NEEDS_TITLEBAR_HAIRLINE && titlebarStyle === "native" && "border-t border-separator-border",
        dragging && "cursor-col-resize select-none",
      )}
    >
      <PageSidebar layout={layout} sidebar={sidebar} newBrowser={newBrowser} />
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background-primary-default md:rounded-l-[14px] md:border-l md:border-separator-border">
        <PageTabs
          layout={layout}
          sidebar={sidebar}
          tabs={tabs}
          newBrowser={newBrowser}
          onExportSession={openExportSessionDialog}
          onExportActiveSession={handleExportActiveSession}
        />

        {actionError && (
          <ErrorBanner
            className="mx-4 mt-2"
            message={`${t("common.error")}: ${actionError}`}
            onDismiss={dismissActionError}
          />
        )}

        <PageContent layout={layout} tabs={tabs} sidebar={sidebar} composerInputRef={composerInputRef} />
        {active && <TerminalDock workspacePath={active.workspacePath} />}
        <AppStatusBar />
      </div>

      <ChatPageDialogs onSavingChange={onSavingChange} dialog={dialog} onClose={() => setDialog(null)} />
    </div>
    </SplitDragProvider>
  );
}
