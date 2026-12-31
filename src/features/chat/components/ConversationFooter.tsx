import { permissionRevision, restoreCodexPermission, tabPermission, watchCompactionPermission } from "../store/permissions";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import {
  Composer,
  StatusBar,
  type ComposerInputHandle,
} from "@/components/application/ai-chat/ai-chat-composer";
import { resolveSessionProvider } from "../store/stream";
import { MessageQueue } from "@/components/application/ai-chat/message-queue";
import type { ContextSegment } from "@/components/application/agent-limits/agent-limits-card";
import type { BranchInfo, Workspace } from "@/lib/ipc";
import type { ActiveSession, QueuedMessage, QueueMoveDirection } from "../store";
import { useChatStore } from "../store";
import { ImageLightbox } from "@/components/base/image-lightbox";
import { imageMetaText } from "@/utils/image-meta";
import type { AttachmentPreview } from "./use-composer-images";
import { RunStatusStrip } from "./RunStatusStrip";
import { QuestionDock, usePendingQuestion } from "./QuestionDock";
import { PlanReviewDock, usePendingPlanReview } from "./PlanReviewDock";
import { ErrorBanner } from "./ErrorBanner";
import { sessionKey } from "../store";
import { startingSteer, steerTarget, waitingSteers } from "../store/codex-steering";
import { centerColumnClass } from "../chat-column";
import { ComposerSlotExtras } from "@/features/plugins/boundary/composer-slot-extras";
import { COMPOSER_DRAFT_TOPIC, pluginBus } from "@/features/plugins/runtime/events";
import { USAGE_PART_LABEL_KEYS, usageBreakdown } from "./usage-breakdown";
import { useComposerFileDrop } from "./use-composer-file-drop";
import {
  hasPendingUserInput,
  setAutoCompactEnabled,
  setAutoCompactThreshold,
  shouldAutoCompact,
  shouldResumeAfterAutoCompact,
  useAutoCompactSettings,
} from "../auto-compact-context";

/** Path → trailing name (folder or file) for status-bar and chip labels.
 *  Both separators: workspace/attachment paths are native — backslashes on
 *  Windows — matching fileName in features/files/store. */
function baseName(path: string): string {
  const trimmed = path.replace(/[/\\]+$/, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx < 0 ? trimmed : trimmed.slice(idx + 1);
}

/** Composer attachment chip lightbox target: preview URL + display name. */
type ZoomImage = { src: string; name: string } | null;


/** One attachment chip: thumbnail + name button zooms the preview, × removes. */
function AttachmentChip({
  path,
  preview,
  onRemove,
  onZoom,
}: {
  path: string;
  preview: AttachmentPreview | undefined;
  onRemove: (path: string) => void;
  onZoom: (zoom: NonNullable<ZoomImage>) => void;
}) {
  const { t } = useTranslation();
  const name = preview?.name ?? baseName(path);
  const meta = preview ? imageMetaText(preview) : "";
  return (
    <span
      className="inline-flex items-center rounded-full bg-background-tertiary-default text-caption-1-medium text-text-secondary"
    >
      <button
        type="button"
        onClick={() =>
          preview && onZoom({ src: preview.url, name: preview.name })
        }
        className="inline-flex cursor-pointer items-center gap-1.5 rounded-l-full py-0.5 pl-0.5"
        aria-label={name}
      >
        {preview && (
          <img
            src={preview.url}
            alt=""
            className="size-6 shrink-0 rounded-full object-cover"
          />
        )}
        <span className="max-w-48 truncate">{name}</span>
        {meta && (
          <span className="shrink-0 whitespace-nowrap text-text-tertiary">
            {meta}
          </span>
        )}
      </button>
      <button
        type="button"
        aria-label={t("common.close")}
        onClick={() => onRemove(path)}
        className="cursor-pointer rounded-r-full py-0.5 pr-2 pl-1 hover:text-text-primary"
      >
        ×
      </button>
    </span>
  );
}

/** Attachment chip row above the composer; hidden with no attachments. */
function AttachmentChips({
  images,
  previews,
  onRemoveImage,
  onZoomImage,
}: {
  images: string[];
  previews: Record<string, AttachmentPreview>;
  onRemoveImage: (path: string) => void;
  onZoomImage: (zoom: NonNullable<ZoomImage>) => void;
}) {
  const wide = useChatStore((s) => s.wideLayout);
  if (images.length === 0) return null;
  return (
    <div className={centerColumnClass(wide)}>
      <div className="flex flex-wrap gap-1.5">
        {images.map((path) => (
          <AttachmentChip
            key={path}
            path={path}
            preview={previews[path]}
            onRemove={onRemoveImage}
            onZoom={onZoomImage}
          />
        ))}
      </div>
    </div>
  );
}

/** Active session's run status; renders idle placeholders with no session. */
function ActiveRunStatus({ active }: { active: ActiveSession | null }) {
  const wide = useChatStore((s) => s.wideLayout);
  return (
    <div className={centerColumnClass(wide)}>
      <RunStatusStrip
        sessionKey={active ? sessionKey(active.engine, active.sessionId, active.workspacePath) : ""}
        engine={active?.engine ?? ""}
        workspacePath={active?.workspacePath ?? ""}
      />
    </div>
  );
}

/** Composer with its slot menus, disabled state, and image-paste wiring. */
function FooterComposer({
  active,
  draft,
  onDraftChange,
  onSubmit,
  sendShortcut,
  onStop,
  streaming,
  noEnabledEngines,
  images,
  composerInputRef,
  addMenu,
  cliMenu,
  permissionMenu,
  supportsImages,
  onPasteImages,
  onPastePaths,
}: {
  active: ActiveSession | null;
  draft: string;
  onDraftChange: (value: string) => void;
  onSubmit: (value: string) => void;
  sendShortcut: string;
  onStop: () => void;
  streaming: boolean;
  noEnabledEngines: boolean;
  images: string[];
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
  addMenu: ReactNode;
  cliMenu: ReactNode;
  permissionMenu: ReactNode;
  supportsImages: boolean;
  onPasteImages: (files: File[]) => void;
  onPastePaths?: (paths: string[]) => void;
}) {
  const wide = useChatStore((s) => s.wideLayout);
  const { t } = useTranslation();
  const steering = useChatStore((state) => {
    if (!streaming || active?.engine !== "codex") return false;
    const key = sessionKey(active.engine, active.sessionId, active.workspacePath);
    return !!(steerTarget(state, key, active, draft) ?? startingSteer(state, key, active, draft));
  });
  // 「前置条件未满足」的原因：发送键用它做 tooltip，输入框用它顶掉那句会
  // 骗人的「Enter 发送」——那种状态下 Enter 会被 onKeyDown 的守卫直接丢弃。
  // 别复用 chat.noEngineEnabled：那句带「点击前往设置」，是给旁边那颗真会跳
  // 设置页的按钮用的；这里点击被守卫拦住，用它就成了空头承诺。
  const blockedReason = !active
    ? t("chat.sendBlockedNoSession")
    : noEnabledEngines
      ? t("chat.sendBlockedNoEngine")
      : undefined;
  // 占位提示用输入框口吻的那句「再在这里输入」；其余情形沿用发送键的原因。
  const blockedPlaceholder = !active ? t("chat.inputBlockedNoSession") : blockedReason;
  return (
    <Composer
      className={centerColumnClass(wide)}
      value={draft}
      onValueChange={onDraftChange}
      onSubmit={onSubmit}
      sendShortcut={sendShortcut === "cmdEnter" ? "cmdEnter" : "enter"}
      onStop={onStop}
      streaming={streaming}
      steering={steering}
      disabled={!active || noEnabledEngines || (!draft.trim() && images.length === 0)}
      disabledReason={blockedReason}
      placeholder={blockedPlaceholder}
      inputRef={composerInputRef}
      addMenu={<>{addMenu}<ComposerSlotExtras slot="addMenu" /></>}
      cliMenu={<>{cliMenu}<ComposerSlotExtras slot="cliMenu" /></>}
      permissionMenu={<>{permissionMenu}<ComposerSlotExtras slot="permissionMenu" /></>}
      onPasteImages={supportsImages ? onPasteImages : undefined}
      onPastePaths={onPastePaths}
      workspacePath={active?.workspacePath}
      engine={active?.engine}
    />
  );
}

/** Branch/folder/usage status bar under the composer. The quick-switch
 * folder chip mirrors the sidebar: archived workspaces stay hidden until
 * unarchived. */
function useFolderSelector(
  workspaces: Workspace[],
  startNewChat: (workspacePath: string) => void,
) {
  const archivedWorkspaces = useChatStore((s) => s.archivedWorkspaces);
  const workspaceAliases = useChatStore((s) => s.workspaceAliases);
  const visibleWorkspaces = useMemo(
    () => {
      const archivedIds = new Set(archivedWorkspaces);
      return workspaces.filter((w) => !archivedIds.has(w.id));
    },
    [workspaces, archivedWorkspaces],
  );
  const statusFolders = useMemo(
    () =>
      visibleWorkspaces.map((w) => {
        const alias = workspaceAliases[w.id]?.trim();
        return alias || baseName(w.path);
      }),
    [visibleWorkspaces, workspaceAliases],
  );
  const handleFolderSelect = useCallback(
    (index: number) => {
      // Positional, not name-based: statusFolders is aligned with
      // visibleWorkspaces, and duplicate aliases/basenames would all match
      // the first entry under string equality.
      const target = visibleWorkspaces[index];
      if (target) startNewChat(target.path);
    },
    [visibleWorkspaces, startNewChat],
  );

  return { workspaceAliases, statusFolders, handleFolderSelect };
}

function useResumeAfterAutoCompact() {
  const { t } = useTranslation();
  /** Hand the task back after a threshold compaction: the point of
   *  auto-compact is not having to type 「继续」 by hand. Manual clicks stay
   *  the user's own move, and a failed compaction / pressed stop / queued
   *  message / parked dialog all mean someone else owns what happens next
   *  (see shouldResumeAfterAutoCompact). */
  return useCallback(
    (key: string, source: ActiveSession, canResume: () => boolean) => {
      const state = useChatStore.getState();
      const session = state.bySession[key];
      // No active fallback: a closed tab means there is nothing to resume
      // into, and the fallback would send the nudge to a different session.
      const tab = state.openTabs.find(
        (t) => t.workspacePath === source.workspacePath && t.permission === source.permission &&
          sessionKey(t.engine, t.sessionId, t.workspacePath) === key,
      );
      const shouldResume = shouldResumeAfterAutoCompact({
        trigger: "threshold",
        // A send clears the error up front, so anything set here came from
        // this very compaction attempt.
        errorAfter: session?.error ?? null,
        interrupted: session?.interrupted === true,
        streaming: session?.streaming === true,
        queued: session?.queue.length ?? 0,
        parked: hasPendingUserInput(session?.messages ?? []),
        sessionId: tab?.sessionId ?? null,
      });
      if (!shouldResume || !tab || !canResume()) return;
      return state
        .send(
          t("chat.autoCompactResume"),
          [],
          { canResume },
          {
            engine: tab.engine,
            sessionId: tab.sessionId,
            workspacePath: tab.workspacePath,
          },
        )
        .catch(() => {});
    },
    [t],
  );
}

// Preserve the last trigger across tab switches. A closed tab no longer
// owns an attempt, even if that session is reopened in the same pane.
function useCompactionAttempts() {
  const attempts = useRef(new Map<string, number>());
  const tabs = useChatStore((s) => s.openTabs);
  useEffect(() => {
    if (attempts.current.size === 0) return;
    const open = new Set(tabs.map((tab) => sessionKey(tab.engine, tab.sessionId, tab.workspacePath)));
    for (const key of attempts.current.keys()) {
      if (!open.has(key)) attempts.current.delete(key);
    }
  }, [tabs]);
  return attempts;
}

function useSessionCompaction(active: ActiveSession | null, sessionKeyValue: string, streaming: boolean, usagePct: number | undefined) {
  const resumeAfterAutoCompact = useResumeAfterAutoCompact();
  const compactContext = useChatStore((s) => s.compactContext);
  // 进行中的压缩按会话 key 记账：同一格子里切换会话时 footer 不会重挂载，
  // 单个布尔值会把 A 的压缩带到 B 上，B 的手动与自动压缩都会被挡住直到 A 结束。
  const [compactingKeys, setCompactingKeys] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const compacting = sessionKeyValue !== "" && compactingKeys.has(sessionKeyValue);
  const autoCompact = useAutoCompactSettings(sessionKeyValue);
  const attempts = useCompactionAttempts();

  // Two handlers may run in one React batch, before the busy state commits.
  const inFlight = useRef(new Set<string>());
  const compactSession = useCallback(
    async (trigger: "manual" | "threshold") => {
      const key = sessionKeyValue;
      if (!active || !key || streaming || compacting || inFlight.current.has(key)) return;
      const source = active;
      const initial = tabPermission(source.engine, source, useChatStore.getState().permission);
      const revision = permissionRevision(source);
      let valid = true;
      const canResume = () => {
        if (!valid || permissionRevision(source) !== revision) return false;
        const fallback = source.sessionId && initial === "bypass"
          ? { ...source, permission: "auto" as const } : source;
        return tabPermission(source.engine, restoreCodexPermission(fallback), useChatStore.getState().permission) === initial;
      };
      const unsubscribe = useChatStore.subscribe(state => {
        if (!state.openTabs.some(tab =>
          tab.workspacePath === source.workspacePath && tab.engine === source.engine &&
          tab.sessionId === source.sessionId && tabPermission(tab.engine, tab, state.permission) === initial)) valid = false;
      });
      const stopWatching = trigger === "threshold"
        ? watchCompactionPermission(source, initial, () => { valid = false; })
        : undefined;
      inFlight.current.add(key);
      setCompactingKeys((prev) => new Set(prev).add(key));
      try {
        await compactContext(key, { trigger, source });
        if (valid && trigger === "threshold") {
          await resumeAfterAutoCompact(key, source, canResume);
        }
      } finally {
        stopWatching?.();
        unsubscribe();
        inFlight.current.delete(key);
        setCompactingKeys((prev) => {
          if (!prev.has(key)) return prev;
          const next = new Set(prev);
          next.delete(key);
          return next;
        });
      }
    },
    [active, compactContext, compacting, resumeAfterAutoCompact, sessionKeyValue, streaming],
  );

  const handleCompact = useCallback(() => {
    if (usagePct !== undefined && usagePct >= autoCompact.threshold) {
      attempts.current.set(sessionKeyValue, usagePct);
    }
    void compactSession("manual").catch(() => {});
  }, [attempts, autoCompact.threshold, compactSession, sessionKeyValue, usagePct]);

  useEffect(() => {
    if (usagePct !== undefined && usagePct < autoCompact.threshold) {
      // Back under the threshold: the next upward crossing is a new event.
      attempts.current.delete(sessionKeyValue);
    }
    if (
      !sessionKeyValue ||
      !shouldAutoCompact({
        enabled: autoCompact.enabled,
        threshold: autoCompact.threshold,
        usagePct,
        streaming,
        compacting,
        attemptedAtPct: attempts.current.get(sessionKeyValue) ?? null,
      })
    ) {
      return;
    }

    // Arm at the level just tried: a retry needs the context to grow past it,
    // so a failed compaction (or one that left usage above the threshold)
    // neither spins nor disarms the session for good.
    if (usagePct !== undefined) attempts.current.set(sessionKeyValue, usagePct);
    void compactSession("threshold").catch(() => {});
  }, [
    attempts,
    autoCompact.enabled,
    autoCompact.threshold,
    compactSession,
    compacting,
    sessionKeyValue,
    streaming,
    usagePct,
  ]);

  return { compacting, autoCompact, handleCompact };
}

function FooterStatusBar({
  active,
  streaming,
  workspaces,
  sessionUsage,
  contextMax,
  branch,
  branches,
  branchRepoName,
  onBranchSelect,
  startNewChat,
}: {
  active: ActiveSession | null;
  streaming: boolean;
  workspaces: Workspace[];
  sessionUsage: unknown;
  contextMax: number;
  branch: string | undefined;
  branches: BranchInfo[] | undefined;
  branchRepoName: string | undefined;
  onBranchSelect: (name: string) => void;
  startNewChat: (workspacePath: string) => void;
}) {
  const { t } = useTranslation();
  // Same denominator as the breakdown card (contextMax), so the ring pill
  // and the card never disagree.
  const usage = useMemo(
    () => usageBreakdown(sessionUsage, contextMax),
    [sessionUsage, contextMax],
  );
  const contextSegments: ContextSegment[] | undefined = useMemo(
    () =>
      usage?.parts.map((p) => ({
        label: t(USAGE_PART_LABEL_KEYS[p.kind]),
        tokens: p.tokens,
      })),
    [usage, t],
  );
  const refreshSessionUsage = useChatStore((s) => s.refreshSessionUsage);
  const wide = useChatStore((s) => s.wideLayout);
  const [refreshing, setRefreshing] = useState(false);

  // 压缩/刷新按本格子的会话 key 发出：分屏时不能再落到全局 active 上。
  const sessionKeyValue = active
    ? sessionKey(active.engine, active.sessionId, active.workspacePath)
    : "";
  const { compacting, autoCompact, handleCompact } = useSessionCompaction(
    active, sessionKeyValue, streaming, usage?.pct,
  );
  const { workspaceAliases, statusFolders, handleFolderSelect } = useFolderSelector(workspaces, startNewChat);
  const handleRefresh = useCallback(async () => {
    if (!active || refreshing) return;
    setRefreshing(true);
    try {
      await refreshSessionUsage(sessionKeyValue);
    } finally {
      // No minimum-visible-busy delay here: the refresh button's feedback
      // finishes the spin lap (and checks) on its own.
      setRefreshing(false);
    }
  }, [active, refreshing, refreshSessionUsage, sessionKeyValue]);

  return (
    <div className={centerColumnClass(wide)}>
      <StatusBar
        branch={branch}
        branches={branches}
        branchRepoName={branchRepoName}
        onBranchSelect={onBranchSelect}
        folders={statusFolders}
        selectedFolder={
          active
            ? (() => {
                const workspace = workspaces.find((w) => w.path === active.workspacePath);
                const alias = workspace ? workspaceAliases[workspace.id]?.trim() : "";
                return alias || baseName(active.workspacePath);
              })()
            : undefined
        }
        onFolderSelect={handleFolderSelect}
        usagePct={usage?.pct}
        contextMax={contextMax}
        contextSegments={contextSegments}
        onCompactContext={handleCompact}
        onRefreshUsage={handleRefresh}
        compacting={compacting}
        refreshing={refreshing}
        canCompact={Boolean(active) && !streaming && !compacting}
        autoCompact={autoCompact}
        autoCompactDisabled={!sessionKeyValue}
        onAutoCompactEnabledChange={(enabled) => setAutoCompactEnabled(sessionKeyValue, enabled)}
        onAutoCompactThresholdChange={(threshold) => setAutoCompactThreshold(sessionKeyValue, threshold)}
      />
    </div>
  );
}

/** Attachment preview lightbox; hidden until a chip is clicked. */
function AttachmentLightbox({
  zoom,
  onClose,
}: {
  zoom: ZoomImage;
  onClose: () => void;
}) {
  if (!zoom) return null;
  return <ImageLightbox src={zoom.src} name={zoom.name} onClose={onClose} />;
}

interface FooterProps {
  active: ActiveSession | null;
  workspaces: Workspace[];
  queue: QueuedMessage[];
  onRemoveQueued: (id: string) => void;
  onMoveQueued: (id: string, direction: QueueMoveDirection) => void;
  onSendQueuedNow: (id: string) => void;
  onClearQueued?: () => void;
  imageError: string | null;
  branchError: string | null;
  onDismissImageError: () => void;
  onDismissBranchError: () => void;
  images: string[];
  previews: Record<string, AttachmentPreview>;
  onRemoveImage: (path: string) => void;
  draft: string;
  onDraftChange: (value: string) => void;
  onSubmit: (value: string) => void;
  sendShortcut: string;
  onStop: () => void;
  streaming: boolean;
  noEnabledEngines: boolean;
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
  addMenu: ReactNode;
  cliMenu: ReactNode;
  permissionMenu: ReactNode;
  supportsImages: boolean;
  onPasteImages: (files: File[]) => void;
  /** Files pasted from the OS clipboard, resolved to absolute paths by the
   *  native clipboard read; absent = no active session, pasted files ignored. */
  onPastePaths?: (paths: string[]) => void;
  /** OS files dropped on the composer (desktop: absolute paths). Absent =
   *  no active session: drops stay ignored. */
  onDropPaths?: (paths: string[]) => void;
  /** Web-bridge drop: image File blobs only (browsers expose no path). */
  onDropFiles?: (files: File[]) => void;
  sessionUsage: unknown;
  contextMax: number;
  branch: string | undefined;
  branches: BranchInfo[] | undefined;
  onBranchSelect: (name: string) => void;
  branchRepoName: string | undefined;
  startNewChat: (workspacePath: string) => void;
}

function RecoveredInput({ active, session }: { active: ActiveSession; session: string }) {
  const { t } = useTranslation();
  const input = useChatStore(state => state.bySession[session]?.recoveredInput);
  const provider = useChatStore(state => resolveSessionProvider(
    active, state.bySession[session], state.providers[active.engine],
  ) ?? null);
  if (!input?.source || input.source.workspacePath !== active.workspacePath || input.source.engine !== active.engine) return null;
  const changed = input.source.provider !== undefined && input.source.provider !== provider;
  if (!input.computerUse && !changed) return null;
  const update = (choice: "provider" | "text") => useChatStore.setState(state => {
    const current = state.bySession[session];
    if (current?.recoveredInput !== input || !input.source) return {};
    const recoveredInput = choice === "text" ? { ...input, computerUse: false }
      : { ...input, source: { ...input.source, provider } };
    const error = current.error === t("chat.retryOriginalProvider") ? null : current.error;
    return { bySession: { ...state.bySession, [session]: { ...current, recoveredInput, error } } };
  });
  return (
    <div className="flex flex-wrap items-center gap-2 text-caption-1-medium text-text-secondary">
      {input.computerUse && <>
        <strong>{t("chat.queueComputerUse")}</strong>
        <button type="button" onClick={() => update("text")}>{t("chat.retryAsText")}</button>
      </>}
      {changed && <>
        <span>{t("chat.retryOriginalProvider")}</span>
        <button type="button" onClick={() => update("provider")}>{t("chat.retryUseProvider")}</button>
      </>}
    </div>
  );
}

function QueuedMessagesAndErrors({
  active, queue: allItems, onRemoveQueued, onMoveQueued, onSendQueuedNow, onClearQueued,
  imageError, branchError, onDismissImageError, onDismissBranchError,
}: FooterProps) {
  const { t } = useTranslation();
  const queueKey = active ? sessionKey(active.engine, active.sessionId, active.workspacePath) : "";
  const visible = (item: QueuedMessage) => !item.source ||
    (item.source.engine === active?.engine && item.source.workspacePath === active.workspacePath);
  const queue = allItems.filter(visible);
  // 宽幕布: the queue follows the same track as the composer below it.
  const waiting = useChatStore(state => waitingSteers(state.bySession[queueKey]));
  const starting = waiting?.length ? queue.filter(item => waiting.includes(item)) : [];
  const wideLayout = useChatStore((s) => s.wideLayout);
  return (
    <>
      {starting.length > 0 && (
        <div className={centerColumnClass(wideLayout)}>
          <div className="@container max-h-28 space-y-1 overflow-y-auto">
            {starting.map(item => (
              <div key={item.id} role="status" className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-caption-1-medium text-text-secondary">
                <span className="min-w-0 break-words">{t("chat.steerStarting")}</span>
                {item.images.length > 0 && <span>{t("chat.queueImages", { count: item.images.length })}</span>}
                <span className="order-last w-full min-w-0 truncate @[24rem]:order-none @[24rem]:w-auto @[24rem]:flex-1" title={item.text}>
                  {item.text}
                </span>
                <button type="button" className="ml-auto shrink-0" onClick={() => onRemoveQueued(item.id)}>{t("common.cancel")}</button>
              </div>
            ))}
          </div>
        </div>
      )}
      <MessageQueue
        queue={starting.length ? queue.filter(item => !starting.includes(item)) : queue}
        onRemove={onRemoveQueued}
        onMove={onMoveQueued}
        onSendNow={onSendQueuedNow}
        onClear={onClearQueued}
        className={centerColumnClass(wideLayout)}
      />
      <ErrorBanner message={imageError} onDismiss={onDismissImageError} />
      <ErrorBanner message={branchError} onDismiss={onDismissBranchError} />
      {active && <RecoveredInput active={active} session={queueKey} />}
    </>
  );
}

function ComposerOrRequest({
  active, draft, onDraftChange, onSubmit, sendShortcut, onStop, streaming, noEnabledEngines,
  images, composerInputRef, addMenu, cliMenu, permissionMenu, supportsImages, onPasteImages, onPastePaths,
}: FooterProps) {
  // While the CLI waits on an AskUserQuestion the panel takes the composer's
  // place — it covers the input box instead of floating beside it.
  const pendingQuestion = usePendingQuestion();
  // A plan revision awaiting the user's decision takes the same slot; the
  // backend serializes native waiting points, so at most one is pending.
  const pendingPlan = usePendingPlanReview();

  if (pendingPlan) return <PlanReviewDock />;
  if (pendingQuestion) return <QuestionDock onStop={onStop} />;
  return (
    <FooterComposer
      active={active}
      draft={draft}
      onDraftChange={onDraftChange}
      onSubmit={onSubmit}
      sendShortcut={sendShortcut}
      onStop={onStop}
      streaming={streaming}
      noEnabledEngines={noEnabledEngines}
      images={images}
      composerInputRef={composerInputRef}
      addMenu={addMenu}
      cliMenu={cliMenu}
      permissionMenu={permissionMenu}
      supportsImages={supportsImages}
      onPasteImages={onPasteImages}
      onPastePaths={onPastePaths}
    />
  );
}

/** Bottom column of the conversation: the message queue, error banners,
 * attachment chips, the composer, and the branch/folder/usage status bar. */
export function ConversationFooter(props: FooterProps) {
  const {
    active, workspaces, images, previews, onRemoveImage, draft, onDropPaths, onDropFiles, streaming,
    sessionUsage, contextMax, branch, branches, branchRepoName, onBranchSelect, startNewChat,
  } = props;
  /** Composer attachment chip lightbox: preview URL + display name. */
  const [zoomImage, setZoomImage] = useState<ZoomImage>(null);
  const source = useChatStore(state => active
    ? state.bySession[sessionKey(active.engine, active.sessionId, active.workspacePath)]?.recoveredInput?.source
    : undefined);
  const elsewhere = !!source && (source.engine !== active?.engine || source.workspacePath !== active.workspacePath);
  // The draft prop is the store's per-session value, so watching it covers
  // every change source at once: typing, submit-clear, and session switches
  // all re-emit with the latest text (empty string included).
  useEffect(() => {
    if (!elsewhere) pluginBus.emit(COMPOSER_DRAFT_TOPIC, { text: draft });
    else setZoomImage(null);
  }, [draft, elsewhere]);

  const { t } = useTranslation();
  // OS file drop target: the whole footer column (chips + composer + status
  // bar). Images become attachments, other files @mentions at the caret.
  const { dropRef, isDragOver } = useComposerFileDrop({
    disabled: elsewhere || !onDropPaths,
    onDropPaths,
    onDropFiles,
  });

  return (
    <>
      <div
        ref={dropRef}
        className="relative flex w-full flex-col gap-2.5 bg-background-primary-default px-4 pt-2.5 pb-2"
      >
        {isDragOver && (
          <div className="pointer-events-none absolute inset-0 z-10 flex items-center justify-center rounded-xl border-2 border-dashed border-border-focus-ring bg-background-primary-default/85">
            <span className="text-body-medium text-text-secondary">
              {t("chat.dropFilesHint")}
            </span>
          </div>
        )}
        <QueuedMessagesAndErrors {...props} />
        <AttachmentChips
          images={elsewhere ? [] : images}
          previews={previews}
          onRemoveImage={onRemoveImage}
          onZoomImage={setZoomImage}
        />
        <ActiveRunStatus active={active} />
        {elsewhere
          ? <p role="status" className="text-body-medium text-text-secondary">{t("chat.sessionUnsentSourceChanged")}</p>
          : <ComposerOrRequest {...props} />}
        <FooterStatusBar
          active={active}
          streaming={streaming}
          workspaces={workspaces}
          sessionUsage={sessionUsage}
          contextMax={contextMax}
          branch={branch}
          branches={branches}
          branchRepoName={branchRepoName}
          onBranchSelect={onBranchSelect}
          startNewChat={startNewChat}
        />

      </div>
      <AttachmentLightbox zoom={elsewhere ? null : zoomImage} onClose={() => setZoomImage(null)} />
    </>
  );
}
