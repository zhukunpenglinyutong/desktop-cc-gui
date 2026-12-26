import { setPromptSuggestionsEnabled } from "@/features/chat/prompt-suggestions";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { Key, KeyboardEvent } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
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
import { APP_SETTINGS_CHANGED_EVENT } from "@/lib/settings-events";
import { IS_WINDOWS, isWeb, pickFile } from "@/lib/platform";
import { applyTheme } from "./theme";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import { Collapsible } from "@/components/application/collapsible/collapsible";
import {
  applyInterfaceTypography,
  normalizeFontSize,
  normalizeUiFontWeight,
  TYPOGRAPHY_DEFAULTS,
  type FontSizeField,
  type InterfaceTypographyPreferences,
  UI_FONT_WEIGHTS,
} from "./interface-typography";
import {
  applyFontPreferences,
  CUSTOM_FONT_VALUE,
  ensureCustomFontLoaded,
  fontErrorMessage,
  fontRole,
  isValidFontFamily,
  normalizeFontMode,
  type FontField,
  type FontPreferences,
} from "./font";
import { changeZoom, onZoomChange, readZoomPct, ZOOM_MAX, ZOOM_MIN, ZOOM_STEP } from "@/lib/zoom";
import { PromptHistoryManager, PromptHistoryToggleRow } from "./PromptHistorySettings";
import { FileTreeHideIgnoredRow } from "./FileTreeHideIgnoredRow";
import { useChatStore } from "@/features/chat/store";
import { applyChatColumnWidth, useChatColumnWidth } from "@/features/chat/chat-column";
import {
  ensureNotificationPermission,
  updateCachedNotificationPreferences,
} from "@/lib/notifications";

export const LANGUAGE_STORAGE_KEY = "ccgui-next.language";

/** Compact select trigger (h 32, radius/lg) per the Figma settings rows. */
const SELECT_TRIGGER = "h-8 w-auto gap-1 rounded-lg px-2 py-1.5";
/** Sidebar thread limit bounds (integers only). */
const THREAD_LIMIT_MIN = 1;
const THREAD_LIMIT_MAX = 30;
const THREAD_LIMIT_DEFAULT = 5;
/** Interface zoom presets: every step between the bounds so a percent set
 *  from the status bar or a shortcut always matches a select item. */
const ZOOM_PRESETS: number[] = [];
for (let v = ZOOM_MIN; v <= ZOOM_MAX; v += ZOOM_STEP) ZOOM_PRESETS.push(v);

/** Extensions offered by the font file dialog; the backend additionally
 *  checks the first bytes, so a renamed file still fails with a clear error. */
const FONT_FILE_EXTENSIONS = ["ttf", "otf", "ttc", "woff", "woff2"];

/** AppSettings → the four font fields applyFontPreferences persists. */
function fontPreferencesOf(settings: AppSettings): FontPreferences {
  return {
    fontFamily: settings.fontFamily,
    uiFontSize: settings.uiFontSize,
    contentFontSize: settings.contentFontSize,
    codeFontSize: settings.codeFontSize,
    uiFontWeight: settings.uiFontWeight,
    codeFontFamily: settings.codeFontFamily,
    fontFile: settings.fontFile,
    codeFontFile: settings.codeFontFile,
  };
}

// The backend replaces a complete snapshot. Serialize the read AND the write,
// including across a close/reopen of General while a save is outstanding.
let generalWrites = Promise.resolve(true);
let replyDetailsRevision = 0;

/** App-settings state + persistence for the General page. Kept JSX-free so
 *  the component below only composes the cards. */
function useGeneralSettingsState() {
  const { t, i18n } = useTranslation();
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [promptSuggestionsBusy, setPromptSuggestionsBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Raw digits while editing the thread limit; null = show the saved value.
  const [limitText, setLimitText] = useState<string | null>(null);
  // 正在读取/注册上传字体的行；null = 空闲，用于禁用再次点选。
  const [typographyBusy, setTypographyBusy] = useState(false);
  const [fontBusy, setFontBusy] = useState<FontField | null>(null);
  // 窗口当前是否有系统装饰（isDecorated）；null = 还没读回来。
  const [decorated, setDecorated] = useState<boolean | null>(null);
  // Reconnect/settings notifications can overlap. Only the newest read may
  // touch the switch and the chat suggestion cache.
  const settingsReadRef = useRef(0);

  useEffect(() => {
    const initial = ++settingsReadRef.current;
    generalWrites
      .then(() => ipc.getAppSettings())
      .then((s) => {
        if (initial !== settingsReadRef.current) return;
        setSettings(s);
        applyTheme(s.theme);
        setPromptSuggestionsEnabled(s.promptSuggestions === true);
      })
      .catch((e) => {
        if (initial === settingsReadRef.current) setError(String(e));
      });

    // IPC invalidates before dispatch. A refresh can finish before the page
    // has its first snapshot. Once mounted, preserve unrelated local edits.
    const onSettingsChanged = () => {
      const read = ++settingsReadRef.current;
      void ipc
        .getAppSettings()
        .then((latest) => {
          if (read !== settingsReadRef.current) return;
          setSettings((current) =>
            current ? { ...current, promptSuggestions: latest.promptSuggestions } : latest,
          );
          setPromptSuggestionsEnabled(latest.promptSuggestions === true);
        })
        .catch((e) => {
          if (read === settingsReadRef.current) setError(String(e));
        });
    };
    window.addEventListener(APP_SETTINGS_CHANGED_EVENT, onSettingsChanged);
    return () => {
      ++settingsReadRef.current;
      window.removeEventListener(APP_SETTINGS_CHANGED_EVENT, onSettingsChanged);
    };
  }, []);

  // The controls are optimistic. A completed write must not replace newer
  // screen values with the older snapshot it sent.
  const save = (patch: Partial<AppSettings>) => {
    const revision = patch.alwaysShowReplyDetails == null ? null : ++replyDetailsRevision;
    const thinkingRevision = patch.thinkingDefaultCollapsed == null ? null : useChatStore.getState().thinkingDefaultRevision;
    const autoRevision = patch.thinkingAutoCollapse == null ? null : useChatStore.getState().thinkingAutoRevision;
    generalWrites = generalWrites.then(async () => {
      let latest = settings;
      try {
        latest = await ipc.getAppSettings();
        await ipc.updateAppSettings({ ...latest, ...patch });
        setError(null);
        return true;
      } catch (e) {
        setError(String(e));
        if (revision != null || thinkingRevision != null || autoRevision != null) {
          // Native validation can report a warning after committing the
          // sanitized settings. Re-read before rolling back the chat view.
          try {
            latest = await ipc.refreshAppSettings();
          } catch (readError) {
            setError([String(e), String(readError)].join("\n"));
          }
          if (revision === replyDetailsRevision) {
            const value = latest?.alwaysShowReplyDetails === true;
            setSettings((current) => current && { ...current, alwaysShowReplyDetails: value });
            useChatStore.getState().setAlwaysShowReplyDetails(value);
          }
          if (thinkingRevision === useChatStore.getState().thinkingDefaultRevision) {
            const value = latest?.thinkingDefaultCollapsed === true;
            setSettings((current) => current && { ...current, thinkingDefaultCollapsed: value });
            useChatStore.getState().setThinkingDefaultCollapsed(value);
          }
          if (autoRevision === useChatStore.getState().thinkingAutoRevision) {
            const value = latest?.thinkingAutoCollapse ?? true;
            setSettings((current) => current && { ...current, thinkingAutoCollapse: value });
            useChatStore.getState().setThinkingAutoCollapse(value);
          }
        }
        return false;
      }
    });
    return generalWrites;
  };

  const onThemeChange = (key: Key | null) => {
    if (!settings || key == null) return;
    const theme = String(key);
    setSettings({ ...settings, theme });
    applyTheme(theme);
    void save({ theme });
  };

  // 「窗口现在有没有系统装饰」= 当前实际生效的标题栏样式，用来判断设置是否
  // 需要重启才生效（restart 按钮的可用态）。仅 Windows 桌面环境需要。
  useEffect(() => {
    if (!IS_WINDOWS || isWeb) return;
    let alive = true;
    try {
      getCurrentWindow()
        .isDecorated()
        .then((value) => {
          if (alive) setDecorated(value);
        })
        .catch(() => {});
    } catch {
      // 在浏览器/非 Tauri 环境下静默跳过
    }
    return () => {
      alive = false;
    };
  }, []);

  const onTitlebarChange = (key: Key | null) => {
    if (!settings || key == null) return;
    const titlebar = String(key);
    setSettings({ ...settings, titlebar });
    void save({ titlebar });
  };

  const onLanguageChange = (key: Key | null) => {
    if (!settings || key == null) return;
    const language = String(key);
    setSettings({ ...settings, language });
    void i18n.changeLanguage(language);
    localStorage.setItem(LANGUAGE_STORAGE_KEY, language);
    void save({ language });
  };
  const commitThreadLimit = (n: number) => {
    if (!settings || n === settings.sidebarThreadLimit) return;
    setSettings({ ...settings, sidebarThreadLimit: n });
    useChatStore.getState().setThreadLimit(n);
    void save({ sidebarThreadLimit: n });
  };
  // Typing only edits the raw text; committing per keystroke would fire a
  // settings write per digit. Commit on blur or Enter instead.
  const onThreadLimitChange = (v: string) => {
    if (!settings) return;
    setLimitText(v.replace(/\D/g, ""));
  };
  const commitThreadLimitText = () => {
    if (settings && limitText) {
      const n = Number(limitText);
      commitThreadLimit(Math.min(THREAD_LIMIT_MAX, Math.max(THREAD_LIMIT_MIN, n)));
    }
    setLimitText(null);
  };
  const onThreadLimitKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Enter") {
      e.preventDefault();
      commitThreadLimitText();
      (e.target as HTMLElement).blur();
    }
  };

  const onSendShortcutChange = (key: Key | null) => {
    if (!settings || key == null) return;
    const composerSendShortcut = String(key);
    setSettings({ ...settings, composerSendShortcut });
    useChatStore.getState().setSendShortcut(composerSendShortcut);
    void save({ composerSendShortcut });
  };
  const onThinkingAutoCollapseChange = (autoCollapse: boolean) => {
    if (!settings) return;
    setSettings({ ...settings, thinkingAutoCollapse: autoCollapse });
    useChatStore.getState().setThinkingAutoCollapse(autoCollapse);
    void save({ thinkingAutoCollapse: autoCollapse });
  };
  const onThinkingDefaultCollapsedChange = (collapsed: boolean) => {
    if (!settings) return;
    setSettings({ ...settings, thinkingDefaultCollapsed: collapsed });
    useChatStore.getState().setThinkingDefaultCollapsed(collapsed);
    void save({ thinkingDefaultCollapsed: collapsed });
  };
  const onAlwaysShowReplyDetailsChange = (alwaysShow: boolean) => {
    if (!settings) return;
    setSettings({ ...settings, alwaysShowReplyDetails: alwaysShow });
    useChatStore.getState().setAlwaysShowReplyDetails(alwaysShow);
    void save({ alwaysShowReplyDetails: alwaysShow });
  };
  const onWideLayoutChange = (wide: boolean) => {
    if (!settings) return;
    setSettings({ ...settings, chatWideLayout: wide });
    useChatStore.getState().setWideLayout(wide);
    void save({ chatWideLayout: wide });
  };
  const onPromptSuggestionsChange = async (value: boolean) => {
    if (!settings || promptSuggestionsBusy) return;
    const previous = settings.promptSuggestions;
    const write = ++settingsReadRef.current;
    setPromptSuggestionsBusy(true);
    setSettings({ ...settings, promptSuggestions: value });
    try {
      await ipc.setPromptSuggestions(value);
      if (write === settingsReadRef.current) setPromptSuggestionsEnabled(value);
      setError(null);
    } catch (e) {
      setError(String(e));
      // 命令可能在写盘成功后才因其它设置校验返回警告；按磁盘实际值同步，
      // 既不让界面停在假状态，也不吞掉原始错误。
      const read = ++settingsReadRef.current;
      try {
        const actual = await ipc.refreshAppSettings();
        if (read !== settingsReadRef.current) return;
        setPromptSuggestionsEnabled(actual.promptSuggestions === true);
        setSettings((current) => current && { ...current, promptSuggestions: actual.promptSuggestions });
      } catch (readError) {
        if (read !== settingsReadRef.current) return;
        setSettings((current) => current ? { ...current, promptSuggestions: previous } : current);
        setPromptSuggestionsEnabled(previous === true);
        setError([String(e), String(readError)].join("\n"));
      }
    } finally {
      setPromptSuggestionsBusy(false);
    }
  };
  const onNotificationPrefChange = (patch: Partial<AppSettings>) => {
    if (!settings) return;
    setSettings({ ...settings, ...patch });
    updateCachedNotificationPreferences(patch);
    if (patch.notificationsEnabled) {
      void ensureNotificationPermission();
    }
    void save(patch);
  };
  /** Font-family changes share one save path; a failed save restores the
   *  applied font and cache instead of leaving a temporary choice active. */
  const onFontModeChange = async (field: FontField, value: string): Promise<boolean> => {
    if (!settings || fontBusy || typographyBusy) return false;
    const normalized = normalizeFontMode(value);
    const next = { ...settings, [field]: normalized };
    setFontBusy(field);
    try {
      const path = next[field === "fontFamily" ? "fontFile" : "codeFontFile"];
      if (normalized === CUSTOM_FONT_VALUE && path) {
        // Explicitly returning to file mode retries a failed startup load.
        await ensureCustomFontLoaded(fontRole(field), path, { force: true });
      }
      setSettings((current) => current && { ...current, [field]: normalized });
      applyFontPreferences(fontPreferencesOf(next));
      const saved = await save({ [field]: normalized });
      if (!saved) {
        setSettings((current) => current && { ...current, [field]: settings[field] });
        applyFontPreferences(fontPreferencesOf(settings));
      }
      return saved;
    } catch (e) {
      setError(fontErrorMessage(e, t));
      return false;
    } finally {
      setFontBusy(null);
    }
  };

  const onTypographyChange = async (patch: InterfaceTypographyPreferences) => {
    if (!settings || typographyBusy || fontBusy) return;
    const next = { ...settings, ...patch };
    setTypographyBusy(true);
    setSettings(next);
    applyInterfaceTypography(next);
    const saved = await save(patch);
    if (!saved) {
      setSettings((current) => current && { ...current, ...fontPreferencesOf(settings) });
      applyInterfaceTypography(settings);
    }
    setTypographyBusy(false);
  };

  /** 上传字体：加载、保存成功后才替换设置；取消或失败保留原选择。 */
  const onFontFilePick = async (field: FontField): Promise<boolean> => {
    if (!settings || fontBusy || typographyBusy) return false;
    setFontBusy(field);
    try {
      const path = await pickFile(t("settings.fontPickTitle"), [
        { name: t("settings.fontFileFilter"), extensions: FONT_FILE_EXTENSIONS },
      ]);
      if (!path) return false;
      await ensureCustomFontLoaded(fontRole(field), path, { force: true });
      const fileField = field === "fontFamily" ? "fontFile" : "codeFontFile";
      const next = { ...settings, [field]: CUSTOM_FONT_VALUE, [fileField]: path };
      const saved = await save({ [field]: CUSTOM_FONT_VALUE, [fileField]: path });
      if (!saved) {
        if (settings[field] === CUSTOM_FONT_VALUE && settings[fileField]) {
          await ensureCustomFontLoaded(fontRole(field), settings[fileField], { force: true });
        }
        return false;
      }
      setSettings((current) => current && { ...current, [field]: CUSTOM_FONT_VALUE, [fileField]: path });
      applyFontPreferences(fontPreferencesOf(next));
      return true;
    } catch (e) {
      setError(fontErrorMessage(e, t));
      return false;
    } finally {
      setFontBusy(null);
    }
  };
  return {
    settings,
    error,
    limitText,
    decorated,
    fontBusy,
    onThemeChange,
    onTitlebarChange,
    onLanguageChange,
    onThreadLimitChange,
    commitThreadLimitText,
    onThreadLimitKeyDown,
    onSendShortcutChange,
    onThinkingAutoCollapseChange,
    onThinkingDefaultCollapsedChange,
    onAlwaysShowReplyDetailsChange,
    typographyBusy,
    onTypographyChange,
    onWideLayoutChange,
    onFontModeChange,
    onFontFilePick,
    onNotificationPrefChange,
    onPromptSuggestionsChange,
    promptSuggestionsBusy,
  };
}

/** Appearance card: theme, Windows titlebar + restart, language, thread limit. */
function AppearanceCard({
  settings,
  limitText,
  decorated,
  fontBusy,
  onThemeChange,
  onTitlebarChange,
  onLanguageChange,
  typographyBusy,
  onTypographyChange,
  onFontModeChange,
  onFontFilePick,
  onThreadLimitChange,
  onThreadLimitCommit,
  onThreadLimitKeyDown,
  onWideLayoutChange,
}: {
  settings: AppSettings;
  limitText: string | null;
  decorated: boolean | null;
  fontBusy: FontField | null;
  onThemeChange: (key: Key | null) => void;
  onTitlebarChange: (key: Key | null) => void;
  onLanguageChange: (key: Key | null) => void;
  typographyBusy: boolean;
  onTypographyChange: (patch: InterfaceTypographyPreferences) => Promise<void>;
  onFontModeChange: (field: FontField, value: string) => Promise<boolean>;
  onFontFilePick: (field: FontField) => Promise<boolean>;
  onThreadLimitChange: (value: string) => void;
  onThreadLimitCommit: () => void;
  onThreadLimitKeyDown: (event: KeyboardEvent) => void;
  onWideLayoutChange: (wide: boolean) => void;
}) {
  const { t } = useTranslation();
  // 对话栏宽度档位存在 localStorage（与界面缩放同一范式），不进 AppSettings：
  // 它只影响前端 CSS 变量，切换即时生效，不需要往返 Rust。
  const chatColumnWidth = useChatColumnWidth();
  const onChatColumnWidthChange = (next: number) => {
    applyChatColumnWidth(next);
  };
  return (
    <div className="flex w-full flex-col gap-2">
      <SettingsSectionLabel>{t("settings.appearance")}</SettingsSectionLabel>
      <SettingsCard>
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
            onSelectionChange={(key) => onChatColumnWidthChange(Number(key))}
            triggerClassName={SELECT_TRIGGER}
            isDisabled={settings.chatWideLayout === true}
          >
            <SelectItem id="750">{t("settings.chatColumnWidth750")}</SelectItem>
            <SelectItem id="960">{t("settings.chatColumnWidth960")}</SelectItem>
            <SelectItem id="1200">{t("settings.chatColumnWidth1200")}</SelectItem>
            <SelectItem id="0">{t("settings.chatColumnWidthFull")}</SelectItem>
          </Select>
        </SettingsRow>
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

/** Uploaded files and typed family lists are separate choices. Empty pending
 *  choices stay local until a file or valid family has been saved. */
function FontFamilyRow({
  anchor,
  label,
  description,
  value,
  filePath,
  busy,
  onModeChange,
  onPickFile,
}: {
  anchor: string;
  label: string;
  description?: string;
  value: string;
  filePath: string;
  busy: boolean;
  onModeChange: (value: string) => Promise<boolean>;
  onPickFile: () => Promise<boolean>;
}) {
  const { t } = useTranslation();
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

  return (
    <SettingsRow anchor={anchor} label={label} description={description}>
      <div className="flex w-72 max-w-[60%] shrink-0 flex-col items-end">
        <Select
          aria-label={label}
          selectedKey={mode}
          isDisabled={busy}
          onSelectionChange={(key) => {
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
          }}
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
              onChange={(next) => {
                setText(next);
                setInvalid(false);
              }}
              onBlur={() => void commit()}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  (event.target as HTMLInputElement).blur();
                } else if (event.key === "Escape") {
                  setText(savedText);
                  setInvalid(false);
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
}: {
  settings: AppSettings;
  onSendShortcutChange: (key: Key | null) => void;
  onThinkingAutoCollapseChange: (autoCollapse: boolean) => void;
  onThinkingDefaultCollapsedChange: (collapsed: boolean) => void;
  onAlwaysShowReplyDetailsChange: (alwaysShow: boolean) => void;
  onNotificationPrefChange: (patch: Partial<AppSettings>) => void;
  onPromptSuggestionsChange: (value: boolean) => Promise<void>;
  promptSuggestionsBusy: boolean;
}) {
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
            <SettingsRow
              anchor="notifyOnCompletion"
              label={t("settings.notifyOnCompletion")}
              description={t("settings.notifyOnCompletionDesc")}
            >
              <Switch
                size="sm"
                aria-label={t("settings.notifyOnCompletion")}
                isSelected={settings.notifyOnCompletion ?? true}
                onChange={(onCompletion) => onNotificationPrefChange({ notifyOnCompletion: onCompletion })}
              />
            </SettingsRow>
            <SettingsRow
              anchor="notifyOnQuestion"
              label={t("settings.notifyOnQuestion")}
              description={t("settings.notifyOnQuestionDesc")}
            >
              <Switch
                size="sm"
                aria-label={t("settings.notifyOnQuestion")}
                isSelected={settings.notifyOnQuestion ?? true}
                onChange={(onQuestion) => onNotificationPrefChange({ notifyOnQuestion: onQuestion })}
              />
            </SettingsRow>
            <SettingsRow
              anchor="notifyOnInterrupted"
              label={t("settings.notifyOnInterrupted")}
              description={t("settings.notifyOnInterruptedDesc")}
            >
              <Switch
                size="sm"
                aria-label={t("settings.notifyOnInterrupted")}
                isSelected={settings.notifyOnInterrupted ?? true}
                onChange={(onInterrupted) => onNotificationPrefChange({ notifyOnInterrupted: onInterrupted })}
              />
            </SettingsRow>
            <SettingsRow
              anchor="notifyOnError"
              label={t("settings.notifyOnError")}
              description={t("settings.notifyOnErrorDesc")}
            >
              <Switch
                size="sm"
                aria-label={t("settings.notifyOnError")}
                isSelected={settings.notifyOnError ?? true}
                onChange={(onError) => onNotificationPrefChange({ notifyOnError: onError })}
              />
            </SettingsRow>
            <SettingsRow
              anchor="notifyWhenUnfocusedOnly"
              label={t("settings.notifyWhenUnfocusedOnly")}
              description={t("settings.notifyWhenUnfocusedOnlyDesc")}
            >
              <Switch
                size="sm"
                aria-label={t("settings.notifyWhenUnfocusedOnly")}
                isSelected={settings.notifyWhenUnfocusedOnly ?? true}
                onChange={(unfocusedOnly) => onNotificationPrefChange({ notifyWhenUnfocusedOnly: unfocusedOnly })}
              />
            </SettingsRow>
          </>
        )}
        <SettingsRow anchor="promptSuggestions" label={t("settings.promptSuggestions")} description={t("settings.promptSuggestionsDesc")}>
          <Switch size="sm" aria-label={t("settings.promptSuggestions")} isSelected={settings.promptSuggestions === true}
            isDisabled={promptSuggestionsBusy} onChange={(value) => void onPromptSuggestionsChange(value)} />
        </SettingsRow>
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
  const {
    settings,
    error,
    limitText,
    decorated,
    onThemeChange,
    onTitlebarChange,
    onLanguageChange,
    onThreadLimitChange,
    commitThreadLimitText,
    onThreadLimitKeyDown,
    onSendShortcutChange,
    onThinkingAutoCollapseChange,
    onThinkingDefaultCollapsedChange,
    onAlwaysShowReplyDetailsChange,
    onWideLayoutChange,
    fontBusy,
    typographyBusy,
    onTypographyChange,
    onFontModeChange,
    onFontFilePick,
    onNotificationPrefChange,
    onPromptSuggestionsChange,
    promptSuggestionsBusy,
  } = useGeneralSettingsState();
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
      {settings && (
        <AppearanceCard
          settings={settings}
          limitText={limitText}
          decorated={decorated}
          fontBusy={fontBusy}
          onThemeChange={onThemeChange}
          onTitlebarChange={onTitlebarChange}
          onLanguageChange={onLanguageChange}
          typographyBusy={typographyBusy}
          onTypographyChange={onTypographyChange}
          onFontModeChange={onFontModeChange}
          onFontFilePick={onFontFilePick}
          onThreadLimitChange={onThreadLimitChange}
          onThreadLimitCommit={commitThreadLimitText}
          onThreadLimitKeyDown={onThreadLimitKeyDown}
          onWideLayoutChange={onWideLayoutChange}
        />
      )}
      {settings && (
        <BehaviorCard
          settings={settings}
          onSendShortcutChange={onSendShortcutChange}
          onThinkingAutoCollapseChange={onThinkingAutoCollapseChange}
          onThinkingDefaultCollapsedChange={onThinkingDefaultCollapsedChange}
          onAlwaysShowReplyDetailsChange={onAlwaysShowReplyDetailsChange}
          onNotificationPrefChange={onNotificationPrefChange}
          onPromptSuggestionsChange={onPromptSuggestionsChange}
          promptSuggestionsBusy={promptSuggestionsBusy}
        />
      )}
      {settings && <PromptHistoryManager />}
    </div>
  );
}
