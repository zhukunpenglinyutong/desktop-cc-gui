import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * Models WebView2 on Windows: `prefers-color-scheme` follows the window theme
 * while the window is pinned, and the OS setting only while it is not.
 * `set_window_theme` is the only thing that pins it (see
 * src-tauri/src/settings.rs): tao then ignores later OS flips entirely.
 */
const webview = vi.hoisted(() => ({
  osDark: false,
  pinned: null as "dark" | "light" | null,
  listeners: [] as Array<() => void>,
  setWindowTheme: vi.fn(),
  getAppSettings: vi.fn(),
  updateAppSettings: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    setWindowTheme: (requested: unknown) => {
      webview.setWindowTheme(requested);
      const before = webview.pinned ? webview.pinned === "dark" : webview.osDark;
      if (requested === "system") webview.pinned = null;
      else if (requested === "dark" || requested === true) webview.pinned = "dark";
      else if (requested === "light" || requested === false) webview.pinned = "light";
      const after = webview.pinned ? webview.pinned === "dark" : webview.osDark;
      if (after !== before) for (const notify of [...webview.listeners]) notify();
      return Promise.resolve();
    },
    getAppSettings: (...args: unknown[]) => webview.getAppSettings(...args),
    updateAppSettings: (...args: unknown[]) => webview.updateAppSettings(...args),
  },
}));

import { applyTheme, bindSystemThemeSync, resolveTheme } from "./theme";

const mediaQuery = {
  get matches() {
    return webview.pinned ? webview.pinned === "dark" : webview.osDark;
  },
  addEventListener: (_event: string, listener: () => void) => {
    webview.listeners.push(listener);
  },
  removeEventListener: (_event: string, listener: () => void) => {
    webview.listeners = webview.listeners.filter((other) => other !== listener);
  },
};

const painted = () => document.documentElement.classList.contains("dark");
const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

beforeEach(() => {
  vi.stubGlobal("matchMedia", () => mediaQuery);
  webview.osDark = false;
  webview.pinned = null;
  webview.listeners = [];
  webview.setWindowTheme.mockClear();
  webview.getAppSettings.mockReset();
  webview.updateAppSettings.mockReset();
  document.documentElement.classList.remove("dark");
  window.localStorage.clear();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("resolveTheme", () => {
  it("resolves 跟随系统 from the OS and explicit modes from the setting", () => {
    expect(resolveTheme("system", true)).toBe("dark");
    expect(resolveTheme("system", false)).toBe("light");
    expect(resolveTheme("dark", false)).toBe("dark");
    expect(resolveTheme("light", true)).toBe("light");
    // Unrecognized values fall back to following the system, not to dark.
    expect(resolveTheme("", false)).toBe("light");
  });
});

describe("applyTheme on Windows", () => {
  it("stays light for 跟随系统 when the OS is light and the cached paint was dark", () => {
    // Restart: bootstrap paints the cached theme before settings load.
    window.localStorage.setItem("boardui:theme", "dark");
    applyTheme("dark", { syncNative: false });
    expect(painted()).toBe(true);

    // Settings say 跟随系统 and the OS is light.
    webview.osDark = false;
    applyTheme("system");
    expect(painted()).toBe(false);
  });

  it("asks the native window to follow the OS for 跟随系统", () => {
    applyTheme("system");
    expect(webview.setWindowTheme).toHaveBeenLastCalledWith("system");
  });

  it("keeps explicit light/dark fixed regardless of the OS", () => {
    webview.osDark = true;
    applyTheme("light");
    expect(painted()).toBe(false);
    expect(webview.setWindowTheme).toHaveBeenLastCalledWith("light");

    webview.osDark = false;
    applyTheme("dark");
    expect(painted()).toBe(true);
    expect(webview.setWindowTheme).toHaveBeenLastCalledWith("dark");
  });

  it("does not pin the native window from the pre-paint cache", () => {
    applyTheme("dark", { syncNative: false });
    expect(webview.setWindowTheme).not.toHaveBeenCalled();
  });
});

describe("bindSystemThemeSync", () => {
  it("repaints on an OS flip when the setting is 跟随系统", async () => {
    webview.getAppSettings.mockResolvedValue({ theme: "system" });
    const stop = bindSystemThemeSync();

    webview.osDark = true;
    for (const notify of [...webview.listeners]) notify();
    await flush();

    expect(painted()).toBe(true);
    stop();
  });

  it("leaves an explicit theme alone on an OS flip", async () => {
    webview.getAppSettings.mockResolvedValue({ theme: "dark" });
    const stop = bindSystemThemeSync();

    applyTheme("dark");
    webview.osDark = false;
    for (const notify of [...webview.listeners]) notify();
    await flush();

    expect(painted()).toBe(true);
    expect(webview.setWindowTheme).toHaveBeenLastCalledWith("dark");
    stop();
  });
});
