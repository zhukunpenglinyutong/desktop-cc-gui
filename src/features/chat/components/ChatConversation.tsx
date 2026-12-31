import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import type { ComposerPermission } from "@/components/application/ai-chat/permission-menu";
import type { EffortLevel } from "@/components/application/ai-chat/cli-menu";
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import type { ComposerInputHandle } from "@/components/application/ai-chat/ai-chat-composer";
import {
  useChatStore,
  sessionKey,
  type ActiveSession,
  type QueuedMessage,
  type QueueMoveDirection,
} from "../store";
import type { SessionState } from "../store/stream";
import { tabPermission } from "../store/permissions";
import { supportsPersistent } from "../persistent";

import { SendFollowContext, type PrepareFollow } from "./send-follow";
import { MessageTimeline } from "./MessageTimeline";
import { useTimelineVisible } from "./timeline-visibility";
import { ConversationFooter } from "./ConversationFooter";
import { useComposerActions } from "./use-composer-actions";
import { SessionErrorBanner } from "./SessionErrorBanner";
import type { ChannelOption } from "@/components/application/ai-chat/engine-model-panel";
import { useBranchSwitcher } from "./use-branch-switcher";
import { useComposerImages } from "./use-composer-images";
import { useEngineModels } from "./use-engine-models";
import { useTabModelDisplay } from "./use-tab-model-display";
import type { EngineInfo, Workspace } from "@/lib/ipc";
import { EmptyState } from "@/components/base/empty-state";
import { parseUsage } from "../usage";
import { rememberContextWindow, resolveContextMax } from "../context-window-memory";
import { useWorkspaceUIHooks, workspaceAllowedEngines } from "../workspace-ui-bridge";
import { ConversationModePane, ConversationModePicker } from "@/features/plugins/conversation/ConversationModeHost";
import { SessionScope } from "../split/session-scope";
import { usePlanReviewGateActive } from "./PlanReviewDock";
import { useConversationMode } from "@/features/plugins/conversation/use-conversation-mode";
import { useConversationMenus } from "./use-conversation-menus";

const EMPTY_QUEUE: QueuedMessage[] = [];

/** Keep the most recently visited session timelines mounted (hidden via
 *  visibility:hidden on fixed absolute layers) so switching between recent tabs
 *  skips full DOM teardown/Markdown reparse and preserves native scrollTop.
 *  Closed tabs and entries beyond this cap unmount immediately to bound RAM. */
const MAX_KEPT_TIMELINES = 4;

interface KeptTimelineEntry {
  key: string;
  session: ActiveSession;
}

/** One session's message list with its own bySession subscription and frozen
 *  SessionScope: stream flushes stay inside this subtree, and hidden kept
 *  timelines freeze their snapshot reference so background streaming triggers
 *  zero React re-renders until the tab becomes visible again. */
const KeptSessionTimeline = memo(function KeptSessionTimeline({
  entry,
  visible,
  onLoadEarlier,
}: {
  entry: KeptTimelineEntry;
  visible: boolean;
  onLoadEarlier: (sessionKey: string) => void;
}) {
  const frozenRef = useRef<SessionState | undefined>(undefined);
  const session = useChatStore((s) => {
    const live = s.bySession[entry.key];
    // A surface may start hidden. Defer the first snapshot until it is
    // shown, and release a removed session even while hidden.
    if (visible || !live) frozenRef.current = live;
    return frozenRef.current;
  });
  const handleLoadEarlier = useCallback(
    () => onLoadEarlier(entry.key),
    [onLoadEarlier, entry.key],
  );
  if (!session) return null;
  return (
    <SessionScope session={entry.session}>
      <div
        aria-hidden={!visible}
        className={
          visible
            ? "absolute inset-0 flex flex-col"
            : "invisible pointer-events-none absolute inset-0 flex flex-col"
        }
      >
        <MessageTimeline
          session={session}
          streaming={session.streaming}
          onLoadEarlier={handleLoadEarlier}
          workspacePath={entry.session.workspacePath}
          visible={visible}
        />
      </div>
    </SessionScope>
  );
});

function leastRecentIndex(entries: KeptTimelineEntry[], ranks: ReadonlyMap<string, number>): number {
  let victim = 0;
  for (let i = 1; i < entries.length; i++) {
    if ((ranks.get(entries[i].key) ?? 0) < (ranks.get(entries[victim].key) ?? 0)) victim = i;
  }
  return victim;
}

function reconcileTimelines(
  kept: KeptTimelineEntry[],
  active: ActiveSession | null,
  activeKey: string,
  openKeys: ReadonlySet<string>,
  ranks: ReadonlyMap<string, number>,
): KeptTimelineEntry[] {
  let nextKept = kept;
  const filtered = kept.filter(
    (entry) => entry.key === activeKey || openKeys.has(entry.key),
  );
  if (filtered.length !== kept.length) nextKept = filtered;

  if (active && activeKey) {
    const index = nextKept.findIndex((entry) => entry.key === activeKey);
    if (index !== -1 && nextKept[index].session !== active) {
      // Same key, updated tab (a scan corrected its workspace path): swap the
      // entry in place so its DOM position, and with it scrollTop, is kept.
      nextKept = nextKept.map((entry, i) =>
        i === index ? { key: activeKey, session: active } : entry,
      );
    }
    if (index === -1) {
      let base = nextKept;
      if (base.length >= MAX_KEPT_TIMELINES) {
        const victimIdx = leastRecentIndex(base, ranks);
        base = [...base.slice(0, victimIdx), ...base.slice(victimIdx + 1)];
      }
      nextKept = [...base, { key: activeKey, session: active }];
    }
  }
  return nextKept;
}

/** LRU stack of kept session timelines inside one conversation pane.
 *  DOM insertion order stays strictly monotonic — existing items are never
 *  reordered on activation, because React translates child reordering into
 *  appendChild/insertBefore which resets scrollTop to 0 in browsers. */
const SessionTimeline = memo(function SessionTimeline({
  active,
  activeKey,
  onLoadEarlier,
}: {
  active: ActiveSession | null;
  activeKey: string;
  onLoadEarlier: (sessionKey: string) => void;
}) {
  const surfaceVisible = useTimelineVisible();
  const openTabs = useChatStore((s) => s.openTabs);
  const lruTickRef = useRef(0);
  const lruRankRef = useRef(new Map<string, number>());
  const [kept, setKept] = useState<KeptTimelineEntry[]>(() =>
    active && activeKey ? [{ key: activeKey, session: active }] : [],
  );

  // Reconcile kept entries during render so newly activated tabs mount in the
  // same commit with no blank frame, while preserving relative DOM order.
  const openKeys = new Set(
    openTabs.map((t) => sessionKey(t.engine, t.sessionId, t.workspacePath)),
  );
  const nextKept = reconcileTimelines(kept, active, activeKey, openKeys, lruRankRef.current);
  if (nextKept !== kept) {
    setKept(nextKept);
  }

  // Record LRU recency for eviction and drop stale keys when a tab closes.
  useLayoutEffect(() => {
    if (activeKey) {
      lruRankRef.current.set(activeKey, ++lruTickRef.current);
    }
    const open = new Set(
      openTabs.map((t) => sessionKey(t.engine, t.sessionId, t.workspacePath)),
    );
    for (const k of Array.from(lruRankRef.current.keys())) {
      if (k !== activeKey && !open.has(k)) {
        lruRankRef.current.delete(k);
      }
    }
  }, [activeKey, openTabs]);

  if (nextKept.length === 0) return null;
  return (
    <>
      {nextKept.map((entry) => (
        <KeptSessionTimeline
          key={entry.key}
          entry={entry}
          visible={surfaceVisible && entry.key === activeKey}
          onLoadEarlier={onLoadEarlier}
        />
      ))}
    </>
  );
});

/** Timeline (with the session error banner) for an open session, or the
 *  no-session placeholder. */
function ConversationBody({
  active,
  hasSession,
  sessionError,
  codexChannels,
  sessionKey: key,
  onDismissError,
  onLoadEarlier,
}: {
  active: ActiveSession | null;
  hasSession: boolean;
  sessionError: string | null;
  codexChannels?: ChannelOption[];
  sessionKey: string;
  onDismissError: () => void;
  onLoadEarlier: (sessionKey: string) => void;
}) {
  const { t } = useTranslation();
  // 空态的前提有两种，文案不能混：一条工作区都还没有时，「新建会话」会先
  // 弹目录选择器（use-chat-sidebar 的 handleNewSession），所以这里缺的不是
  // 「选一个会话」而是「先有一个可归属的目录」——先说来缺什么。
  // Hook 必须在 early return 之前：这个组件在「没有会话」与「有会话」两种
  // 形态间来回切换，把订阅放到 return 之后会让 Hook 数量随 props 变化。
  const workspaceCount = useChatStore((s) => s.workspaces.length);
  const showTimeline = Boolean(active && hasSession);
  return (
    <>
      {active && hasSession && sessionError && (
        <SessionErrorBanner key={key} active={active} channels={codexChannels} message={sessionError} onDismiss={onDismissError} />
      )}
      <div className="relative flex min-h-0 flex-1 flex-col">
        {!showTimeline && (
          <EmptyState className="text-body-medium">
            <div className="flex flex-col gap-1">
              <span>{workspaceCount === 0 ? t("chat.noWorkspaceYet") : t("chat.selectSession")}</span>
              {workspaceCount === 0 && (
                <span className="text-caption-1-regular text-text-tertiary">
                  {t("chat.noWorkspaceHint")}
                </span>
              )}
            </div>
          </EmptyState>
        )}
        <SessionTimeline
          active={showTimeline ? active : null}
          activeKey={showTimeline ? key : ""}
          onLoadEarlier={onLoadEarlier}
        />
      </div>
    </>
  );
}

function useSessionFields(key: string) {
  // Key-scoped, LOW-frequency slices only: streaming flips at turn start/end,
  // queue/error/usage change on discrete actions. The per-flush messages
  // array is subscribed inside SessionTimeline so stream deltas re-render
  // only that subtree — never the composer, queue bar, or status bar here.
  const streaming = useChatStore((s) =>
    key ? (s.bySession[key]?.streaming ?? false) : false,
  );
  const sessionError = useChatStore((s) =>
    key ? (s.bySession[key]?.error ?? null) : null,
  );
  const dismissSessionError = useChatStore((s) => s.dismissSessionError);
  const queue = useChatStore((s) =>
    key ? (s.bySession[key]?.queue ?? EMPTY_QUEUE) : EMPTY_QUEUE,
  );
  const sessionUsage = useChatStore((s) =>
    key ? s.bySession[key]?.usage : undefined,
  );
  const hasSession = useChatStore((s) => key in s.bySession);
  const draft = useChatStore((s) => s.drafts[key] ?? "");
  const sendShortcut = useChatStore((s) => s.sendShortcut);
  return { streaming, sessionError, dismissSessionError, queue, sessionUsage, hasSession, draft, sendShortcut };
}

function useTimelineActions(key: string, active: ActiveSession | null, prepareFollow: () => ReturnType<PrepareFollow>) {
  const { loadEarlier, removeQueued, moveQueued, sendQueuedNow, clearQueue } = useChatStore(
    useShallow((s) => ({
      loadEarlier: s.loadEarlier,
      removeQueued: s.removeQueued,
      moveQueued: s.moveQueued,
      sendQueuedNow: s.sendQueuedNow,
      clearQueue: s.clearQueue,
    })),
  );
  const handleLoadEarlier = useCallback(
    (targetKey: string) => void loadEarlier(targetKey),
    [loadEarlier],
  );

  // 队列操作都按本栏的会话 key 发出：分屏后每格管自己的队列。
  const handleRemoveQueued = useCallback(
    (id: string) => removeQueued(id, key, active ?? undefined),
    [removeQueued, active, key],
  );
  const handleMoveQueued = useCallback(
    (id: string, direction: QueueMoveDirection) => moveQueued(id, direction, key, active ?? undefined),
    [moveQueued, active, key],
  );
  const handleSendQueuedNow = useCallback(
    async (id: string) => {
      const resume = prepareFollow();
      if (await sendQueuedNow(id, key, active ?? undefined)) resume?.();
    },
    [sendQueuedNow, active, key, prepareFollow],
  );
  const handleClearQueue = useCallback(
    () => clearQueue(key, active ?? undefined),
    [clearQueue, active, key],
  );
  return { handleLoadEarlier, handleRemoveQueued, handleMoveQueued, handleSendQueuedNow, handleClearQueue };
}

function useEngineSettings(active: ActiveSession | null) {
  // Subscribe only to engine choices and their stable actions. Changes to
  // unrelated session content must not invalidate the model controls.
  return useChatStore(useShallow((s) => ({
    pickedEngine: active && s.active !== active ? active.engine : s.activeEngine,
    efforts: s.efforts,
    models: s.models,
    providers: s.providers,
    ompServiceTier: s.ompServiceTier,
    codexServiceTier: s.codexServiceTier,
    pinModels: s.pinModels,
    setActiveEngine: s.setActiveEngine,
    setModel: s.setModel,
    setEffort: s.setEffort,
    setProvider: s.setProvider,
    setOmpServiceTier: s.setOmpServiceTier,
    setCodexServiceTier: s.setCodexServiceTier,
    // The menu resolves the effective mode if the engine lacks this option.
    permission: s.permission,
    setPermission: s.setPermission,
  })));
}

function useEngineControls(active: ActiveSession | null, engines: EngineInfo[], key: string, sessionUsage: unknown) {
  const {
    pickedEngine, efforts, models, providers, ompServiceTier, codexServiceTier,
    setActiveEngine, setEffort: updateEffort, setOmpServiceTier, setCodexServiceTier, setModel: updateModel, setProvider,
    pinModels, permission: defaultPermission, setPermission: updatePermission,
  } = useEngineSettings(active);
  const activeEngine = active?.engine ?? pickedEngine;
  const permission = tabPermission(activeEngine, active, defaultPermission);
  const setPermission = useCallback(
    (mode: ComposerPermission) => updatePermission(mode, active ?? undefined),
    [active, updatePermission],
  );
  const setEffort = useCallback(
    (engine: string, level: EffortLevel) => updateEffort(engine, level, active ?? undefined),
    [active, updateEffort],
  );
  const setModel = useCallback(
    (engine: string, model: string, supportsPersistent: boolean) =>
      updateModel(engine, model, active ?? undefined, supportsPersistent),
    [active, updateModel],
  );
  const { displayModels, displayEfforts, displayProviders, contextModel } = useTabModelDisplay({
    active,
    activeEngine,
    sessionKey: key,
    models,
    efforts,
    providers,
  });

  const {
    catalogs,
    modelsByEngine,
    channelsByEngine,
    refresh: refreshModels,
    pendingEngines,
  } = useEngineModels(engines, models, pinModels, displayProviders, active?.workspacePath);
  const codexCatalog = catalogs.codex;
  useEffect(() => {
    if (!active?.sessionId || active.engine === "codex" || !codexCatalog) return;
    const pending = useChatStore.getState().nextChatModel;
    if (pending?.engine !== "codex" || !pending.supportsPersistent ||
        pending.sourceKey !== key || pending.workspacePath !== active.workspacePath) return;
    if (!codexCatalog.authoritative || !supportsPersistent(codexCatalog.supportedReasoningEfforts, pending.model)) {
      void updateModel("codex", pending.model, active, false);
    }
  }, [active, key, codexCatalog, updateModel]);
  const loadingEngines = useMemo(
    () => Object.keys(pendingEngines),
    [pendingEngines],
  );

  // Conversation-reported window (Codex token_count, Claude's modelUsage)
  // wins; a fresh session starts from the last window this engine+model was
  // seen reporting; the model catalog is the fallback for engines that never
  // report one, and the shared constant is the last resort.
  const contextMax = resolveContextMax({
    usage: sessionUsage,
    engine: activeEngine,
    model: contextModel,
    catalogWindow: (catalogs[activeEngine]?.models ?? []).find(
      (m) => m.id === contextModel,
    )?.contextWindow,
  });
  const observedWindow = parseUsage(sessionUsage)?.contextWindow;
  useEffect(() => {
    if (observedWindow) {
      rememberContextWindow(activeEngine, contextModel, observedWindow);
    }
  }, [observedWindow, activeEngine, contextModel]);

  const engineInfo = engines.find((e) => e.id === activeEngine);
  const supportsImages = engineInfo?.supportsImages ?? false;
  // 插件桥给出该工作区的引擎允许表(meta 形状留在插件侧,宿主不解释);
  // null = 非接管工作区,按本机探针展示。
  const uiHooks = useWorkspaceUIHooks();
  const allowedEngines = useMemo(
    // uiHooks 进依赖:插件 activate/热重载换 hooks 后允许表及时重算。
    () => workspaceAllowedEngines(active?.workspacePath),
    [uiHooks, active?.workspacePath],
  );
  return {
    supportsImages, contextMax, pickedEngine,
    menu: {
      engines,
      engineInfo,
      activeEngine,
      allowedEngines,
      modelsByEngine,
      displayModels,
      displayEfforts,
      channelsByEngine,
      displayProviders,
      ompServiceTier,
      codexServiceTier,
      permission,
      setActiveEngine,
      setPermission,
      setModel,
      setEffort,
      setProvider,
      setOmpServiceTier,
      setCodexServiceTier,
      refreshModels,
      loadingEngines,
    },
  };
}

function useConversation(
  active: ActiveSession | null,
  engines: EngineInfo[],
  composerInputRef: React.RefObject<ComposerInputHandle | null>,
) {
  const sendFollow = useRef<PrepareFollow | null>(null);
  const prepareFollow = useCallback(() => sendFollow.current?.(), []);
  const conversationMode = useConversationMode(active);
  // 互斥:计划等待中且 run 活跃时不得切入插件会话模式(会搁置原生等待点);
  // 插件模式激活时整个普通会话区(含计划 dock)本就不挂载。
  const planReviewGate = usePlanReviewGateActive();
  const key = active
    ? sessionKey(active.engine, active.sessionId, active.workspacePath)
    : "";
  const session = useSessionFields(key);
  const { streaming, dismissSessionError, sessionUsage } = session;
  const actions = useTimelineActions(key, active, prepareFollow);
  const branch = useBranchSwitcher(active);
  const { contextMax, supportsImages, menu, pickedEngine } = useEngineControls(active, engines, key, sessionUsage);
  // Session-scoped, exactly like the draft below: this component instance
  // outlives tab switches (SplitLayout swaps `active` on the same instance),
  // so attachments cannot live in its local state. With no tab open `key` is
  // the unbound "" — pasted pictures wait there for the first new chat.
  const attachments = useComposerImages(key, active?.workspacePath);
  const { images, clearImages, importImageFiles } = attachments;
  const handleDismissSessionError = useCallback(
    () => dismissSessionError(key),
    [dismissSessionError, key],
  );
  const composer = useComposerActions({
    active,
    sessionKey: key,
    streaming,
    images,
    clearImages,
    importImageFiles,
    supportsImages,
    composerInputRef,
    prepareFollow,
  });
  const menus = useConversationMenus({
    ...menu, onPickFiles: composer.handleAddAttachments, onPickSkills: composer.handlePickSkills,
  });

  return {
    key, session, actions, branch, attachments, composer, menus, menu, pickedEngine,
    sendFollow, conversationMode, planReviewGate, contextMax, supportsImages, handleDismissSessionError,
  };
}

/** Conversation column: timeline, message queue, composer, status bar. The
 * high-frequency session/draft subscriptions live here so streaming deltas
 * (one store write per animation frame) re-render only this subtree — never
 * the sidebar, tab strip, or side panel. */
export const ChatConversation = memo(function ChatConversation({
  active,
  engines,
  workspaces,
  startNewChat,
  composerInputRef,
}: {
  active: ActiveSession | null;
  engines: EngineInfo[];
  workspaces: Workspace[];
  startNewChat: (workspacePath: string) => void;
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
}) {
  const { t, i18n } = useTranslation();
  const {
    key, session, actions, branch, attachments, composer, menus, menu, pickedEngine,
    sendFollow, conversationMode, planReviewGate, contextMax, supportsImages, handleDismissSessionError,
  } = useConversation(active, engines, composerInputRef);
  const { streaming, sessionError, queue, sessionUsage, hasSession, draft, sendShortcut } = session;
  const { activeEngine, setActiveEngine } = menu;
  const { images, pasteImages } = attachments;
  const { addMenu, cliMenu, permissionMenu, noEnabledEngines } = menus;

  if (active && conversationMode.exitBlocked && !conversationMode.mode) {
    return <EmptyState className="text-body-medium">{t("plugins.conversationMode.recoveryRequired")}</EmptyState>;
  }

  if (active && conversationMode.mode) {
    return <ConversationModePane
      mode={conversationMode.mode}
      conversationId={conversationMode.conversationId}
      workspacePath={active.workspacePath}
      language={i18n.language}
      onExit={conversationMode.onExit}
    />;
  }

  return (
    <SessionScope session={active}>
      <SendFollowContext.Provider value={sendFollow}>
        <ConversationBody
          active={active}
          hasSession={hasSession}
          sessionError={sessionError}
          codexChannels={menu.channelsByEngine.codex}
          sessionKey={key}
          onDismissError={handleDismissSessionError}
          onLoadEarlier={actions.handleLoadEarlier}
        />
      </SendFollowContext.Provider>

      <ConversationFooter
        active={active}
        workspaces={workspaces}
        queue={queue}
        onRemoveQueued={actions.handleRemoveQueued}
        onMoveQueued={actions.handleMoveQueued}
        onSendQueuedNow={actions.handleSendQueuedNow}
        onClearQueued={actions.handleClearQueue}
        imageError={attachments.imageError}
        branchError={branch.branchError}
        onDismissImageError={attachments.dismissImageError}
        onDismissBranchError={branch.dismissBranchError}
        images={images}
        previews={attachments.previews}
        onRemoveImage={attachments.removeImage}
        draft={draft}
        onDraftChange={composer.handleDraftChange}
        onSubmit={composer.submit}
        sendShortcut={sendShortcut}
        onStop={composer.handleStop}
        streaming={streaming}
        noEnabledEngines={noEnabledEngines}
        composerInputRef={composerInputRef}
        addMenu={addMenu}
        cliMenu={<>
          {cliMenu}
          {pickedEngine !== activeEngine && (
            <button
              type="button"
              className="truncate text-body-2-regular text-text-secondary"
              onClick={() => setActiveEngine(activeEngine)}
              title={t("chat.cancelNextEngine")}
            >
              /new · {CLI_DISPLAY_NAMES[pickedEngine] ?? pickedEngine}
            </button>
          )}
          <ConversationModePicker disabled={!active || streaming || queue.length > 0 || planReviewGate} onSelect={conversationMode.onSelect} />
        </>}
        permissionMenu={!active && activeEngine === "codex" ? null : permissionMenu}
        supportsImages={supportsImages}
        onPasteImages={pasteImages}
        onPastePaths={active ? composer.handleDroppedPaths : undefined}
        onDropPaths={active ? composer.handleDroppedPaths : undefined}
        onDropFiles={supportsImages ? pasteImages : undefined}
        sessionUsage={sessionUsage}
        contextMax={contextMax}
        branch={branch.branch}
        branches={branch.branches}
        branchRepoName={branch.branchRepoName}
        onBranchSelect={branch.handleBranchSelect}
        startNewChat={startNewChat}
      />

    </SessionScope>
  );
});
