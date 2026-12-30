import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { Key } from "react";
import Upload from "lucide-react/dist/esm/icons/upload";

import { Select, SelectItem } from "@/components/base/select/select";
import { Input } from "@/components/base/input/input";
import { Button } from "@/components/base/buttons/button";
import { Switch } from "@/components/base/switch/switch";
import {
  SettingsCard,
  SettingsRow,
  SettingsSectionLabel,
} from "@/components/application/settings/settings-rows";
import { ipc, type AppSettings } from "@/lib/ipc";
import { IS_WINDOWS, isWeb } from "@/lib/platform";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import { Collapsible } from "@/components/application/collapsible/collapsible";
import {
  normalizeFontSize,
  normalizeUiFontWeight,
  TYPOGRAPHY_DEFAULTS,
  type FontSizeField,
  type InterfaceTypographyPreferences,
  UI_FONT_WEIGHTS,
} from "./interface-typography";
import { CUSTOM_FONT_VALUE, isValidFontFamily, normalizeFontMode } from "./font";
import { changeZoom, onZoomChange, readZoomPct, ZOOM_MAX, ZOOM_MIN, ZOOM_STEP } from "@/lib/zoom";
import { applyChatColumnWidth, useChatColumnWidth } from "@/features/chat/chat-column";
import type { GeneralSettings } from "./useGeneralSettings";

/** Compact select trigger (h 32, radius/lg) per the Figma settings rows. */
export const SELECT_TRIGGER = "h-8 w-auto gap-1 rounded-lg px-2 py-1.5";
const THREAD_LIMIT_DEFAULT = 5;
/** Interface zoom presets: every step between the bounds so a percent set
 *  from the status bar or a shortcut always matches a select item. */
const ZOOM_PRESETS: number[] = [];
for (let v = ZOOM_MIN; v <= ZOOM_MAX; v += ZOOM_STEP) ZOOM_PRESETS.push(v);

type Appearance = GeneralSettings["appearance"];
type AppearanceProps = { settings: AppSettings; appearance: Appearance };

function WindowPreferences({ settings, appearance }: AppearanceProps) {
  const { t } = useTranslation();
  const { onThemeChange, onTitlebarChange, onLanguageChange, decorated } = appearance;
  return (
    <>
      <SettingsRow anchor="theme" label={t("settings.theme")}>
        <Select
          aria-label={t("settings.theme")}
          selectedKey={settings.theme}
          onSelectionChange={onThemeChange}
          triggerClassName={SELECT_TRIGGER}
        >
          <SelectItem id="system">{t("settings.themeSystem")}</SelectItem>
          <SelectItem id="light">{t("settings.themeLight")}</SelectItem>
          <SelectItem id="dark">{t("settings.themeDark")}</SelectItem>
        </Select>
      </SettingsRow>
      {IS_WINDOWS && !isWeb && (
        <SettingsRow
          anchor="titlebar"
          label={t("settings.titlebar")}
          description={t("settings.titlebarRestartHint")}
        >
          <div className="flex items-center gap-2">
            <Select
              aria-label={t("settings.titlebar")}
              selectedKey={settings.titlebar}
              onSelectionChange={onTitlebarChange}
              triggerClassName={SELECT_TRIGGER}
            >
              <SelectItem id="native">{t("settings.titlebarNative")}</SelectItem>
              <SelectItem id="mac">{t("settings.titlebarMac")}</SelectItem>
            </Select>
            <Button
              size="small"
              variant="ghost"
              disabled={
                decorated === null || (settings.titlebar === "native") === decorated
              }
              onClick={() => void ipc.restartApp()}
            >
              {t("settings.restartNow")}
            </Button>
          </div>
        </SettingsRow>
      )}
      <SettingsRow anchor="language" label={t("settings.language")}>
        <Select
          aria-label={t("settings.language")}
          selectedKey={settings.language}
          onSelectionChange={onLanguageChange}
          triggerClassName={SELECT_TRIGGER}
        >
          <SelectItem id="zh">{t("settings.langZh")}</SelectItem>
          <SelectItem id="en">{t("settings.langEn")}</SelectItem>
          <SelectItem id="ko">{t("settings.langKo")}</SelectItem>
        </Select>
      </SettingsRow>
      <ZoomRow />
    </>
  );
}

function ChatLayoutRows({ settings, appearance }: AppearanceProps) {
  const { t } = useTranslation();
  const { onWideLayoutChange } = appearance;
  // 对话栏宽度档位存在 localStorage（与界面缩放同一范式），不进 AppSettings：
  // 它只影响前端 CSS 变量，切换即时生效，不需要往返 Rust。
  const chatColumnWidth = useChatColumnWidth();
  return (
    <>
      <SettingsRow
        anchor="chatWideLayout"
        label={t("settings.chatWideLayout")}
        description={t("settings.chatWideLayoutDesc")}
      >
        <Switch
          size="sm"
          aria-label={t("settings.chatWideLayout")}
          isSelected={settings.chatWideLayout === true}
          onChange={onWideLayoutChange}
        />
      </SettingsRow>
      <SettingsRow
        anchor="chatColumnWidth"
        label={t("settings.chatColumnWidth")}
        description={t("settings.chatColumnWidthDesc")}
      >
        <Select
          aria-label={t("settings.chatColumnWidth")}
          selectedKey={String(chatColumnWidth)}
          onSelectionChange={(key) => applyChatColumnWidth(Number(key))}
          triggerClassName={SELECT_TRIGGER}
          isDisabled={settings.chatWideLayout === true}
        >
          <SelectItem id="750">{t("settings.chatColumnWidth750")}</SelectItem>
          <SelectItem id="960">{t("settings.chatColumnWidth960")}</SelectItem>
          <SelectItem id="1200">{t("settings.chatColumnWidth1200")}</SelectItem>
          <SelectItem id="0">{t("settings.chatColumnWidthFull")}</SelectItem>
        </Select>
      </SettingsRow>
    </>
  );
}

export function AppearanceCard({ settings, appearance }: AppearanceProps) {
  const { t } = useTranslation();
  const { fontBusy, typographyBusy, onFontModeChange, onFontFilePick, onTypographyChange } = appearance;
  const { limitText, onThreadLimitChange, onThreadLimitCommit, onThreadLimitKeyDown } = appearance;
  return (
    <div className="flex w-full flex-col gap-2">
      <SettingsSectionLabel>{t("settings.appearance")}</SettingsSectionLabel>
      <SettingsCard>
        <WindowPreferences settings={settings} appearance={appearance} />
        <ChatLayoutRows settings={settings} appearance={appearance} />
        <FontFamilyRow
          anchor="fontFamily"
          label={t("settings.fontFamily")}
          value={settings.fontFamily ?? ""}
          filePath={settings.fontFile ?? ""}
          busy={fontBusy !== null || typographyBusy}
          onModeChange={(mode) => onFontModeChange("fontFamily", mode)}
          onPickFile={() => onFontFilePick("fontFamily")}
        />
        <FontFamilyRow
          anchor="codeFontFamily"
          label={t("settings.codeFontFamily")}
          description={t("settings.codeFontFamilyDesc")}
          value={settings.codeFontFamily ?? ""}
          filePath={settings.codeFontFile ?? ""}
          busy={fontBusy !== null || typographyBusy}
          onModeChange={(mode) => onFontModeChange("codeFontFamily", mode)}
          onPickFile={() => onFontFilePick("codeFontFamily")}
        />
        <SettingsRow anchor="sidebarThreadLimit" label={t("settings.sidebarThreadLimit")}>
          <Input
            aria-label={t("settings.sidebarThreadLimit")}
            size="small"
            className="w-20"
            inputClassName="text-center"
            inputMode="numeric"
            value={
              limitText ??
              String(settings.sidebarThreadLimit ?? THREAD_LIMIT_DEFAULT)
            }
            onChange={onThreadLimitChange}
            onBlur={onThreadLimitCommit}
            onKeyDown={onThreadLimitKeyDown}
          />
        </SettingsRow>
      </SettingsCard>
      <TypographyCard
        settings={settings}
        busy={typographyBusy || fontBusy !== null}
        onChange={onTypographyChange}
      />
    </div>
  );
}

function TypographyCard({
  settings,
  busy,
  onChange,
}: {
  settings: AppSettings;
  busy: boolean;
  onChange: (patch: InterfaceTypographyPreferences) => Promise<void>;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <div className="mt-4">
      <div className="mb-2 flex items-center justify-between">
        <button
          type="button"
          data-setting-anchor="typographyAdvanced"
          aria-expanded={open}
          aria-controls="typography-advanced-panel"
          onClick={() => setOpen(!open)}
          className="flex cursor-pointer items-center gap-1 text-body-medium text-text-secondary"
        >
          {t("settings.typographyAdvanced")}
          <ChevronDown
            className={`size-4 transition-transform duration-150 ${open ? "rotate-180" : ""}`}
            aria-hidden
          />
        </button>
        <Button
          size="small"
          variant="ghost"
          disabled={busy}
          onClick={() => void onChange(TYPOGRAPHY_DEFAULTS)}
        >
          {t("settings.typographyReset")}
        </Button>
      </div>
      <Collapsible open={open} seconds={0.2}>
        <div id="typography-advanced-panel">
          <SettingsCard>
            {(["uiFontSize", "contentFontSize", "codeFontSize"] as const).map((field) => (
              <TypographySizeRow
                key={field}
                field={field}
                value={settings[field]}
                busy={busy}
                onChange={onChange}
              />
            ))}
            <SettingsRow
              anchor="uiFontWeight"
              label={t("settings.uiFontWeight")}
              description={t("settings.uiFontWeightDesc")}
            >
              <Select
                aria-label={t("settings.uiFontWeight")}
                selectedKey={normalizeUiFontWeight(settings.uiFontWeight)}
                isDisabled={busy}
                onSelectionChange={(key) => {
                  if (key != null) {
                    void onChange({ uiFontWeight: normalizeUiFontWeight(String(key)) });
                  }
                }}
                triggerClassName={SELECT_TRIGGER}
              >
                {UI_FONT_WEIGHTS.map((value) => (
                  <SelectItem key={value} id={value}>
                    {t(`settings.uiFontWeight_${value}`)}
                  </SelectItem>
                ))}
              </Select>
            </SettingsRow>
          </SettingsCard>
        </div>
      </Collapsible>
    </div>
  );
}

function TypographySizeRow({
  field,
  value,
  busy,
  onChange,
}: {
  field: FontSizeField;
  value: number;
  busy: boolean;
  onChange: (patch: InterfaceTypographyPreferences) => Promise<void>;
}) {
  const { t } = useTranslation();
  const size = normalizeFontSize(field, value);
  const [text, setText] = useState(String(size));
  useEffect(() => setText(String(size)), [size]);
  const commit = () => {
    const next = Number(text);
    if (!text.trim() || normalizeFontSize(field, next) !== next) {
      setText(String(size));
      return;
    }
    if (next !== size) void onChange({ [field]: next });
  };
  return (
    <SettingsRow
      anchor={field}
      label={t(`settings.${field}`)}
      description={t(`settings.${field}Desc`)}
    >
      <div className="flex shrink-0 items-center gap-2">
        <Input
          aria-label={t(`settings.${field}`)}
          type="number"
          size="small"
          className="w-20"
          value={text}
          isDisabled={busy}
          onChange={setText}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === "Enter") {
              event.preventDefault();
              (event.target as HTMLInputElement).blur();
            } else if (event.key === "Escape") {
              setText(String(size));
            }
          }}
        />
        <span className="text-body-regular text-text-secondary">px</span>
      </div>
    </SettingsRow>
  );
}

/** Interface zoom select; shares the status bar's stored percent via the
 *  zoom-change event, so ± buttons, shortcuts and this row never disagree. */
function ZoomRow() {
  const { t } = useTranslation();
  const [pct, setPct] = useState(readZoomPct);
  useEffect(() => onZoomChange(setPct), []);
  return (
    <SettingsRow
      anchor="uiZoom"
      label={t("settings.uiZoom")}
      description={t("settings.uiZoomDesc")}
    >
      <Select
        aria-label={t("settings.uiZoom")}
        selectedKey={String(pct)}
        onSelectionChange={(key) => {
          if (key != null) changeZoom(Number(key));
        }}
        triggerClassName={SELECT_TRIGGER}
      >
        {ZOOM_PRESETS.map((value) => (
          <SelectItem key={value} id={String(value)} textValue={`${value}%`}>
            {value}%
          </SelectItem>
        ))}
      </Select>
    </SettingsRow>
  );
}

interface FontFamilyProps {
  anchor: string;
  label: string;
  description?: string;
  value: string;
  filePath: string;
  busy: boolean;
  onModeChange: (value: string) => Promise<boolean>;
  onPickFile: () => Promise<boolean>;
}

/** Uploaded files and typed family lists are separate choices. Empty pending
 *  choices stay local until a file or valid family has been saved. */
function useFontDraft({ value, filePath, onModeChange }: FontFamilyProps) {
  const normalized = normalizeFontMode(value);
  const uploaded = normalized === CUSTOM_FONT_VALUE;
  const savedText = uploaded ? "" : normalized;
  const savedMode = uploaded ? "custom" : normalized ? "family" : "default";
  const [pendingMode, setPendingMode] = useState<"custom" | "family" | null>(null);
  const [text, setText] = useState(savedText);
  const [invalid, setInvalid] = useState(false);
  useEffect(() => {
    setText(savedText);
    setInvalid(false);
    setPendingMode(null);
  }, [savedText, uploaded]);
  const mode = pendingMode ?? savedMode;
  const commit = async () => {
    if (mode !== "family" || text.trim() === savedText) return;
    if (text.trim() === CUSTOM_FONT_VALUE || text.trim() === "system" || !isValidFontFamily(text)) {
      setInvalid(true);
      return;
    }
    const saved = await onModeChange(text.trim());
    if (!saved) setText(savedText);
    else setPendingMode(null);
  };

  const selectMode = (key: Key | null) => {
    if (key == null) return;
    setInvalid(false);
    if (key === "family") {
      setPendingMode("family");
    } else if (key === "custom") {
      setPendingMode("custom");
      if (filePath && !uploaded) {
        void onModeChange(CUSTOM_FONT_VALUE).then((saved) => {
          // 保存失败时回退到实际生效的选项，与 default 分支行为一致。
          if (!saved) setPendingMode(null);
        });
      }
    } else {
      setPendingMode(null);
      setText("");
      void onModeChange("");
    }
  };

  const edit = (next: string) => {
    setText(next);
    setInvalid(false);
  };

  return { mode, uploaded, text, savedText, invalid, edit, selectMode, commit };
}

function FontFamilyRow(props: FontFamilyProps) {
  const { t } = useTranslation();
  const { anchor, label, description, busy, filePath, onPickFile } = props;
  const { mode, uploaded, text, savedText, invalid, edit, selectMode, commit } = useFontDraft(props);
  return (
    <SettingsRow anchor={anchor} label={label} description={description}>
      <div className="flex w-72 max-w-[60%] shrink-0 flex-col items-end">
        <Select
          aria-label={label}
          selectedKey={mode}
          isDisabled={busy}
          onSelectionChange={selectMode}
          triggerClassName={SELECT_TRIGGER}
        >
          <SelectItem id="default">{t("settings.fontDefault")}</SelectItem>
          {(!isWeb || uploaded) && (
            <SelectItem id="custom" isDisabled={isWeb}>
              {t("settings.fontCustom")}
            </SelectItem>
          )}
          <SelectItem id="family">{t("settings.fontCustomFamily")}</SelectItem>
        </Select>
        <Collapsible open={mode === "family"} seconds={0.2} className="w-full">
          <div className="pt-2">
            <Input
              aria-label={`${label} font-family`}
              size="small"
              value={text}
              placeholder={t("settings.fontFamilyPlaceholder")}
              hint={invalid ? t("settings.fontFamilyInvalid") : undefined}
              isInvalid={invalid}
              isDisabled={busy || mode !== "family"}
              onChange={edit}
              onBlur={() => void commit()}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  (event.target as HTMLInputElement).blur();
                } else if (event.key === "Escape") {
                  edit(savedText);
                }
              }}
            />
          </div>
        </Collapsible>
        {!isWeb && (
          <Collapsible open={mode === "custom"} seconds={0.2} className="max-w-full">
            <div className="pt-2">
              <Button
                size="small"
                variant="secondary"
                leadingIcon={Upload}
                disabled={busy || mode !== "custom"}
                onClick={() => void onPickFile()}
              >
                <span className="block max-w-56 truncate" title={filePath || undefined}>
                  {filePath ? fileName(filePath) : t("settings.fontChooseFile")}
                </span>
              </Button>
            </div>
          </Collapsible>
        )}
      </div>
    </SettingsRow>
  );
}

/** Last path segment for the picker button label (both separators). */
function fileName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}
