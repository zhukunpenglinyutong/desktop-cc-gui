import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/dialogs";
import type { ComposerInputHandle } from "@/components/application/ai-chat/ai-chat-composer";
import { focusComposerWhenVisible } from "../focus-composer";
import { sessionKey, useChatStore } from "../store";

function normalizedWorkspace(path: string) {
  if (!/^[a-z]:[\\/]/i.test(path)) return path;
  return path.replaceAll("\\", "/").replace(/\/+$/, "").toLowerCase();
}

export function RevertTurnDialog({ composerInputRef }: {
  composerInputRef: React.RefObject<ComposerInputHandle | null>;
}) {
  const { t } = useTranslation();
  const pending = useChatStore((s) => s.pendingRevert);
  const preview = useChatStore((s) => s.revertPreview);
  const dismiss = useChatStore((s) => s.dismissPendingRevert);
  const confirm = useChatStore((s) => s.confirmPendingRevert);
  const siblingRunning = useChatStore((s) => Boolean(pending && s.openTabs.some((tab) =>
    normalizedWorkspace(tab.workspacePath) === normalizedWorkspace(pending.workspacePath)
    && (tab.engine !== pending.engine || tab.sessionId !== pending.sessionId)
    && s.streamingByKey[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)],
  )));
  if (!pending) return null;
  const details = preview && "context" in preview ? preview : null;
  return (
    <ConfirmDialog
      danger
      label={t(pending.mode === "edit" ? "chat.editMessage" : "chat.revertMessage")}
      confirmDisabled={!details}
      message={t(pending.mode === "edit" ? "chat.editConfirmMessage" : "chat.revertConfirmMessage")}
      onConfirm={() => {
        void confirm().then((key) => {
          const active = useChatStore.getState().active;
          if (active && key === sessionKey(active.engine, active.sessionId, active.workspacePath)) {
            focusComposerWhenVisible(composerInputRef);
          }
        });
      }}
      onCancel={dismiss}
    >
      <div className="mt-2 max-h-[45dvh] space-y-2 overflow-y-auto text-caption-1-regular text-text-secondary">
        <p>{t("chat.revertFileScope")}</p>
        {!preview && <p role="status">{t("chat.revertPreparing")}</p>}
        {preview && "error" in preview && <p role="alert">{t("chat.forkFailed", { reason: preview.error })}</p>}
        {details?.context.kind === "summary" && <p role="status" className="text-text-warning-primary">{t("chat.revertSummaryWarning")}</p>}
        {details?.context.kind === "fresh" && <p>{t("chat.revertFreshContext")}</p>}
        {(siblingRunning || details?.files.otherRunning) && <p role="status" className="text-text-warning-primary">{t("chat.revertSiblingRunning")}</p>}
        {details && (
          <>
            {details.files.files.length > 0 ? (
              <>
                <p>{t("chat.revertFilesToRestore")}</p>
                <ul className="list-disc space-y-1 pl-5">
                  {details.files.files.map((path) => <li key={path} className="break-all">{path}</li>)}
                </ul>
              </>
            ) : <p>{t("chat.revertNoFiles")}</p>}
            {details.files.conflicts.length > 0 && (
              <>
                <p className="text-text-warning-primary">{t("chat.revertFilesSkipped")}</p>
                <ul className="list-disc space-y-1 pl-5">
                  {details.files.conflicts.map((path) => <li key={path} className="break-all">{path}</li>)}
                </ul>
              </>
            )}
            {(!details.files.available || details.files.incomplete) && <p>{t("chat.revertFilesUnverified")}</p>}
          </>
        )}
      </div>
    </ConfirmDialog>
  );
}
