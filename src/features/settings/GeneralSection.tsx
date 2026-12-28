import { useTranslation } from "react-i18next";
import { Select, SelectItem } from "@/components/base/select/select";
import { Switch } from "@/components/base/switch/switch";
import {
  SettingsCard,
  SettingsRow,
  SettingsSectionLabel,
} from "@/components/application/settings/settings-rows";
import type { AppSettings } from "@/lib/ipc";
import { IS_WINDOWS, isWeb } from "@/lib/platform";
import { AppearanceCard, SELECT_TRIGGER } from "./GeneralAppearance";
import { useGeneralSettings, type GeneralSettings } from "./useGeneralSettings";
import { PromptHistoryManager, PromptHistoryToggleRow } from "./PromptHistorySettings";
import { FileTreeHideIgnoredRow } from "./FileTreeHideIgnoredRow";

export { LANGUAGE_STORAGE_KEY } from "./useGeneralSettings";

const NOTIFICATION_EVENTS = [
  "notifyOnCompletion",
  "notifyOnQuestion",
  "notifyOnInterrupted",
  "notifyOnError",
  "notifyWhenUnfocusedOnly",
] as const;

type Behavior = GeneralSettings["behavior"];

function NotificationRows({
  settings,
  onNotificationPrefChange,
}: {
  settings: AppSettings;
  onNotificationPrefChange: Behavior["onNotificationPrefChange"];
}) {
  const { t } = useTranslation();
  return (
    <>
      <SettingsRow
        anchor="notifications"
        label={t("settings.notificationsEnabled")}
        description={t("settings.notificationsEnabledDesc")}
      >
        <Switch
          size="sm"
          aria-label={t("settings.notificationsEnabled")}
          isSelected={settings.notificationsEnabled ?? true}
          onChange={(enabled) => onNotificationPrefChange({ notificationsEnabled: enabled })}
        />
      </SettingsRow>
      {(settings.notificationsEnabled ?? true) && (
        <>
          {IS_WINDOWS && !isWeb && (
            <SettingsRow
              anchor="notificationSoundEnabled"
              label={t("settings.notificationSoundEnabled")}
              description={t("settings.notificationSoundEnabledDesc")}
            >
              <Switch
                size="sm"
                aria-label={t("settings.notificationSoundEnabled")}
                isSelected={settings.notificationSoundEnabled ?? false}
                onChange={(enabled) => onNotificationPrefChange({ notificationSoundEnabled: enabled })}
              />
            </SettingsRow>
          )}
          {NOTIFICATION_EVENTS.map((field) => (
            <SettingsRow
              key={field}
              anchor={field}
              label={t(`settings.${field}`)}
              description={t(`settings.${field}Desc`)}
            >
              <Switch
                size="sm"
                aria-label={t(`settings.${field}`)}
                isSelected={settings[field] ?? true}
                onChange={(enabled) => onNotificationPrefChange({ [field]: enabled })}
              />
            </SettingsRow>
          ))}
        </>
      )}
    </>
  );
}

/** Behavior card: composer send shortcut, thinking auto-collapse, prompt
 *  history, hiding Git-ignored files in the file tree. */
function BehaviorCard({
  settings,
  onSendShortcutChange,
  onThinkingAutoCollapseChange,
  onThinkingDefaultCollapsedChange,
  onAlwaysShowReplyDetailsChange,
  onNotificationPrefChange,
}: { settings: AppSettings } & Behavior) {
  const { t } = useTranslation();
  return (
    <div className="flex w-full flex-col gap-2">
      <SettingsSectionLabel>{t("settings.behavior")}</SettingsSectionLabel>
      <SettingsCard>
        <SettingsRow anchor="sendShortcut" label={t("settings.sendShortcut")}>
          <Select
            aria-label={t("settings.sendShortcut")}
            selectedKey={settings.composerSendShortcut ?? "enter"}
            onSelectionChange={onSendShortcutChange}
            triggerClassName={SELECT_TRIGGER}
          >
            <SelectItem id="enter">{t("settings.sendShortcutEnter")}</SelectItem>
            {/* macOS sends with ⌘+Enter, other platforms Ctrl+Enter
                (composer-editable reads metaKey || ctrlKey). */}
            <SelectItem id="cmdEnter">
              {t(navigator.platform.includes("Mac")
                ? "settings.sendShortcutCmdEnter"
                : "settings.sendShortcutCmdEnterCtrl")}
            </SelectItem>
          </Select>
        </SettingsRow>

        <SettingsRow
          anchor="thinkingDefaultCollapsed"
          label={t("settings.thinkingDefaultCollapsed")}
          description={t("settings.thinkingDefaultCollapsedDesc")}
        >
          <Switch
            size="sm"
            aria-label={t("settings.thinkingDefaultCollapsed")}
            isSelected={settings.thinkingDefaultCollapsed ?? false}
            onChange={onThinkingDefaultCollapsedChange}
          />
        </SettingsRow>

        <SettingsRow
          anchor="thinkingAutoCollapse"
          label={t("settings.thinkingAutoCollapse")}
          description={t("settings.thinkingAutoCollapseDesc")}
        >
          <Switch
            size="sm"
            aria-label={t("settings.thinkingAutoCollapse")}
            isSelected={settings.thinkingAutoCollapse ?? true}
            onChange={onThinkingAutoCollapseChange}
          />
        </SettingsRow>
        <SettingsRow
          anchor="alwaysShowReplyDetails"
          label={t("settings.alwaysShowReplyDetails")}
          description={t("settings.alwaysShowReplyDetailsDesc")}
        >
          <Switch
            size="sm"
            aria-label={t("settings.alwaysShowReplyDetails")}
            isSelected={settings.alwaysShowReplyDetails === true}
            onChange={onAlwaysShowReplyDetailsChange}
          />
        </SettingsRow>
        <NotificationRows settings={settings} onNotificationPrefChange={onNotificationPrefChange} />
        <PromptHistoryToggleRow />
        <FileTreeHideIgnoredRow />
      </SettingsCard>
    </div>
  );
}

/** General page: appearance (theme/language/thread limit) + behavior
 *  (composer send shortcut). */
export function GeneralSection() {
  const { t } = useTranslation();
  const { settings, error, appearance, behavior } = useGeneralSettings();
  return (
    <div className="flex w-full flex-col gap-6">
      {error && (
        <p role="alert" className="text-body-regular text-text-error-primary">
          {t("common.error")}: {error}
        </p>
      )}
      {!settings && !error && (
        <p className="text-body-regular text-text-tertiary">{t("common.loading")}</p>
      )}
      {settings && <AppearanceCard settings={settings} appearance={appearance} />}
      {settings && <BehaviorCard settings={settings} {...behavior} />}
      {settings && <PromptHistoryManager />}
    </div>
  );
}
