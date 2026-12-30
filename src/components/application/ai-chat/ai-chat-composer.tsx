"use client";

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MutableRefObject,
  type ReactNode,
} from "react";
import { useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";
import GitMerge from "lucide-react/dist/esm/icons/git-merge";
import Globe from "lucide-react/dist/esm/icons/globe";
import {
  Button as AriaButton,
  Dialog as AriaDialog,
  DialogTrigger as AriaDialogTrigger,
  Popover as AriaPopover,
} from "react-aria-components";
import {
  AgentLimitsCard,
  type ContextSegment,
  type UsageLimit,
} from "@/components/application/agent-limits/agent-limits-card";
import { Tooltip, TooltipContent } from "@/components/base/tooltip/tooltip";
import { ProjectFolderMenu } from "@/components/application/ai-chat/project-folder-menu";
import {
  BranchMenu,
  type BranchMenuItem,
} from "@/components/application/ai-chat/branch-menu";
import { ComposerResizeHandle } from "@/components/application/ai-chat/composer-resize-handle";
import { ComposerEditable } from "@/components/application/ai-chat/composer-editable";
import { ComposerToolbar } from "@/components/application/ai-chat/composer-toolbar";
import { ComposerPickerMenus } from "@/components/application/ai-chat/composer-picker-menus";
import { SelectedBotChip } from "@/components/application/ai-chat/composer-bot-chip";
import { useComposerPickers } from "@/components/application/ai-chat/use-composer-pickers";
import { useComposerInputHandle } from "@/components/application/ai-chat/use-composer-input-handle";
import { useResizableComposer } from "@/components/application/ai-chat/use-resizable-composer";
import { getProxyQuickToggleAction, type ProxyQuickToggleState } from "@/components/application/ai-chat/proxy-toggle";
import {
  FILE_TAG_CLASS,
  extractText,
  getCaretOffset,
  htmlFromText,
  renderFileTags,
  sanitizeEditableHtml,
  setCaretOffset,
} from "@/components/application/ai-chat/file-tags";
import { updateSettings } from "@/features/settings/settings-write";
import { ipc } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { EMPTY_ATTACHMENTS } from "@/features/chat/store/attachments";
import { getPromptPasteRecovery } from "@/features/chat/prompt-history";
import { caretAfterPasteEdit, restorePastedText, savePastedTextForDraft } from "@/features/chat/pasted-text-draft";
import { hasPendingPastedText } from "./pasted-text-mention";
import { listenSettingsChanged } from "@/lib/events";
import { useTauriEvent } from "@/hooks/use-tauri-event";
import { ASSUMED_CONTEXT_WINDOW } from "@/features/chat/usage";
import type { AutoCompactSettings } from "@/features/chat/auto-compact-context";
import {
  usePromptCompletion,
  usePromptHistoryNav,
} from "@/components/application/ai-chat/use-prompt-history";
import { cx } from "@/utils/cx";
import { usePopoverState } from "@/utils/use-dismiss-on-outside-press";
import {
  compareByOrder,
  composerStatusRegistry,
  pluginIdFromRegistryKey,
  useRegistry,
} from "@ccgui/plugin-sdk";
import { PluginBoundary } from "@/features/plugins/boundary/PluginBoundary";

/**
 * Board UI → "ai_chat" composer + status bar, adapted to live data. The pill
 * keeps the template visual (add menu, model menu, send control); the field
 * is a textarea so Shift+Enter inserts a newline; while a turn streams the
 * send button becomes a stop control. The status bar renders real branch /
 * workspace / token usage.
 */

/** Imperative handle on the composer's editable field. */
export interface ComposerInputHandle {
  focus: () => void;
  /** Insert plain text at the caret; `@/abs/path` mentions render as chips. */
  insertText: (text: string) => void;
  /** Focus the field and open the `/` picker, appending a line-start `/`
   *  when the caret is not already inside a slash trigger. */
  openSlashPicker: () => void;
}

export interface ComposerProps {
  className?: string;
  /** Controlled field value. */
  value?: string;
  onValueChange?: (value: string) => void;
  /** Fires on the send button and on the configured send gesture (sendShortcut). */
  onSubmit?: (value: string) => void;
  /** Send gesture: "enter" = Enter sends, Shift+Enter newline (default);
   *  "cmdEnter" = ⌘/Ctrl+Enter sends, plain Enter newline. */
  sendShortcut?: "enter" | "cmdEnter";
  /** Fires on the stop button while streaming. */
  onStop?: () => void;
  /** A turn is in flight: send becomes stop. */
  streaming?: boolean;
  /** Greys out send. */
  disabled?: boolean;
  /** Why send is inert ("prerequisite not met"). Carried to the send control as
   *  a tooltip + `aria-disabled` instead of a bare grey button: a native
   *  `disabled` receives neither hover nor focus, so the reason could never be
   *  read (same rule as the auto-compact switch in agent-limits-card). */
  disabledReason?: string;
  /** Slot for the add-attachment menu (template AddMenu). */
  addMenu?: ReactNode;
  /** Slot for the CLI + model switcher (CliMenu). */
  cliMenu?: ReactNode;
  /** Slot for the permission-mode picker (PermissionMenu). */
  permissionMenu?: ReactNode;
  /** The field itself, for focus management and mention insertion. */
  inputRef?: MutableRefObject<ComposerInputHandle | null>;
  /** Clipboard images pasted into the field; absent = paste stays text-only. */
  onPasteImages?: (files: File[]) => void;
  /** Clipboard files resolved to paths (native clipboard read): routed like
   *  a drop. Absent = pasted files stay ignored. */
  onPastePaths?: (paths: string[]) => void;
  /** Active workspace root: enables the `@` file-mention picker. */
  workspacePath?: string;
  /** Identifies the draft in which a long paste should settle. */
  pastedTextDraftKey?: string;
  /** Stable conversation identity, independent of local attachment eligibility. */
  sessionIdentity?: string;
  allowPastedTextFiles?: boolean;
  /** Active session's engine. The `/` picker only lists engine-advertised
   *  (`kind: "cli"`) rows for the engine that reported them. */
  engine?: string;
  /** Overrides the input's placeholder. Set when the send gesture is blocked by
   *  a missing prerequisite, so the field stops advertising an Enter that is
   *  swallowed in that state. */
  placeholder?: string;
}

function useComposerField(onValueChange: ComposerProps["onValueChange"]) {
  const editableRef = useRef<HTMLDivElement>(null);
  // Track active IME composition synchronously; ComposerEditable also checks
  // keyCode 229 for WebKit's candidate-confirming Enter after compositionend.
  const isComposingRef = useRef(false);
  // Reactive mirror of isComposingRef: gates the ghost completion so IME
  // candidates never produce a suggestion.
  const [isComposing, setIsComposing] = useState(false);

  /** Last text we emitted upward; the value-sync effect skips our own echoes. */
  const lastEmittedRef = useRef("");

  const emitChange = useCallback(() => {
    const el = editableRef.current;
    if (!el) return;
    // Keep the DOM truly empty when the text is, so the :empty placeholder
    // shows (browsers like to leave a stray <br> behind).
    const text = extractText(el);
    if (text === "" && el.innerHTML !== "") el.innerHTML = "";
    lastEmittedRef.current = text;
    onValueChange?.(text);
  }, [onValueChange]);

  const syncTags = useCallback(() => {
    const el = editableRef.current;
    if (el && !isComposingRef.current) renderFileTags(el);
  }, []);

  // Replace the field's content programmatically: rebuild DOM from text and
  // put the caret at its end. Shared by the external-value sync (draft
  // restore) and by history recall / Tab accept below.
  const replaceEditableText = useCallback((text: string, caret: number | null = text.length) => {
    const el = editableRef.current;
    if (!el) return;
    el.innerHTML = sanitizeEditableHtml(htmlFromText(text));
    if (caret !== null) setCaretOffset(el, caret);
  }, []);

  // Replace the field's content and emit upward (history recall, Tab accept).
  const setEditableText = useCallback(
    (text: string) => {
      replaceEditableText(text);
      emitChange();
      syncTags();
    },
    [replaceEditableText, emitChange, syncTags],
  );

  return {
    editableRef, lastEmittedRef, isComposingRef, isComposing, setIsComposing,
    emitChange, syncTags, replaceEditableText, setEditableText,
  };
}

type ComposerField = ReturnType<typeof useComposerField>;

function useTagRemoval(field: ComposerField, isCollapsed: boolean) {
  const { editableRef, emitChange } = field;
  // Chip × removal via delegation (chips are raw DOM, not React).
  useEffect(() => {
    if (isCollapsed) return;
    const el = editableRef.current;
    if (!el) return;
    const onClick = (event: MouseEvent) => {
      const close = (event.target as HTMLElement).closest?.(`.${FILE_TAG_CLASS}-close`);
      if (!close) return;
      event.preventDefault();
      event.stopPropagation();
      close.closest(`.${FILE_TAG_CLASS}`)?.remove();
      emitChange();
    };
    el.addEventListener("click", onClick);
    return () => el.removeEventListener("click", onClick);
  }, [editableRef, emitChange, isCollapsed]);
}

function useDraftHistory(
  field: ComposerField,
  value: string | undefined,
  isCollapsed: boolean,
  pastedTextDraftKey?: string,
  sessionIdentity?: string,
) {
  const {
    editableRef, isComposing, isComposingRef, setIsComposing,
    setEditableText, replaceEditableText, lastEmittedRef,
  } = field;
  // Ghost-text completion from prompt history (desktop-cc-gui parity):
  // suffix is painted via data-completion-suffix and accepted with Tab.
  const completion = usePromptCompletion(isComposing ? "" : (value ?? ""));

  // ArrowUp/ArrowDown recall and Tab completion of submitted prompts. Bind any
  // in-memory long-paste attachments directly onto the draft so subsequent
  // edits around the chip keep the original text attached.
  const recallEditableText = useCallback(
    (text: string) => {
      let editableText = text;
      const recovered = getPromptPasteRecovery(text);
      if (recovered && pastedTextDraftKey) {
        useChatStore.setState((state) => {
          const current = state.composerAttachments[pastedTextDraftKey] ?? EMPTY_ATTACHMENTS;
          return {
            composerAttachments: {
              ...state.composerAttachments,
              [pastedTextDraftKey]: {
                ...current,
                pastedTexts: { ...current.pastedTexts, ...recovered },
              },
            },
          };
        });
      } else if (recovered) {
        for (const [mention, paste] of Object.entries(recovered)) {
          editableText = restorePastedText(editableText, mention, paste);
        }
      }
      setEditableText(editableText);
    },
    [pastedTextDraftKey, setEditableText],
  );
  const {
    handleKeyDown: handleHistoryKeyDown,
    resetNavigation: resetHistoryNavigation,
  } = usePromptHistoryNav({
    editableRef,
    setText: recallEditableText,
  });

  // Own echoes already live in the editable DOM. Collapse unmounts it, so
  // expansion must rebuild even an unchanged draft, including its file tags.
  const identity = sessionIdentity ?? pastedTextDraftKey ?? "";
  const previousIdentity = useRef(identity);
  const previousEditable = useRef<HTMLDivElement | null>(null);
  useLayoutEffect(() => {
    if (isCollapsed) {
      previousEditable.current = null;
      isComposingRef.current = false;
      setIsComposing(false);
      resetHistoryNavigation();
      previousIdentity.current = identity;
      return;
    }
    const sameDraft = previousIdentity.current === identity;
    previousIdentity.current = identity;
    if (!sameDraft) {
      isComposingRef.current = false;
      setIsComposing(false);
    }
    const el = editableRef.current;
    const remounted = el !== previousEditable.current;
    previousEditable.current = el;
    if (!el) return;
    const v = value ?? "";
    const previous = lastEmittedRef.current;
    if (sameDraft && v === previous && !remounted) return;
    resetHistoryNavigation();
    lastEmittedRef.current = v;
    if (sameDraft && !remounted && hasPendingPastedText(previous)) {
      const caret = getCaretOffset(el, true);
      replaceEditableText(v, caret < 0 ? null : caretAfterPasteEdit(previous, v, caret));
    } else {
      replaceEditableText(v);
    }
  }, [value, identity, isCollapsed, replaceEditableText, editableRef, lastEmittedRef, isComposingRef, setIsComposing, resetHistoryNavigation]);

  return {
    setEditableText: recallEditableText,
    completionSuffix: completion.suffix,
    acceptCompletion: completion.accept,
    handleHistoryKeyDown,
    resetHistoryNavigation,
  };
}

function useComposerInput({ pastedTextDraftKey, sessionIdentity, value, onValueChange, inputRef, workspacePath }: ComposerProps) {
  const field = useComposerField(onValueChange);
  const { editableRef, isComposingRef, setIsComposing, emitChange, syncTags, lastEmittedRef } = field;
  const resize = useResizableComposer({ editableRef });
  const wrapperRef = useRef<HTMLDivElement>(null);
  const pickers = useComposerPickers({
    editableRef,
    wrapperRef,
    workspacePath,
    value,
    lastEmittedRef,
    emitChange,
    syncTags,
  });
  const history = useDraftHistory(field, value, resize.isCollapsed, pastedTextDraftKey, sessionIdentity);
  useTagRemoval(field, resize.isCollapsed);
  // Expose the field handle (focus + mention insertion from the file tree).
  useComposerInputHandle({
    inputRef,
    editableRef,
    emitChange,
    syncTags,
    updateSlashTrigger: pickers.updateSlashTrigger,
  });

  return {
    setEditableText: field.setEditableText,
    wrapperRef,
    resize,
    pickers,
    editable: {
      ...history,
      editableRef,
      isComposingRef,
      setIsComposing,
      emitChange,
      syncTags,
      mentionOpen: pickers.mention !== null,
      slashOpen: pickers.slash !== null,
      botOpen: pickers.bot !== null,
      promptOpen: pickers.prompt !== null,
      mentionMenuRef: pickers.mentionMenuRef,
      slashMenuRef: pickers.slashMenuRef,
      botMenuRef: pickers.botMenuRef,
      promptMenuRef: pickers.promptMenuRef,
      updateTriggers: pickers.updateTriggers,
    },
  };
}

export function Composer(props: ComposerProps = {}) {
  const {
    className, value, onSubmit, onStop, sendShortcut = "enter", streaming = false,
    disabled = false, disabledReason, addMenu, cliMenu, permissionMenu, onPasteImages,
    onPastePaths, workspacePath, engine, placeholder,
  } = props;
  const { wrapperRef, resize, pickers, editable, setEditableText } = useComposerInput(props);
  const { isCollapsed, getHandleProps, nudge, isResizing, manualHeightPx } = resize;
  const { selectedBot, clearSelectedBot } = pickers;
  const { editableRef, isComposingRef, setIsComposing } = editable;
  const { pastedTextDraftKey, allowPastedTextFiles = true } = props;
  const { t } = useTranslation();
  const pastedTexts = useChatStore((s) => pastedTextDraftKey
    ? s.composerAttachments[pastedTextDraftKey]?.pastedTexts
    : undefined);
  const savingPastedText = hasPendingPastedText(value ?? "");
  const deferredPasteEdits = useRef<(() => void)[]>([]);
  const mountedPasteDraft = useRef<string | undefined>(undefined);
  const flushPasteEdits = useCallback(() => {
    for (const apply of deferredPasteEdits.current.splice(0)) apply();
  }, []);
  useLayoutEffect(() => {
    mountedPasteDraft.current = isCollapsed ? undefined : pastedTextDraftKey;
    return () => {
      mountedPasteDraft.current = undefined;
      flushPasteEdits();
    };
  }, [pastedTextDraftKey, isCollapsed, flushPasteEdits]);
  const onPasteLongText = pastedTextDraftKey && allowPastedTextFiles
    ? (pending: string, text: string) => {
        void savePastedTextForDraft(pastedTextDraftKey, pending, text, (apply) => {
          // A DOM rebuild during IME would discard the candidate. Let the
          // composition commit first, then replace the chip in that draft.
          const owner = useChatStore.getState().composerAttachmentMoves.pendingPastes?.get(pending);
          if (isComposingRef.current && owner && mountedPasteDraft.current === owner.key) {
            deferredPasteEdits.current.push(apply);
          } else {
            apply();
          }
        });
      }
    : undefined;
  const handleComposition = (composing: boolean) => {
    setIsComposing(composing);
    if (!composing) flushPasteEdits();
  };



  return (
    <div
      ref={wrapperRef}
      className={cx(
        "relative flex w-full flex-col gap-1 rounded-2xl border p-2 shadow-xs",
        isCollapsed
          ? "h-2 gap-0 border-transparent bg-transparent p-0 shadow-none"
          : "border-separator-border bg-background-primary-default",
        className,
      )}
    >
      <ComposerResizeHandle
        getHandleProps={getHandleProps}
        nudge={nudge}
        isResizing={isResizing}
        isCollapsed={isCollapsed}
      />
      <ComposerPickerMenus
        isCollapsed={isCollapsed}
        workspacePath={workspacePath}
        engine={engine}
        pickers={pickers}
      />

      {/* Pinned-bot chip above the input, styled after the attachment
          chips (ConversationFooter); × clears the selection. */}
      {!isCollapsed && selectedBot && (
        <SelectedBotChip bot={selectedBot} onClear={clearSelectedBot} />
      )}

      {!isCollapsed && (
        <ComposerEditable
          {...editable}
          setIsComposing={handleComposition}
          sendShortcut={sendShortcut}
          disabled={disabled || savingPastedText}
          onSubmit={onSubmit}
          onPasteImages={onPasteImages}
          onPastePaths={onPastePaths}
          onPasteLongText={onPasteLongText}
          manualHeightPx={manualHeightPx}
          placeholder={placeholder}
        />
      )}

      {!isCollapsed && pastedTexts && (
        <div className="max-h-20 overflow-y-auto px-1.5 text-xs text-text-secondary">
          {Object.entries(pastedTexts).map(([mention, paste]) => (
            <div key={mention} className="flex flex-wrap items-baseline gap-x-2">
              <span role="status">{t("chat.longPasteSaved")}</span>
              <button
                type="button"
                className="rounded text-accent-500 hover:underline focus-visible:outline-2"
                title={mention}
                aria-description={mention}
                onClick={() => {
                  const el = editableRef.current;
                  if (!el) return;
                  const draft = extractText(el);
                  if (!draft.includes(paste.inserted) && !draft.includes(mention)) return;
                  el.focus();
                  setEditableText(restorePastedText(draft, mention, paste));
                }}
              >
                {t("chat.longPasteUndo")}
              </button>
            </div>
          ))}
        </div>
      )}

      {!isCollapsed && (
        <ComposerToolbar
          addMenu={addMenu}
          cliMenu={cliMenu}
          permissionMenu={permissionMenu}
          streaming={streaming}
          disabled={disabled || savingPastedText}
          disabledReason={savingPastedText ? t("chat.longPasteSaving") : disabledReason}
          onStop={onStop}
          onSend={() => onSubmit?.(value ?? "")}
        />
      )}
    </div>
  );
}

/* -------------------------------------------------------------- status bar */
const CONTEXT_POPOVER_CLASSES = cx(
  "w-[340px] max-w-[calc(100vw-32px)] origin-bottom-right",
  "rounded-2xl border border-border-button-default bg-background-primary-default p-2 shadow-dropdown",
  "transition duration-150 ease-out",
  "data-[entering]:opacity-0 data-[entering]:scale-95 data-[entering]:blur-[2px]",
  "data-[exiting]:opacity-0 data-[exiting]:scale-95 data-[exiting]:blur-[2px]",
);

const EMPTY_LIMITS: UsageLimit[] = [];
const EMPTY_PLAN = "";

/**
 * One-click network-proxy switch for the composer footer: the glyph carries
 * the state (dim = off, green = on) and the click persists `systemProxyEnabled`
 * through the same read-modify-write funnel the settings page uses, so the two
 * surfaces can never clobber each other.
 *
 * When off without a usable proxy URL, clicking the visible glyph opens the
 * proxy settings instead of attempting an invalid enable operation.
 */
function ProxyQuickToggle() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const [state, setState] = useState<ProxyQuickToggleState | null>(null);
  const [busy, setBusy] = useState(false);

  const read = useCallback(() => {
    void ipc
      .getAppSettings()
      .then((s) =>
        setState({ enabled: s.systemProxyEnabled ?? false, url: s.systemProxyUrl ?? null }),
      )
      .catch(() => {});
  }, []);

  useEffect(() => read(), [read]);
  // The settings page (desktop or phone) writes the same field.
  useTauriEvent(() => listenSettingsChanged(read));

  const toggle = useCallback(async () => {
    if (busy || !state) return;
    if (getProxyQuickToggleAction(state) === "settings") {
      navigate("/settings?page=proxy");
      return;
    }
    setBusy(true);
    try {
      const next = await updateSettings((settings) => ({
        systemProxyEnabled: !settings.systemProxyEnabled,
      }));
      setState({ enabled: !!next.systemProxyEnabled, url: next.systemProxyUrl ?? null });
    } catch {
      // Persist failed: keep the old glyph, the settings page is where the
      // reason is shown.
    } finally {
      setBusy(false);
    }
  }, [busy, navigate, state]);

  if (!state) return null;
  const { enabled } = state;
  const action = getProxyQuickToggleAction(state);
  const label =
    action === "settings" ? t("chat.proxyConfigure") : enabled ? t("chat.proxyOn") : t("chat.proxyOff");
  const tip =
    action === "settings"
      ? t("chat.proxyTipConfigure")
      : enabled
        ? t("chat.proxyTipOn")
        : t("chat.proxyTipOff");
  // Mirror the context-meter button exactly: react-aria AriaButton, the same
  // shape/focus classes, colour carries the state. That control never shows
  // a stray circle, so this one should not either.
  return (
    <Tooltip>
      <AriaButton
        aria-label={label}
        aria-pressed={action === "toggle" ? enabled : undefined}
        isDisabled={busy}
        onPress={() => void toggle()}
        className={cx(
          "flex cursor-pointer items-center rounded-full p-1.5 outline-none transition-colors duration-150 ease focus-visible:ring-2 focus-visible:ring-border-focus-ring",
          enabled ? "text-notification-success-foreground" : "text-foreground-icon-tertiary",
        )}
      >
        <Globe className="size-4 shrink-0" strokeWidth={1.75} aria-hidden />
      </AriaButton>
      <TooltipContent>{tip}</TooltipContent>
    </Tooltip>
  );
}

/** 16px circular context meter at `pct` percent. */
function ContextRing({ pct }: { pct: number }) {
  const r = 6;
  const c = 2 * Math.PI * r;
  return (
    <svg aria-hidden width="16" height="16" viewBox="0 0 16 16" className="shrink-0 -rotate-90">
      <circle cx="8" cy="8" r={r} fill="none" stroke="var(--color-agent-progress-ring)" strokeWidth="2.5" />
      <circle
        cx="8"
        cy="8"
        r={r}
        fill="none"
        stroke="var(--color-foreground-icon-tertiary)"
        strokeWidth="2.5"
        strokeLinecap="round"
        strokeDasharray={`${(pct / 100) * c} ${c}`}
      />
    </svg>
  );
}

interface WorkspaceProps {
  branch?: string;
  branches?: BranchMenuItem[];
  branchRepoName?: string;
  onBranchSelect?: (name: string) => void;
  folders?: string[];
  selectedFolder?: string;
  onFolderSelect?: (index: number) => void;
}

interface ContextProps {
  usagePct?: number;
  contextMax?: number;
  contextSegments?: ContextSegment[];
  onCompactContext?: () => void;
  onRefreshUsage?: () => void;
  compacting?: boolean;
  refreshing?: boolean;
  canCompact?: boolean;
  autoCompact?: AutoCompactSettings;
  /** No active session: keep the controls visible but inert. */
  autoCompactDisabled?: boolean;
  onAutoCompactEnabledChange?: (enabled: boolean) => void;
  onAutoCompactThresholdChange?: (threshold: number) => void;
}

function StatusPlugins() {
  // Plugin chips (SDK 0.3.9, permission ui:composer-status) render in the
  // left group after the branch switcher, each behind its own boundary.
  const pluginItems = useRegistry(composerStatusRegistry);
  return (
    <>
      {[...pluginItems].sort(compareByOrder).map((def) => {
        const pluginId = pluginIdFromRegistryKey(def.id);
        const Chip = def.component;
        return (
          <PluginBoundary key={def.id} pluginId={pluginId}>
            <Chip />
          </PluginBoundary>
        );
      })}
    </>
  );
}

function WorkspaceStatus({
  branch,
  branches,
  branchRepoName,
  onBranchSelect,
  folders,
  selectedFolder,
  onFolderSelect,
}: WorkspaceProps) {
  return (
    <div className="flex min-w-0 items-center gap-3">
      {folders && folders.length > 0 && (
        <ProjectFolderMenu
          folders={folders}
          selectedName={selectedFolder}
          onSelect={onFolderSelect}
        />
      )}
      {branch &&
        (onBranchSelect ? (
          <BranchMenu
            branches={branches ?? []}
            currentName={branch}
            repoName={branchRepoName}
            onSelect={onBranchSelect}
          />
        ) : (
          <span className="flex items-center gap-1">
            <GitMerge
              className="size-3.5 shrink-0 -scale-y-100 text-foreground-icon-tertiary"
              aria-hidden
            />
            <span className="text-caption-1-regular whitespace-nowrap text-text-tertiary">
              {branch}
            </span>
          </span>
        ))}
      <StatusPlugins />
    </div>
  );
}

function useContextLabels() {
  const { t } = useTranslation();
  return useMemo(
    () => ({
      contextWindow: t("chat.contextWindow"),
      freeSpace: t("chat.freeSpace"),
      planUsageLimits: t("chat.planUsageLimits"),
      managePlan: t("chat.managePlan"),
      compactContext: t("chat.compactContext"),
      compactContextTooltip: t("chat.compactContextTooltip"),
      compacting: t("chat.compacting"),
      refreshUsage: t("chat.refreshUsage"),
      refreshUsageTooltip: t("chat.refreshUsageTooltip"),
      refreshing: t("chat.refreshing"),
      autoCompactThreshold: t("chat.autoCompactThreshold"),
      autoCompactEnable: t("chat.autoCompactEnable"),
      autoCompactDisable: t("chat.autoCompactDisable"),
      autoCompactNoSession: t("chat.autoCompactNoSession"),
    }),
    [t],
  );
}

function ContextPopover({
  usagePct,
  contextMax,
  contextSegments,
  onCompactContext,
  onRefreshUsage,
  compacting,
  refreshing,
  canCompact,
  autoCompact,
  autoCompactDisabled,
  onAutoCompactEnabledChange,
  onAutoCompactThresholdChange,
}: ContextProps) {
  const { t } = useTranslation();
  const limitsText = useContextLabels();
  const { isOpen, setOpen, triggerRef, popoverRef } = usePopoverState();
  const limitsContext = useMemo(
    () => ({ max: contextMax ?? ASSUMED_CONTEXT_WINDOW, segments: contextSegments ?? [] }),
    [contextMax, contextSegments],
  );
  return (
    <AriaDialogTrigger isOpen={isOpen} onOpenChange={setOpen}>
      <AriaButton
        ref={triggerRef}
        aria-label={t("chat.contextWindow")}
        className="flex cursor-pointer items-center gap-1 rounded-[40px] py-1 pr-2 pl-1.5 outline-none transition-colors duration-150 ease focus-visible:ring-2 focus-visible:ring-border-focus-ring"
      >
        <ContextRing pct={usagePct ?? 0} />
        <span className="text-body-2-medium whitespace-nowrap text-text-secondary">
          {usagePct ?? 0}%
        </span>
      </AriaButton>
      <AriaPopover
        ref={popoverRef}
        isNonModal
        placement="top end"
        offset={8}
        className={CONTEXT_POPOVER_CLASSES}
      >
        <AriaDialog aria-label={t("chat.contextWindow")} className="outline-none">
          <AgentLimitsCard
            context={limitsContext}
            plan={EMPTY_PLAN}
            limits={EMPTY_LIMITS}
            text={limitsText}
            onCompact={onCompactContext}
            onRefresh={onRefreshUsage}
            compacting={compacting}
            refreshing={refreshing}
            canCompact={canCompact}
            autoCompact={
              autoCompact
                ? {
                    ...autoCompact,
                    disabled: autoCompactDisabled === true,
                    onEnabledChange: onAutoCompactEnabledChange ?? (() => {}),
                    onThresholdChange: onAutoCompactThresholdChange ?? (() => {}),
                  }
                : undefined
            }
          />
        </AriaDialog>
      </AriaPopover>
    </AriaDialogTrigger>
  );
}

export function StatusBar(props: WorkspaceProps & ContextProps) {
  return (
    <div className="flex h-[26px] w-full items-center justify-between select-none">
      <WorkspaceStatus {...props} />
      <div className="flex shrink-0 items-center gap-3">
        <ProxyQuickToggle />
        {/* Context meter is always on: 0% until the first usage report. */}
        <ContextPopover {...props} />
      </div>
    </div>
  );
}
