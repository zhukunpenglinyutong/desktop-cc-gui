import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/base/buttons/button";
import { Chip } from "@/components/base/chips/chip";
import {
  SettingsCard,
  SettingsRow,
  SettingsSectionLabel,
} from "@/components/application/settings/settings-rows";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { errorText } from "@/lib/errors";
import { IS_MAC } from "@/lib/platform";
import { ipc, type ComputerUsePermissionStatus } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { engineSupportsComputerUse } from "@/features/chat/computer-use";

function usePermissionStatus() {
  const [status, setStatus] = useState<ComputerUsePermissionStatus | null>(null);
  const [error, setError] = useState<string | null>(null);

  const sequence = useRef(0);

  const refreshStatus = useCallback(async () => {
    const token = ++sequence.current;
    try {
      const next = await ipc.computerUsePermissionStatus();
      if (token !== sequence.current) return;
      setStatus(next);
      setError(null);
    } catch (error) {
      if (token === sequence.current) setError(errorText(error));
    }
  }, []);

  useEffect(() => {
    void refreshStatus();
    return () => { sequence.current++; };
  }, [refreshStatus]);

  const openPane = async (kind: "accessibility" | "screenRecording") => {
    const token = ++sequence.current;
    try {
      await ipc.computerUseOpenPermissionSettings(kind);
      if (token === sequence.current) await refreshStatus();
    } catch (error) {
      if (token === sequence.current) setError(errorText(error));
    }
  };

  return { status, error, openPane };
}

function Permissions() {
  const { t } = useTranslation();
  const { status, error, openPane } = usePermissionStatus();
  const granted = (ok: boolean | undefined) => (
    <Chip selected={ok === true}>
      {ok ? t("settings.computerUseGranted") : t("settings.computerUseNotGranted")}
    </Chip>
  );

  return (
    <>
      {error && (
        <p role="alert" className="text-body-regular text-text-error-primary">
          {t("common.error")}: {error}
        </p>
      )}

      <div className="flex w-full flex-col gap-2">
        <SettingsSectionLabel>{t("settings.computerUsePermissions")}</SettingsSectionLabel>
        <SettingsCard>
          {status && !status.osPermissionsRequired ? (
            <SettingsRow
              label={t("settings.computerUseNoGrantNeeded")}
              description={t("settings.computerUseNoGrantNeededDesc")}
            />
          ) : (
            <>
              <SettingsRow
                label={t("settings.computerUseAccessibility")}
                description={t("settings.computerUseAccessibilityDesc")}
              >
                <div className="flex items-center gap-2">
                  {granted(status?.accessibility)}
                  {IS_MAC && (
                    <Button
                      variant="secondary"
                      size="small"
                      onClick={() => openPane("accessibility")}
                    >
                      {t("settings.computerUseOpenPane")}
                    </Button>
                  )}
                </div>
              </SettingsRow>
              <SettingsRow
                label={t("settings.computerUseScreenRecording")}
                description={t("settings.computerUseScreenRecordingDesc")}
              >
                <div className="flex items-center gap-2">
                  {granted(status?.screenRecording)}
                  {IS_MAC && (
                    <Button
                      variant="secondary"
                      size="small"
                      onClick={() => openPane("screenRecording")}
                    >
                      {t("settings.computerUseOpenPane")}
                    </Button>
                  )}
                </div>
              </SettingsRow>
            </>
          )}
        </SettingsCard>
      </div>
    </>
  );
}

function SupportedEngines() {
  const { t } = useTranslation();
  const engines = useChatStore((s) => s.engines);
  return (
    <div className="flex w-full flex-col gap-2">
      <SettingsSectionLabel>{t("settings.computerUseEngines")}</SettingsSectionLabel>
      <SettingsCard>
        {engines.map((engine) => (
          <SettingsRow
            key={engine.id}
            label={CLI_DISPLAY_NAMES[engine.id] ?? engine.id}
            labelAdornment={<EngineIcon engine={engine.id} size={14} />}
          >
            <Chip selected={engineSupportsComputerUse(engines, engine.id)}>
              {engineSupportsComputerUse(engines, engine.id)
                ? t("settings.computerUseEngineSupported")
                : t("settings.computerUseEngineUnsupported")}
            </Chip>
          </SettingsRow>
        ))}
      </SettingsCard>
      <p className="px-3 text-body-2-regular text-text-secondary">
        {t("settings.computerUseEnginesDesc")}
      </p>
    </div>
  );
}

/**
 * 设置 → 电脑操控: what the computer-use driver needs, how to grant it, and
 * which engines can receive it.
 *
 * There is deliberately no on/off switch here. A computer-use turn is opt-in
 * per send (`/ccgui-cua <task>` in the composer), never a global mode: the
 * driver pre-approves machine input, so it must not be reachable from an
 * ordinary message that the user did not mean as a machine command. This
 * page is the setup/status surface that command points at.
 *
 * The virtual pointer is not a setting either — the app draws it for the
 * whole run (src-tauri/src/cu_overlay.rs); the model has no tool that can
 * hide it. The copy says so, because "can I see what it is doing" is the
 * first question this page has to answer.
 */
export function ComputerUseSection() {
  const { t } = useTranslation();
  return (
    <div className="flex w-full flex-col gap-6">
      <Permissions />
      <div className="flex w-full flex-col gap-2">
        <SettingsSectionLabel>{t("settings.computerUseUsage")}</SettingsSectionLabel>
        <SettingsCard>
          <SettingsRow
            label={t("settings.computerUseTrigger")}
            description={t("settings.computerUseTriggerDesc")}
          />
          <SettingsRow
            label={t("settings.computerUseCursor")}
            description={t("settings.computerUseCursorDesc")}
          />
        </SettingsCard>
      </div>

      <SupportedEngines />
    </div>
  );
}
