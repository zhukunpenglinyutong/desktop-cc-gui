import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { isWeb, serverVersion, webToken } from "./transport";

export { isWeb } from "./transport";

/** Windows desktop: 唯一有「原生标题栏 / 仿 mac」切换的平台。 */
export const IS_WINDOWS =
  typeof navigator !== "undefined" && /windows/i.test(navigator.userAgent);
/** macOS desktop: overlay titlebar 下系统红绿灯悬浮在内容左上。 */
export const IS_MAC =
  typeof navigator !== "undefined" && /macintosh|mac os x/i.test(navigator.userAgent);

/**
 * Platform shims for the few places that touch native APIs outside the
 * invoke/listen surface. Each has a browser fallback used in web-access mode.
 */

/** Open a URL in the system browser (new tab in web mode). */
export function openExternal(url: string) {
  if (isWeb) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }
  void tauriInvoke("plugin:opener|open_url", { url }).catch((error) => {
    console.error("[openExternal] failed to open", url, error);
  });
}

/** App version: bundle metadata natively, bridge hello frame on web. */
export function getAppVersion(): Promise<string | null> {
  if (isWeb) return serverVersion();
  // The native host exposes this through its command surface.  Calling the
  // optional `plugin:app|version` command requires tauri-plugin-app to be
  // registered; the host intentionally does not ship that plugin, so use the
  // always-available host command instead.
  return tauriInvoke<string>("host_app_version").catch(() => null);
}

/**
 * Absolute filesystem path → URL loadable by an <img>. Desktop asks the app's
 * own `ccgui-asset` protocol (src-tauri/src/scoped_asset.rs); web mode uses the
 * bridge's /file route. Both read through `files::read_scoped_image`, so the
 * boundary ($HOME minus the credential dirs, plus the registered workspaces and
 * granted roots) is identical, re-checked on every request, and limited to
 * images.
 *
 * Not Tauri's asset protocol: its scope is a glob set fixed at launch and it
 * cannot shrink, so an image whose directory lost its grant kept loading until
 * the next restart.
 */
export function fileUrl(path: string): string {
  if (isWeb) {
    return `/file?path=${encodeURIComponent(path)}&token=${encodeURIComponent(webToken ?? "")}`;
  }
  const origin = IS_WINDOWS ? "http://ccgui-asset.localhost" : "ccgui-asset://localhost";
  return `${origin}/${encodeURIComponent(path)}`;
}

/** Webview zoom is a no-op on web — browsers have native pinch/⌘± zoom. */
export function setWebviewZoom(fraction: number) {
  if (isWeb) return;
  // getCurrentWebview throws synchronously outside a Tauri webview; the bar
  // still renders, zoom just stays inert.
  try {
    void getCurrentWebview()
      .setZoom(fraction)
      .catch(() => {});
  } catch {}
}

/**
 * Directory picker: native dialog on desktop; on web there is no filesystem
 * dialog, so fall back to typing the absolute path.
 */
export async function pickDirectory(title: string): Promise<string | null> {
  if (isWeb) {
    const entered = window.prompt(title);
    const trimmed = entered?.trim();
    return trimmed ? trimmed : null;
  }
  const selected = await openDialog({ directory: true, multiple: false, title });
  const path = Array.isArray(selected) ? selected[0] : selected;
  return path ?? null;
}

/**
 * Multi-directory picker (「添加工作区」一次选多个目录): native dialog on
 * desktop; on web there is no filesystem dialog, so fall back to typing one
 * absolute path (same as pickDirectory). A cancelled dialog resolves to an
 * empty list.
 */
export async function pickDirectories(title: string): Promise<string[]> {
  if (isWeb) {
    const entered = window.prompt(title);
    const trimmed = entered?.trim();
    return trimmed ? [trimmed] : [];
  }
  const selected = await openDialog({ directory: true, multiple: true, title });
  if (!selected) return [];
  return Array.isArray(selected) ? selected : [selected];
}

/**
 * File picker: native dialog on desktop; on web there is no filesystem
 * dialog, so fall back to typing the absolute path (same as pickDirectory).
 */
export async function pickFile(
  title: string,
  filters: { name: string; extensions: string[] }[],
): Promise<string | null> {
  if (isWeb) {
    const entered = window.prompt(title);
    const trimmed = entered?.trim();
    return trimmed ? trimmed : null;
  }
  const selected = await openDialog({ multiple: false, title, filters });
  const path = Array.isArray(selected) ? selected[0] : selected;
  return path ?? null;
}

/**
 * Save dialog: where an exported file should be written. Desktop-only — web
 * mode has no filesystem dialog, so it returns null and the caller stays
 * silent rather than inventing a path.
 */
export async function pickSavePath(
  title: string,
  defaultPath: string,
): Promise<string | null> {
  if (isWeb) return null;
  return (await saveDialog({ title, defaultPath })) ?? null;
}
/**
 * Multi-file picker: native dialog on desktop; on web there is no filesystem
 * dialog, so fall back to typing one absolute path (same as pickFile). A
 * cancelled dialog resolves to an empty list.
 */
export async function pickFiles(
  title: string,
  filters?: { name: string; extensions: string[] }[],
): Promise<string[]> {
  if (isWeb) {
    const entered = window.prompt(title);
    const trimmed = entered?.trim();
    return trimmed ? [trimmed] : [];
  }
  const selected = await openDialog({ multiple: true, title, filters });
  if (!selected) return [];
  return Array.isArray(selected) ? selected : [selected];
}
