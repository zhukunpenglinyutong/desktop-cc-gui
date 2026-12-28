import { useTranslation } from "react-i18next";
import { Select, SelectItem } from "@/components/base/select/select";
import { Switch } from "@/components/base/switch/switch";
import {
  SettingsCard,
  SettingsRow,
  SettingsSectionLabel,
} from "@/components/application/settings/settings-rows";
import type { AppSettings } from "@/lib/ipc";
import { notificationAnchor, visibleNotifications } from "./settings-catalog";
import { AppearanceCard, SELECT_TRIGGER } from "./GeneralAppearance";
import { useGeneralSettings, type GeneralSettings } from "./useGeneralSettings";
import { PromptHistoryManager, PromptHistoryToggleRow } from "./PromptHistorySettings";
import { FileTreeHideIgnoredRow } from "./FileTreeHideIgnoredRow";

export { LANGUAGE_STORAGE_KEY } from "./useGeneralSettings";

type Behavior = GeneralSettings["behavior"];

function BehaviorSwitch({
  field, anchor = field, selected, onChange, disabled,
}: {
  field: keyof AppSettings;
  anchor?: string;
  selected: boolean;
  disabled?: boolean;
  onChange: (value: boolean) => void;
}) {
  const { t } = useTranslation();
  const label = t(`settings.${field}`);
  return (
    <SettingsRow anchor={anchor} label={label} description={t(`settings.${field}Desc`)}>
      <Switch size="sm" aria-label={label} isSelected={selected} isDisabled={disabled} onChange={onChange} />
    </SettingsRow>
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
  onPromptSuggestionsChange,
  promptSuggestionsBusy,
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

        <BehaviorSwitch
          field="thinkingDefaultCollapsed"
          selected={settings.thinkingDefaultCollapsed ?? false}
          onChange={onThinkingDefaultCollapsedChange}
        />
        <BehaviorSwitch
          field="thinkingAutoCollapse"
          selected={settings.thinkingAutoCollapse ?? true}
          onChange={onThinkingAutoCollapseChange}
        />
        <BehaviorSwitch
          field="alwaysShowReplyDetails"
          selected={settings.alwaysShowReplyDetails === true}
          onChange={onAlwaysShowReplyDetailsChange}
        />
        {visibleNotifications.map(({ field }) => {
          if (field !== "notificationsEnabled" && !(settings.notificationsEnabled ?? true)) return null;
          return (
            <BehaviorSwitch
              key={field}
              field={field}
              anchor={notificationAnchor(field)}
              selected={settings[field] ?? (field !== "notificationSoundEnabled")}
              onChange={(enabled) => onNotificationPrefChange({ [field]: enabled })}
            />
          );
        })}
        <BehaviorSwitch
          field="promptSuggestions"
          selected={settings.promptSuggestions === true}
          disabled={promptSuggestionsBusy}
          onChange={(value) => void onPromptSuggestionsChange(value)}
        />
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
