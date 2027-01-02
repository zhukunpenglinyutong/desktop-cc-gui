import { setPromptSuggestionsEnabled } from "@/features/chat/prompt-suggestions";
import { APP_SETTINGS_CHANGED_EVENT } from "@/lib/settings-events";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { Key, KeyboardEvent } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { queueSettingsEdit, readEditorSettings } from "./settings-write";
import { ipc, type AppSettings } from "@/lib/ipc";
import { IS_WINDOWS, isWeb, pickFile } from "@/lib/platform";
import { applyTheme } from "./theme";
import { applyInterfaceTypography, type InterfaceTypographyPreferences } from "./interface-typography";
import {
  applyFontPreferences,
  CUSTOM_FONT_VALUE,
  ensureCustomFontLoaded,
  fontErrorMessage,
  fontRole,
  normalizeFontMode,
  type FontField,
  type FontPreferences,
} from "./font";
import { useChatStore } from "@/features/chat/store";
import {
  ensureNotificationPermission,
  updateCachedNotificationPreferences,
} from "@/lib/notifications";

export const LANGUAGE_STORAGE_KEY = "ccgui-next.language";

/** Sidebar thread limit bounds (integers only). */
const THREAD_LIMIT_MIN = 1;
const THREAD_LIMIT_MAX = 30;

/** Extensions offered by the font file dialog; the backend additionally
 *  checks the first bytes, so a renamed file still fails with a clear error. */
const FONT_FILE_EXTENSIONS = ["ttf", "otf", "ttc", "woff", "woff2"];

/** Store the family, file and typography fields as a single rollback snapshot. */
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

let replyDetailsRevision = 0;

function useGeneralPersistence() {
  const [settings, setSettings] = useState<AppSettings | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [promptSuggestionsBusy, setPromptSuggestionsBusy] = useState(false);
  // Reconnect/settings notifications can overlap. Only the newest read may
  // touch the switch and the chat suggestion cache.
  const settingsReadRef = useRef(0);

  useEffect(() => {
    const initial = ++settingsReadRef.current;
    readEditorSettings()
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

  // "system" theme follows the OS via a listener bound at the app root
  // (App.tsx → bindSystemThemeSync), so it works without opening Settings.

  // The controls are optimistic. A completed write must not replace newer
  // screen values with the older snapshot it sent.
  const save = (patch: Partial<AppSettings>) => {
    const revision = patch.alwaysShowReplyDetails == null ? null : ++replyDetailsRevision;
    const thinkingRevision = patch.thinkingDefaultCollapsed == null ? null : useChatStore.getState().thinkingDefaultRevision;
    const autoRevision = patch.thinkingAutoCollapse == null ? null : useChatStore.getState().thinkingAutoRevision;
    return queueSettingsEdit(async () => {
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
  };

  return { settings, error, setSettings, setError, save, onPromptSuggestionsChange, promptSuggestionsBusy };
}

type GeneralPersistence = ReturnType<typeof useGeneralPersistence>;

function useWindowAppearance({ settings, setSettings, save }: GeneralPersistence) {
  const { i18n } = useTranslation();
  // 窗口当前是否有系统装饰（isDecorated）；null = 还没读回来。
  const [decorated, setDecorated] = useState<boolean | null>(null);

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
  const onWideLayoutChange = (wide: boolean) => {
    if (!settings) return;
    setSettings({ ...settings, chatWideLayout: wide });
    useChatStore.getState().setWideLayout(wide);
    void save({ chatWideLayout: wide });
  };
  return { decorated, onThemeChange, onTitlebarChange, onLanguageChange, onWideLayoutChange };
}

function useThreadLimit({ settings, setSettings, save }: GeneralPersistence) {
  // Raw digits while editing the thread limit; null = show the saved value.
  const [limitText, setLimitText] = useState<string | null>(null);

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
      // Blur also fires synchronously on Enter. Let its handler own the write.
      (e.target as HTMLElement).blur();
    }
  };
  return {
    limitText,
    onThreadLimitChange,
    onThreadLimitCommit: commitThreadLimitText,
    onThreadLimitKeyDown,
  };
}

function behaviorActions({ settings, setSettings, save }: GeneralPersistence) {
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
  const onNotificationPrefChange = (patch: Partial<AppSettings>) => {
    if (!settings) return;
    setSettings({ ...settings, ...patch });
    updateCachedNotificationPreferences(patch);
    if (patch.notificationsEnabled) {
      void ensureNotificationPermission();
    }
    void save(patch);
  };
  return {
    onSendShortcutChange,
    onThinkingAutoCollapseChange,
    onThinkingDefaultCollapsedChange,
    onAlwaysShowReplyDetailsChange,
    onNotificationPrefChange,
  };
}

function useFontSettings({ settings, setSettings, setError, save }: GeneralPersistence) {
  const { t } = useTranslation();
  // 正在读取/注册上传字体的行；null = 空闲，用于禁用再次点选。
  const [typographyBusy, setTypographyBusy] = useState(false);
  const [fontBusy, setFontBusy] = useState<FontField | null>(null);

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
  return { fontBusy, typographyBusy, onFontModeChange, onFontFilePick, onTypographyChange };
}

export function useGeneralSettings() {
  const persistence = useGeneralPersistence();
  const windowAppearance = useWindowAppearance(persistence);
  const threads = useThreadLimit(persistence);
  const fonts = useFontSettings(persistence);
  return {
    settings: persistence.settings,
    error: persistence.error,
    appearance: { ...windowAppearance, ...threads, ...fonts },
    behavior: {
      ...behaviorActions(persistence),
      onPromptSuggestionsChange: persistence.onPromptSuggestionsChange,
      promptSuggestionsBusy: persistence.promptSuggestionsBusy,
    },
  };
}

export type GeneralSettings = ReturnType<typeof useGeneralSettings>;
