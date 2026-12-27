import { useTranslation } from "react-i18next";
import CircleAlert from "lucide-react/dist/esm/icons/circle-alert";
import Check from "lucide-react/dist/esm/icons/check";
import Copy from "lucide-react/dist/esm/icons/copy";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import { Button } from "@/components/base/buttons/button";
import { useCopied } from "@/hooks/use-copied";
import { InfoTip } from "@/components/base/tooltip/tooltip";
import {
  SettingsCard,
  SettingsRow,
} from "@/components/application/settings/settings-rows";
import { ipc } from "@/lib/ipc";
import { listenSettingsChanged } from "@/lib/events";
import { useTauriEvent } from "@/hooks/use-tauri-event";
import { queueSettingsEdit } from "./settings-write";
import { saveAccessSettings, useAccessSnapshot, useAccessTask } from "./useWebAccessTask";

// The server also rotates after pairing or on a timer. Read the switch
// and its code together so that newer events supersede outstanding reads.
async function readAuth() {
  const settings = await ipc.refreshAppSettings();
  return {
    enabled: settings.webAuthEnabled ?? false,
    key: settings.webAuthKey ?? "",
  };
}

function usePairing() {
  const auth = useAccessSnapshot<Awaited<ReturnType<typeof readAuth>> | null>(null, readAuth);
  const task = useAccessTask();
  useTauriEvent(() => listenSettingsChanged(auth.refresh));

  // Enabling drops old approvals. Null asks the backend to mint the code.
  const setAuth = (enabled: boolean) => task.run(async () => {
    const saved = await saveAccessSettings({
      webAuthEnabled: enabled,
      webAuthKey: null,
    }, () => task.mounted.current);
    if (!saved || !task.mounted.current) return;
    auth.publish({ enabled, key: "" });
    await auth.refresh();
  });

  const rotateKey = () => task.run(async () => {
    await queueSettingsEdit(() => ipc.rotateWebPairKey());
    // The key may have been rotated again or disabled during the command.
    await auth.refresh();
  });

  return {
    authEnabled: auth.value?.enabled ?? false,
    authKey: auth.error || task.busy ? "" : auth.value?.key ?? "",
    authBusy: task.busy || auth.value === null || Boolean(auth.error),
    error: task.error ?? auth.error,
    setAuth,
    rotateKey,
  };
}

/**
 * 授权开关 + pairing key. These are settings-level: they belong to the relay,
 * not to the LAN bridge's runtime — and hiding them whenever the bridge was
 * stopped read as the whole feature having disappeared.
 */
export function WebAuthCard() {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();

  const { authEnabled, authKey, authBusy, error, setAuth, rotateKey } = usePairing();
  // The box is always there — with the switch off it shows a dash
  // placeholder so the card keeps its shape and the reader sees that
  // a key exists only while authorization is on. The copy button is
  // disabled then, so the placeholder can never be copied out.
  const canCopyKey = authEnabled && Boolean(authKey);

  return (
    <SettingsCard>
      <SettingsRow
        anchor="webAuth"
        label={t("settings.webAuth")}
        labelAdornment={<InfoTip label={t("settings.webAuthKeyHint")} icon={CircleAlert} />}
      >
        <Button
          size="small"
          variant={authEnabled ? "secondary" : "primary"}
          disabled={authBusy}
          onClick={() => void setAuth(!authEnabled)}
        >
          {authEnabled ? t("settings.webAuthDisable") : t("settings.webAuthEnable")}
        </Button>
      </SettingsRow>
      <div className="flex w-full flex-1 items-center justify-center pt-3 pr-3 pb-3">
        <div className="flex h-9 w-fit items-center rounded-2lg bg-background-tertiary-default pr-1 pl-1">
          {/* Refresh mirrors the copy button: same size, same hover,
              one separator on each side of the key. */}
          <button
            type="button"
            aria-label={t("settings.webAuthRotate")}
            title={t("settings.webAuthRotate")}
            disabled={!canCopyKey || authBusy}
            onClick={rotateKey}
            className="flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg text-foreground-icon-secondary transition-colors hover:bg-background-secondary-hover hover:text-foreground-icon-primary disabled:cursor-default disabled:text-foreground-icon-quaternary disabled:hover:bg-transparent"
          >
            <RefreshCw className="size-4" aria-hidden />
          </button>
          <span aria-hidden className="mx-2 h-4 w-px shrink-0 bg-separator-border-strong" />
          <span className="font-mono text-title-3 tracking-[0.18em] text-text-primary">
            {canCopyKey ? authKey : "--------"}
          </span>
          <span aria-hidden className="mx-2 h-4 w-px shrink-0 bg-separator-border-strong" />
          <button
            type="button"
            aria-label={copied ? t("common.copied") : t("settings.webAuthCopy")}
            title={copied ? t("common.copied") : t("settings.webAuthCopy")}
            disabled={!canCopyKey}
            onClick={() => {
              if (canCopyKey) copy(authKey);
            }}
            className="flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg text-foreground-icon-secondary transition-colors hover:bg-background-secondary-hover hover:text-foreground-icon-primary disabled:cursor-default disabled:text-foreground-icon-quaternary disabled:hover:bg-transparent"
          >
            {copied ? (
              <Check className="size-4 text-notification-success-foreground" aria-hidden />
            ) : (
              <Copy className="size-4" aria-hidden />
            )}
          </button>
        </div>
      </div>
      {error && <p role="alert" className="px-3 py-2 text-body-2-regular text-text-error-primary">{error}</p>}
    </SettingsCard>
  );
}
