import { ipc } from "@/lib/ipc";
/** localStorage key holding the last painted theme, read pre-paint by bootstrap.tsx. */
export const THEME_STORAGE_KEY = "boardui:theme";
/** Window event fired by a theme toggle control; carries "dark" | "light". */
export const THEME_CHANGE_EVENT = "boardui:theme-change";

/** The three settings values. Anything unrecognized follows the system. */
export type ThemePreference = "system" | "light" | "dark";

function themePreference(theme: string): ThemePreference {
  return theme === "dark" || theme === "light" ? theme : "system";
}

/** Whether the OS is in dark mode right now, per the browser media query. */
function systemPrefersDark(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches
  );
}

/**
 * Pure: settings value + current OS color scheme → scheme to paint.
 * "system" resolves through the OS; explicit light/dark are fixed.
 */
export function resolveTheme(theme: string, osPrefersDark: boolean): "light" | "dark" {
  const preference = themePreference(theme);
  if (preference === "system") return osPrefersDark ? "dark" : "light";
  return preference;
}

/**
 * Apply the persisted theme to the document root.
 * "system" resolves through the OS color-scheme media query.
 *
 * `syncNative: false` paints only, without telling the native window: the
 * pre-paint call in bootstrap.tsx has a *resolved* cached value and no
 * preference to report, and pinning the native window there is what froze
 * "system" to dark on Windows (see src-tauri/src/settings.rs set_window_theme).
 */
export function applyTheme(theme: string, options: { syncNative?: boolean } = {}): void {
  const dark = resolveTheme(theme, systemPrefersDark()) === "dark";
  document.documentElement.classList.toggle("dark", dark);
  if (options.syncNative !== false) {
    // Pass the preference, not the resolved scheme: "system" must reach the
    // native side as "follow the OS", otherwise the window stays pinned.
    ipc.setWindowTheme(themePreference(theme)).catch(() => {});
  }
  // Mirror the painted theme into storage for bootstrap.tsx's pre-paint read.
  window.localStorage.setItem(THEME_STORAGE_KEY, dark ? "dark" : "light");
}

/** Persist a theme change (from a toggle control) back into app settings. */
export function bindThemeChangePersistence(): () => void {
  const onChange = (event: Event) => {
    const theme = (event as CustomEvent<string>).detail === "dark" ? "dark" : "light";
    ipc
      .getAppSettings()
      .then((settings) => ipc.updateAppSettings({ ...settings, theme }))
      .catch(() => {});
  };
  window.addEventListener(THEME_CHANGE_EVENT, onChange);
  return () => window.removeEventListener(THEME_CHANGE_EVENT, onChange);
}

/** Follow OS color-scheme flips while the saved theme is "system". Bound at
 * the app root (not the settings page) so it works without opening Settings.
 * The current setting is re-read on every flip, so no re-subscription is
 * needed when the user changes themes. */
export function bindSystemThemeSync(): () => void {
  const mq = window.matchMedia("(prefers-color-scheme: dark)");
  const onChange = () => {
    ipc
      .getAppSettings()
      .then((settings) => {
        if (settings.theme === "system") applyTheme("system");
      })
      .catch(() => {});
  };
  mq.addEventListener("change", onChange);
  return () => mq.removeEventListener("change", onChange);
}
