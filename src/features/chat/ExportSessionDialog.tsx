import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Check from "lucide-react/dist/esm/icons/check";
import Copy from "lucide-react/dist/esm/icons/copy";
import Download from "lucide-react/dist/esm/icons/download";
import { Button } from "@/components/base/buttons/button";
import { Checkbox } from "@/components/base/checkbox/checkbox";
import { engineDisplayName } from "@/components/application/ai-chat/session-engine-filter";
import { ModalShell } from "@/components/dialogs";
import { copyText } from "@/lib/clipboard";
import { errorText } from "@/lib/errors";
import type { SessionMeta } from "@/lib/ipc";
import {
  buildExportFilename,
  exportTitle,
  formatSessionMarkdown,
  readExportMarkdownPrefs,
  resolveSessionMessagesForExport,
  saveSessionMarkdownFile,
  writeExportMarkdownPrefs,
  type ExportMarkdownLabels,
  type ExportMarkdownOptions,
} from "./export-markdown";
import { isExportTargetStreaming, validExportTarget } from "./export-target";
import { useChatStore } from "./store";

const COPY_FEEDBACK_MS = 1500;

export function ExportSessionDialog({
  session,
  onClose,
  onSavingChange,
}: {
  session: SessionMeta;
  onClose: () => void;
  onSavingChange?: (saving: boolean) => void;
}) {
  const { t } = useTranslation();
  const [options, setOptions] = useState<ExportMarkdownOptions>(() => readExportMarkdownPrefs());
  // Distinguish loading messages (cancellable by closing the dialog) from an
  // open native OS save dialog (dialog stays locked so a second save dialog
  // cannot be spawned concurrently).
  const [busyAction, setBusyAction] = useState<"loading-save" | "saving" | "copy" | null>(null);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const streaming = useChatStore((s) => isExportTargetStreaming(session, s));

  const mountedRef = useRef(true);
  const requestIdRef = useRef(0);
  const readRef = useRef<AbortController | null>(null);
  const copyTimerRef = useRef<number | null>(null);

  useLayoutEffect(() => {
    setBusyAction(null);
    setCopied(false);
    setError(null);
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      requestIdRef.current += 1;
      readRef.current?.abort();
      readRef.current = null;
      if (copyTimerRef.current !== null) {
        window.clearTimeout(copyTimerRef.current);
        copyTimerRef.current = null;
      }
    };
  }, [session.engine, session.sessionId, session.workspacePath, session.remote, session.remotePath, session.filePath]);

  const title = exportTitle(session, t("chat.untitledSession"));
  const engineName = engineDisplayName(session.engine);

  const labels = useMemo<ExportMarkdownLabels>(
    () => ({
      untitledSession: t("chat.untitledSession"),
      metaEngine: t("chat.exportMarkdown.metaEngine"),
      metaWorkspace: t("chat.exportMarkdown.metaWorkspace"),
      metaSessionId: t("chat.exportMarkdown.metaSessionId"),
      metaExportedAt: t("chat.exportMarkdown.metaExportedAt"),
      roleUser: t("chat.exportMarkdown.roleUser"),
      roleAssistant: t("chat.exportMarkdown.roleAssistant"),
      thinkingSummary: t("chat.exportMarkdown.thinkingSummary"),
      toolSummary: (name, path) =>
        path
          ? t("chat.exportMarkdown.toolSummaryWithPath", { name, path })
          : t("chat.exportMarkdown.toolSummary", { name }),
      toolArgsLabel: t("chat.exportMarkdown.toolArgs"),
      toolResultLabel: t("chat.exportMarkdown.toolResult"),
      toolOutputTruncated: (omittedChars) =>
        t("chat.exportMarkdown.toolOutputTruncated", { count: omittedChars }),
      attachedImages: (count) => t("chat.exportMarkdown.attachedImages", { count }),
      compactedMarker: t("chat.exportMarkdown.compactedMarker"),
    }),
    [t],
  );

  const updateOption = useCallback(
    (patch: Partial<ExportMarkdownOptions>) => {
      setOptions((prev) => {
        const next = { ...prev, ...patch };
        writeExportMarkdownPrefs(next);
        return next;
      });
      setCopied(false);
      setError(null);
    },
    [],
  );

  const buildMarkdown = useCallback(async (): Promise<string | null> => {
    const controller = new AbortController();
    readRef.current = controller;
    const messages = await resolveSessionMessagesForExport(session, options, controller.signal);
    if (controller.signal.aborted) return null;
    const formatted = formatSessionMarkdown(session, messages, options, labels);
    if (formatted.exportedCount === 0) {
      throw new Error(t("chat.exportMarkdown.empty"));
    }
    return formatted.markdown;
  }, [session, options, labels, t]);

  const runAction = useCallback(
    async (mode: "save" | "copy") => {
      if (busyAction !== null) return;
      const requestId = ++requestIdRef.current;
      setBusyAction(mode === "save" ? "loading-save" : "copy");
      setError(null);
      if (mode === "copy") setCopied(false);
      try {
        const markdown = await buildMarkdown();
        if (!mountedRef.current || requestId !== requestIdRef.current || !markdown) return;

        if (!validExportTarget(session, useChatStore.getState())) {
          throw new Error(t("chat.exportMarkdown.sourceError"));
        }

        if (mode === "copy") {
          const ok = await copyText(markdown, () =>
            mountedRef.current && requestId === requestIdRef.current &&
            validExportTarget(session, useChatStore.getState()),
          );
          if (!mountedRef.current || requestId !== requestIdRef.current) return;
          if (!ok) {
            setError(t("chat.exportMarkdown.copyFailed"));
            return;
          }
          setCopied(true);
          if (copyTimerRef.current !== null) window.clearTimeout(copyTimerRef.current);
          copyTimerRef.current = window.setTimeout(() => {
            if (mountedRef.current) setCopied(false);
            copyTimerRef.current = null;
          }, COPY_FEEDBACK_MS);
          return;
        }

        const filename = buildExportFilename(session);
        setBusyAction("saving");
        onSavingChange?.(true);
        const result = await saveSessionMarkdownFile(
          markdown,
          filename,
          t("chat.exportMarkdown.dialogTitle"),
        ).finally(() => onSavingChange?.(false));
        if (!mountedRef.current || requestId !== requestIdRef.current) return;
        if (result.status !== "cancelled") {
          onClose();
        }
      } catch (err: unknown) {
        if (!mountedRef.current || requestId !== requestIdRef.current) return;
        const message = errorText(err);
        if (message === "export_opencode_limit") setError(t("chat.exportMarkdown.opencodeLimit"));
        else if (message === "export_source_mismatch") setError(t("chat.exportMarkdown.sourceError"));
        else if (["export_incomplete", "Invalid export snapshot", "Invalid export chunk"].includes(message)) {
          setError(t("chat.exportMarkdown.incomplete"));
        }
        else setError(message || t("chat.exportMarkdown.failed"));
      } finally {
        if (mountedRef.current && requestId === requestIdRef.current) {
          readRef.current = null;
          setBusyAction(null);
        }
      }
    },
    [busyAction, buildMarkdown, onClose, onSavingChange, session, t],
  );

  const busy = busyAction !== null;
  const saveDialogOpen = busyAction === "saving";
  const handleClose = useCallback(() => {
    if (saveDialogOpen) return;
    onClose();
  }, [onClose, saveDialogOpen]);

  return (
    <ModalShell
      onClose={handleClose}
      label={t("chat.exportMarkdown.title")}
      className="w-[420px] max-w-[calc(100vw-2rem)]"
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          void runAction("save");
        }}
        className="flex flex-col gap-3"
      >
        <div className="flex flex-col gap-1">
          <h2 className="text-body-medium text-text-primary">
            {t("chat.exportMarkdown.title")}
          </h2>
          <p className="truncate text-caption-1-regular text-text-secondary" title={title}>
            {engineName} · {title}
          </p>
        </div>

        <div className="flex flex-col gap-2.5 rounded-lg bg-background-secondary-default p-3">
          <Checkbox
            size="sm"
            isSelected={options.includeThinking}
            isDisabled={busy}
            onChange={(checked) => updateOption({ includeThinking: checked })}
            hint={t("chat.exportMarkdown.includeThinkingHint")}
          >
            {t("chat.exportMarkdown.includeThinking")}
          </Checkbox>
          <Checkbox
            size="sm"
            isSelected={options.includeTools}
            isDisabled={busy}
            onChange={(checked) => updateOption({ includeTools: checked })}
            hint={t(session.engine === "agy" ? "chat.exportMarkdown.agyHint" : "chat.exportMarkdown.includeToolsHint")}
          >
            {t("chat.exportMarkdown.includeTools")}
          </Checkbox>
        </div>

        <p className="text-caption-1-regular text-text-secondary">
          {t("chat.exportMarkdown.privacy")}
          {options.includeThinking && t("chat.exportMarkdown.shareThinking")}
          {options.includeTools && t("chat.exportMarkdown.shareTools")}
          {session.remote && t("chat.exportMarkdown.remoteCache")}
          {session.engine === "dsh" && t("chat.exportMarkdown.dshScope")}
        </p>

        {streaming && (
          <p className="text-caption-1-regular text-text-tertiary">
            {t("chat.exportMarkdown.streamingNotice")}
          </p>
        )}

        {error && (
          <p role="alert" className="text-caption-1-regular text-text-error-primary">
            {error}
          </p>
        )}

        <div className="mt-1 flex flex-wrap items-center justify-end gap-2">
          <Button type="button" variant="secondary" size="small" disabled={saveDialogOpen} onClick={handleClose}>
            {t("common.cancel")}
          </Button>
          <Button
            type="button"
            variant="secondary"
            size="small"
            leadingIcon={copied ? Check : Copy}
            disabled={busy}
            onClick={() => void runAction("copy")}
          >
            {busyAction === "copy"
              ? t("chat.exportMarkdown.exporting")
              : copied
                ? t("chat.exportMarkdown.copied")
                : t("chat.exportMarkdown.copyButton")}
          </Button>
          <Button
            type="submit"
            variant="primary"
            size="small"
            leadingIcon={Download}
            autoFocus
            disabled={busy}
          >
            {busyAction === "loading-save" || busyAction === "saving"
              ? t("chat.exportMarkdown.exporting")
              : t("chat.exportMarkdown.exportButton")}
          </Button>
        </div>
      </form>
    </ModalShell>
  );
}
