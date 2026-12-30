import { useCallback, useEffect, useLayoutEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import type { ComposerInputHandle } from "@/components/application/ai-chat/ai-chat-composer";
import { mentionToken } from "@/components/application/ai-chat/file-tags";
import { pickFiles } from "@/lib/platform";
import { interruptFromUi, useChatStore, sessionKey as toSessionKey, type ActiveSession } from "../store";
import { composerSourceChanged } from "../store/session-utils";
import { parseAppCommand } from "@/components/application/ai-chat/app-commands";
import { COMPUTER_USE_SETTINGS_HASH, computerUseRefusalKey } from "../computer-use";
import { useMcpPanel } from "@/features/mcp/panel";
import { recordPrompt } from "../prompt-history";
import { watchTab, type OwnershipLease } from "../store/ownership";
import { sendSizeError } from "../store/rewind-context";
import type { SendOptions } from "../store/types";
import type { PrepareFollow } from "./send-follow";
import { IMAGE_EXTENSIONS, useAttachmentKey } from "./use-composer-images";

interface ComposerActionOptions {
  active: ActiveSession | null;
  sessionKey: string;
  streaming: boolean;
  images: string[];
  clearImages: () => void;
  importImageFiles: (paths: string[], supported: boolean) => void;
  supportsImages: boolean;
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
  prepareFollow?: PrepareFollow;
}

function useComposerStoreActions() {
  return useChatStore(
    useShallow((s) => ({
      setDraft: s.setDraft,
      clearPendingMention: s.clearPendingMention,
      send: s.send,
      queueMessage: s.queueMessage,
      startNewChat: s.startNewChat,
      compactContext: s.compactContext,
      setSessionError: s.setSessionError,
    })),
  );
}

type ComposerActions = ReturnType<typeof useComposerStoreActions>;

function useSubmit(
  { active, sessionKey, streaming, images, clearImages, prepareFollow }: ComposerActionOptions,
  { setDraft, send, queueMessage, startNewChat, compactContext, setSessionError }: ComposerActions,
) {
  const { t } = useTranslation();
  const engines = useChatStore((s) => s.engines);

  return useCallback(
    (value: string) => {
      if (!active || (!value.trim() && images.length === 0)) return;
      const state = useChatStore.getState();
      if (state.forkingByKey[sessionKey]) return;
      const consume = () => {
        recordPrompt(value);
        setDraft(sessionKey, "");
        clearImages();
      };
      const dispatch = (prompt: string, options?: SendOptions) => {
        const sizeError = sendSizeError(prompt, images, !!state.bySession[sessionKey]?.rewindAttachments);
        if (sizeError) {
          setSessionError(sessionKey, t(sizeError));
          return;
        }
        const resume = prepareFollow?.();
        if (streaming) {
          queueMessage(prompt, images, options, active);
          consume();
          resume?.();
          return;
        }
        const text = state.drafts[sessionKey];
        const paths = state.composerAttachments[sessionKey]?.images;
        void send(prompt, images, {
          ...options,
          isCurrent: () => {
            const current = useChatStore.getState();
            return current.drafts[sessionKey] === text
              && current.composerAttachments[sessionKey]?.images === paths
              && !current.bySession[sessionKey]?.streaming && !current.streamingByKey[sessionKey];
          },
          onAccepted: consume,
        }, active).then((accepted) => {
          if (accepted) resume?.();
        });
      };
      // App commands resolve BEFORE the draft is cleared: a computer-use
      // send this session cannot honor leaves the user's text and
      // attachments in place to fix.
      const appCommand =
        images.length === 0
          ? parseAppCommand(value, active.workspacePath)
          : null;
      if (appCommand?.command === "cua") {
        // A web-access client cannot drive this machine at all; say so even
        // for the bare form instead of opening a settings page it can't use.
        const refusal = computerUseRefusalKey(engines, active.engine);
        if (refusal === "chat.cuaDesktopOnly") {
          setSessionError(sessionKey, t(refusal));
          return;
        }
        // Bare form opens the setup door: permission status and the grant
        // flow live in Settings → 电脑操控.
        if (!appCommand.arg) {
          window.location.hash = COMPUTER_USE_SETTINGS_HASH;
          return;
        }
        if (refusal) {
          setSessionError(sessionKey, t(refusal));
          return;
        }
      }
      if (appCommand?.command === "new") {
        startNewChat(active.workspacePath, undefined, consume);
        return;
      }
      if (appCommand?.command !== "mcp" && composerSourceChanged(useChatStore.getState(), active)) {
        useChatStore.setState({ actionError: t("chat.sessionUnsentSourceChanged") });
        return;
      }
      // App commands are handled locally; catalog commands take precedence.
      if (appCommand?.command === "compact" && active.sessionId && !streaming) {
        consume();
        void compactContext(sessionKey);
        return;
      }
      if (appCommand?.command === "mcp") {
        consume();
        useMcpPanel.getState().openPanel();
        return;
      }
      if (appCommand?.command === "cua") dispatch(appCommand.arg, { computerUse: true });
      else dispatch(value);
    },
    [active, images, streaming, sessionKey, setDraft, clearImages, send, queueMessage, startNewChat, compactContext, engines, setSessionError, t, prepareFollow],
  );
}

function usePendingMention(
  { sessionKey, composerInputRef }: ComposerActionOptions,
  clearPendingMention: ComposerActions["clearPendingMention"],
) {
  const pendingMention = useChatStore((s) => s.pendingMention);
  // 文件树「+」的 pendingMention 是全局信号：分屏时只有当前聚焦那一栏（就是
  // 全局 active 所在的格子）能消费它，否则每个格子的输入框都会插一份。
  const activeSessionKey = useChatStore((s) =>
    s.active ? toSessionKey(s.active.engine, s.active.sessionId, s.active.workspacePath) : "",
  );

  // File-tree "+" asks the composer to insert an @path mention at the caret.
  useEffect(() => {
    if (!pendingMention) return;
    if (activeSessionKey !== sessionKey) return;
    clearPendingMention();
    const input = composerInputRef.current;
    if (!input) return;
    input.focus();
    input.insertText(`${mentionToken(pendingMention.path)} `);
  }, [
    pendingMention,
    activeSessionKey,
    sessionKey,
    clearPendingMention,
    composerInputRef,
  ]);
}

function useIncomingFiles({
  active,
  sessionKey,
  composerInputRef,
  importImageFiles,
  supportsImages,
}: ComposerActionOptions) {
  const { t } = useTranslation();
  const target = useAttachmentKey(sessionKey);
  const displayed = useRef<string | null>(sessionKey);
  useLayoutEffect(() => {
    displayed.current = sessionKey;
    return () => { displayed.current = null; };
  }, [sessionKey]);
  // Shared partition for the file picker, OS drops, and clipboard file
  // pastes: images flow through the sandboxed image pipeline (chips); every
  // other file becomes an @mention at the caret — same as the file tree's
  // "+" — so its content stays live instead of a frozen sandbox copy.
  const routeIncomingPaths = useCallback(
    (paths: string[], insertMentions = true) => {
      if (paths.length === 0) return;
      const imagePaths: string[] = [];
      const mentionPaths: string[] = [];
      for (const path of paths) {
        const ext = path.split(".").pop()?.toLowerCase() ?? "";
        (IMAGE_EXTENSIONS.includes(ext) ? imagePaths : mentionPaths).push(path);
      }
      if (insertMentions && mentionPaths.length > 0) {
        const key = target();
        if (key === null) return;
        const text = `${mentionPaths.map(mentionToken).join(" ")} `;
        const input = composerInputRef.current;
        if (input && displayed.current === key) {
          input.focus();
          input.insertText(text);
        } else {
          // The native picker or clipboard can finish after a tab switch.
          // Append to the original draft without focusing the new editor.
          const { drafts, setDraft } = useChatStore.getState();
          const draft = drafts[key] ?? "";
          setDraft(key, draft + (/\S$/.test(draft) ? " " : "") + text);
        }
      }
      if (imagePaths.length > 0) importImageFiles(imagePaths, supportsImages);
    },
    [composerInputRef, importImageFiles, supportsImages, target],
  );

  // "Add → Files and folders": native multi-picker.
  const picker = useRef<OwnershipLease | null>(null);
  useLayoutEffect(() => {
    picker.current = null;
  }, [sessionKey]);
  const handleAddAttachments = useCallback(() => {
    if (picker.current?.isCurrent()) return;
    const owner = watchTab(sessionKey);
    picker.current = owner;
    void (async () => {
      try {
        const picked = await pickFiles(t("chat.addFilesFolders"));
        // Existing conversations require the originating editor. An unsent
        // draft can receive mentions in the background, including after it
        // acquires a native session id. Images always follow the move log.
        const destination = target();
        const pending = active?.sessionId === null;
        const insertMentions = destination !== null && (pending
          ? owner.isCurrent() || destination !== sessionKey
          : owner.isCurrent() && displayed.current === sessionKey);
        routeIncomingPaths(picked, insertMentions);
      } finally {
        owner.release();
        if (picker.current === owner) picker.current = null;
      }
    })();
  }, [t, routeIncomingPaths, sessionKey, target, active?.sessionId]);
  return { routeIncomingPaths, handleAddAttachments };
}

/** Composer submit/draft/attach/stop handlers plus the pending-@mention
 * bridge, so ChatConversation stays a composition layer. */
export function useComposerActions(options: ComposerActionOptions) {
  const { active, sessionKey, composerInputRef } = options;
  const actions = useComposerStoreActions();
  const { setDraft, clearPendingMention } = actions;
  const submit = useSubmit(options, actions);
  usePendingMention(options, clearPendingMention);
  const { routeIncomingPaths, handleAddAttachments } = useIncomingFiles(options);

  const handleDraftChange = useCallback(
    (v: string) => setDraft(sessionKey, v),
    [sessionKey, setDraft],
  );

  const handleStop = useCallback(() => void interruptFromUi(active), [active]);
  const handlePickSkills = useCallback(
    () => composerInputRef.current?.openSlashPicker(),
    [composerInputRef],
  );

  return {
    submit,
    handleDraftChange,
    handleAddAttachments,
    /** OS file drop onto the composer (absolute native paths). */
    handleDroppedPaths: routeIncomingPaths,
    handleStop,
    handlePickSkills,
  };
}
