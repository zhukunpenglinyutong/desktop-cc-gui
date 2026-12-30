import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { ChannelOption } from "@/components/application/ai-chat/engine-model-panel";
import { ConfirmDialog } from "@/components/dialogs";
import { PSEUDO_LOCAL } from "@/features/settings/providers";
import type { CodexForkChannel } from "@/lib/ipc";
import { codexForkTarget } from "../fork";
import { sessionKey, useChatStore, type ActiveSession } from "../store";
import { ErrorBanner } from "./ErrorBanner";

export function SessionErrorBanner({ active, channels, message, onDismiss, onRetry }: {
  active: ActiveSession;
  channels?: ChannelOption[];
  message: string;
  onDismiss: () => void;
  onRetry?: () => void;
}) {
  const { t } = useTranslation();
  const { engine, sessionId, workspacePath } = active;
  const key = sessionKey(engine, sessionId, workspacePath);
  const target = useChatStore(s => codexForkTarget(s, active));
  const busy = useChatStore(s => !!s.forkingByKey[key]);
  const [confirm, setConfirm] = useState<{ target: CodexForkChannel; label: string } | null>(null);
  // The picker hides the official option when there are no custom channels.
  const label = target?.providerId === PSEUDO_LOCAL
    ? t("settings.cliOfficial")
    : channels?.find(channel => channel.id === target?.providerId)?.label;
  if (confirm && (confirm.target !== target || confirm.label !== label || busy)) setConfirm(null);
  return (
    <>
      <ErrorBanner
        className="mx-4 mt-3"
        message={message}
        onDismiss={onDismiss}
        onRetry={onRetry}
        action={target && label ? {
          label: t("chat.codexForkChannel"),
          onClick: () => setConfirm({ target, label }),
          pending: !!confirm || busy,
        } : undefined}
      />
      {confirm && sessionId && (
        <ConfirmDialog
          message={t("chat.codexForkConfirm", { channel: confirm.label, modelProvider: confirm.target.modelProvider })}
          confirmLabel={t("chat.codexForkCreate")}
          onCancel={() => setConfirm(null)}
          onConfirm={() => {
            setConfirm(null);
            void useChatStore.getState().forkSession(engine, sessionId, workspacePath, null, confirm.target);
          }}
        >
          <p className="mt-2 text-body-regular text-text-secondary">{t("chat.codexForkPrivacy")}</p>
        </ConfirmDialog>
      )}
    </>
  );
}
