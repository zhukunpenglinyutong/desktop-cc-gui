import { useTranslation } from "react-i18next";
import { QRCodeSVG } from "qrcode.react";
import Copy from "lucide-react/dist/esm/icons/copy";
import Check from "lucide-react/dist/esm/icons/check";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import { Button } from "@/components/base/buttons/button";
import { Input } from "@/components/base/input/input";
import { Switch } from "@/components/base/switch/switch";
import { Select, SelectItem } from "@/components/base/select/select";
import {
  SettingsCard,
  SettingsRow,
} from "@/components/application/settings/settings-rows";
import { isWeb } from "@/lib/platform";
import { cx } from "@/utils/cx";
import { WebWanPane } from "./WebWanPane";
import { WebWanRiskDialog } from "./WebWanRiskDialog";
import { useWebAccess } from "./useWebAccess";

/** Compact select trigger (h 32, radius/lg) per settings design conventions. */
const SELECT_TRIGGER = "h-8 min-w-[200px] w-auto gap-1 rounded-lg px-2 py-1.5";

/**
 * Mobile/web access page: starts the LAN bridge (src-tauri/src/web.rs) and
 * shows the token-bearing URL as text + QR. Start/stop are desktop-only —
 * the bridge does not route them, so on web this page is a read-only status.
 *
 * The page is a thin composition: `useWebAccess` owns state and IPC,
 * `WebAccessTabs` the LAN/WAN switch, `LanAccessPane` the bridge card.
 */
export function WebAccessSection() {
  const { t } = useTranslation();
  const model = useWebAccess();
  return (
    <div className="flex w-full flex-col gap-2">
      <WebAccessTabs pane={model.pane} onSelect={model.selectPane} />
      {model.error && (
        <p role="alert" className="text-body-regular text-text-error-primary">
          {t("common.error")}: {model.error}
        </p>
      )}
      {model.pane === "wan" ? (
        <WebWanPane onInfoRefresh={model.refreshInfo} />
      ) : (
        <LanAccessPane model={model} />
      )}
      {model.riskPrompt && (
        <WebWanRiskDialog
          onCancel={model.dismissRiskPrompt}
          onAccept={model.acceptWanRisk}
        />
      )}
    </div>
  );
}

/** LAN / WAN segmented control. The WAN tab sits behind the one-time risk
 *  gate; the click is intercepted in `selectPane` while unaccepted. */
function WebAccessTabs({
  pane,
  onSelect,
}: {
  pane: "lan" | "wan";
  onSelect: (pane: "lan" | "wan") => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex w-fit items-center gap-1 rounded-full bg-background-tertiary-default p-1">
      {(["lan", "wan"] as const).map((id) => (
        <button
          key={id}
          type="button"
          data-setting-anchor={id === "lan" ? "webLanTab" : "webWanTab"}
          aria-pressed={pane === id}
          onClick={() => onSelect(id)}
          className={cx(
            "cursor-pointer rounded-full px-3 py-1 text-body-2-medium transition-colors",
            pane === id
              ? "bg-background-primary-default text-text-primary shadow-sm"
              : "text-text-secondary hover:text-text-primary",
          )}
        >
          {t(id === "lan" ? "settings.webLan" : "settings.webWan")}
        </button>
      ))}
    </div>
  );
}

type BridgeProps = { model: ReturnType<typeof useWebAccess> };

function BridgeCredentials({ model }: BridgeProps) {
  const { t } = useTranslation();
  return (
    <>
      <SettingsRow
        label={t("settings.webAccessPort")}
        description={t("settings.webAccessPortDesc")}
      >
        <div className="flex items-center gap-2">
          <Input
            aria-label={t("settings.webAccessPort")}
            size="small"
            className="w-28"
            inputClassName="text-center"
            inputMode="numeric"
            placeholder={t("settings.webAccessPortAuto")}
            isReadOnly={model.busy}
            value={model.portDraft}
            onChange={(v) => model.setPortDraft(v.replace(/\D/g, ""))}
            onBlur={model.commitPort}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
              if (e.key === "Enter") e.currentTarget.blur();
            }}
          />
          {Boolean(model.portDraft) && (
            <Button size="small" variant="ghost" disabled={model.busy} onClick={model.resetPort}>
              {t("settings.webAccessPortReset")}
            </Button>
          )}
        </div>
      </SettingsRow>
      <SettingsRow
        label={t("settings.webAccessToken")}
        description={t("settings.webAccessTokenDesc")}
      >
        <div className="flex items-center gap-2">
          <Input
            aria-label={t("settings.webAccessToken")}
            size="small"
            className="w-56"
            inputClassName="font-mono text-xs"
            value={model.tokenDraft}
            isReadOnly={model.busy || model.rotatingToken}
            onChange={model.setTokenDraft}
            onBlur={model.commitToken}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
              if (e.key === "Enter") e.currentTarget.blur();
            }}
          />
          <Button
            size="small"
            variant="secondary"
            disabled={model.busy || model.rotatingToken}
            onClick={() => void model.rotateToken()}
            title={t("settings.webAccessRotateToken")}
          >
            <RefreshCw
              className={cx("size-3.5", model.rotatingToken && "animate-spin")}
            />
            {t("settings.webAccessRotateTokenBtn")}
          </Button>
        </div>
      </SettingsRow>
    </>
  );
}

/** Bridge controls: start/stop, autostart, port, token, restart notice. */
function LanBridgeRows({ model }: { model: ReturnType<typeof useWebAccess> }) {
  const { t } = useTranslation();
  return (
    <>
      <SettingsRow
        label={model.info ? t("settings.webAccessRunning") : t("settings.webAccessStopped")}
        description={t("settings.webAccessDesc")}
      >
        {!isWeb && (
          <Button
            size="small"
            variant={model.info ? "secondary" : "primary"}
            disabled={model.busy}
            onClick={() => void (model.info ? model.stop() : model.start())}
          >
            {model.info ? t("settings.webAccessStop") : t("settings.webAccessStart")}
          </Button>
        )}
      </SettingsRow>
      {!isWeb && (
        <SettingsRow
          label={t("settings.webAccessAutoStart")}
          description={t("settings.webAccessAutoStartDesc")}
        >
          <Switch
            size="sm"
            aria-label={t("settings.webAccessAutoStart")}
            isSelected={model.autoStart}
            isDisabled={model.saving}
            onChange={model.handleAutoStartChange}
          />
        </SettingsRow>
      )}
      {!isWeb && <BridgeCredentials model={model} />}
      {model.needsRestart && (
        <div className="mx-3 my-1 flex items-center justify-between gap-3 rounded-lg bg-background-tertiary-warning p-2.5">
          <span className="text-body-2-medium text-text-warning-primary">
            {t("settings.webAccessRestartNotice")}
          </span>
          <Button
            size="small"
            variant="secondary"
            onClick={() => void model.restart()}
            disabled={model.busy}
          >
            {t("settings.webAccessRestartBtn")}
          </Button>
        </div>
      )}
    </>
  );
}

/** LAN pane: bridge card (host-IP picker included) plus the URL and QR. */
function LanAccessPane({ model }: { model: ReturnType<typeof useWebAccess> }) {
  const { t } = useTranslation();
  return (
    <>
      <SettingsCard>
        <LanBridgeRows model={model} />
        {model.info && (
          <SettingsRow
            label={t("settings.webAccessHostIp")}
            description={t("settings.webAccessHostIpDesc")}
          >
            <Select
              aria-label={t("settings.webAccessHostIp")}
              selectedKey={model.activeIp}
              onSelectionChange={model.handleIpChange}
              triggerClassName={SELECT_TRIGGER}
            >
              {model.availableIps.map((entry) => (
                <SelectItem key={entry.ip} id={entry.ip} textValue={entry.label}>
                  {entry.label}
                </SelectItem>
              ))}
            </Select>
          </SettingsRow>
        )}
        {model.info && (
          <div className="flex w-full flex-col gap-2 py-3 pr-3">
            <p className="text-body-regular text-text-primary">{t("settings.webAccessUrl")}</p>
            <div className="flex h-8 w-full items-center gap-1 rounded-2lg bg-background-tertiary-default pr-1 pl-2">
              <span
                className="min-w-0 flex-1 truncate text-body-regular text-text-primary"
                title={model.displayUrl}
              >
                {model.displayUrl}
              </span>
              <button
                type="button"
                aria-label={t("settings.webAccessCopy")}
                title={model.copied ? t("common.copied") : t("settings.webAccessCopy")}
                onClick={model.copyUrl}
                className="flex size-7 shrink-0 cursor-pointer items-center justify-center rounded-lg text-foreground-icon-secondary transition-colors hover:bg-background-secondary-hover hover:text-foreground-icon-primary"
              >
                {model.copied ? (
                  <Check className="size-4 text-notification-success-foreground" aria-hidden />
                ) : (
                  <Copy className="size-4" aria-hidden />
                )}
              </button>
            </div>
            <p className="text-body-2-regular text-text-secondary">
              {t("settings.webAccessScanHint")}
            </p>
          </div>
        )}
      </SettingsCard>
      {model.info && (
        <div className="flex w-full flex-col items-center gap-3 py-2">
          <div className="rounded-2xl border border-separator-border bg-white p-3 shadow-sm">
            <QRCodeSVG value={model.displayUrl} size={180} />
          </div>
          <p className="max-w-[420px] text-center text-body-2-regular text-text-error-primary">
            {t("settings.webAccessWarning")}
          </p>
        </div>
      )}
    </>
  );
}
