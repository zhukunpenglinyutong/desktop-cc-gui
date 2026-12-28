import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AppSettings } from "@/lib/ipc";

// GeneralSection reads settings on mount; updateAppSettings is the
// persistence assertion point; readFontFile delivers the uploaded bytes.
const {
  getAppSettings,
  refreshAppSettings,
  updateAppSettings,
  setPromptSuggestions,
  readFontFile,
  pickFile,
  platform,
} = vi.hoisted(() => ({
  platform: { isWeb: false },
  getAppSettings: vi.fn(),
  refreshAppSettings: vi.fn(),
  updateAppSettings: vi.fn(async () => null),
  setPromptSuggestions: vi.fn(async () => undefined),
  readFontFile: vi.fn(async () => btoa("\x00\x01\x00\x00fake-font-bytes")),
  pickFile: vi.fn(async () => null as string | null),
}));
vi.mock("@/lib/ipc", () => ({
  ipc: new Proxy(
    { getAppSettings, refreshAppSettings, updateAppSettings, setPromptSuggestions, readFontFile },
    {
      get: (target, prop) =>
        prop in target ? Reflect.get(target, prop) : async () => null,
    },
  ),
}));
vi.mock("@/lib/platform", () => ({
  IS_WINDOWS: false,
  get isWeb() { return platform.isWeb; },
  pickFile,
  // zoom.ts funnels through the platform shim; a plain stub keeps the zoom row
  // testable without Tauri's webview API.
  setWebviewZoom: vi.fn(),
}));
// Render as the native desktop client (jsdom otherwise looks like the web
// bridge, which skips the zoom shortcut wiring).
vi.mock("@/lib/transport", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/lib/transport")>()),
  get isWeb() { return platform.isWeb; },
}));

import i18n from "@/lib/i18n";
import { APP_SETTINGS_CHANGED_EVENT } from "@/lib/settings-events";
import {
  applyFontPreferences,
  codeFontStack,
  CUSTOM_CODE_FONT_FAMILY,
  CUSTOM_UI_FONT_FAMILY,
  DEFAULT_CODE_FONT_STACK,
  ensureCustomFontLoaded,
  FONT_CHANGE_EVENT,
  isValidFontFamily,
  readCachedFontPreferences,
  UI_SYSTEM_STACK,
  uiFontStack,
} from "./font";
import { GeneralSection } from "./GeneralSection";
import {
  beginPromptSuggestionTurn, getPromptSuggestion, observePromptSuggestion,
  resetPromptSuggestions, setPromptSuggestionsEnabled,
} from "@/features/chat/prompt-suggestions";
import { useChatStore } from "@/features/chat/store";
import { terminalFontFamily } from "@/features/terminal/appearance";
import { changeZoom, onZoomChange, readZoomPct, ZOOM_KEY } from "@/lib/zoom";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
// jsdom lacks CSS.escape, which react-aria's listbox calls when a Select
// opens (useSelectableCollection). Keys here are plain words, so a minimal
// polyfill suffices.
if (typeof window.CSS === "undefined" || typeof window.CSS.escape !== "function") {
  const css = (window.CSS ?? {}) as { escape?: (value: string) => string };
  css.escape = (value: string) => value.replace(/[^a-zA-Z0-9_-]/g, (ch) => `\\${ch}`);
  window.CSS = css as typeof CSS;
}

/** jsdom has neither FontFace nor document.fonts; the app registers uploaded
 *  files through them, so the test keeps a set of registered faces. */
const registeredFaces = new Set<{ family: string }>();
class FakeFontFace {
  family: string;
  source: unknown;
  constructor(family: string, source: unknown) {
    this.family = family;
    this.source = source;
  }
  async load() {
    return this;
  }
}
vi.stubGlobal("FontFace", FakeFontFace);
Object.defineProperty(document, "fonts", {
  configurable: true,
  value: {
    add: (face: { family: string }) => void registeredFaces.add(face),
    delete: (face: { family: string }) => void registeredFaces.delete(face),
    has: (face: { family: string }) => registeredFaces.has(face),
  },
});

const SETTINGS = {
  theme: "light",
  titlebar: "native",
  language: "zh",
  sidebarThreadLimit: 5,
  uiFontSize: 16,
  contentFontSize: 14,
  codeFontSize: 13,
  uiFontWeight: "standard",
  fontFamily: "",
  fontFile: "",
  codeFontFamily: "",
  codeFontFile: "",
  composerSendShortcut: "enter",
  thinkingAutoCollapse: true,
  petEnabled: false,
  petScale: 1,
  petId: "",
  customModels: {},
} as unknown as AppSettings;

/** react-aria pairs pointerdown + click when PointerEvent exists and the
 *  mousedown/up pair otherwise; dispatching the whole sequence keeps presses
 *  working regardless of the jsdom code path (same pattern as
 *  PluginScreenshotCarousel.test.tsx). */
async function press(el: Element) {
  await act(async () => {
    for (const type of ["pointerdown", "mousedown", "mouseup", "click"]) {
      el.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true }));
    }
  });
}

/** Let every pending async step (dialog → read → FontFace → save) settle. */
async function flush() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

function row(anchor: string): HTMLElement {
  const el = document.querySelector<HTMLElement>(`[data-setting-anchor="${anchor}"]`);
  if (!el) throw new Error(`row not rendered: ${anchor}`);
  return el;
}

/** Open a row's Select and pick the option with the given text. */
async function selectOption(anchor: string, optionText: string) {
  const trigger = row(anchor).querySelectorAll("button")[0];
  if (!trigger) throw new Error(`no select trigger in row ${anchor}`);
  await press(trigger);
  const option = [...document.body.querySelectorAll<HTMLElement>('[role="option"]')].find(
    (el) => el.textContent?.trim() === optionText,
  );
  if (!option) throw new Error(`option not rendered: ${optionText}`);
  await press(option);
}

async function editSize(anchor: string, value: string) {
  const input = row(anchor).querySelector("input")!;
  await act(async () => {
    input.focus();
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => input.blur());
  await flush();
}

/** The file-picker button is the second control in a custom-mode font row. */
function fileButton(anchor: string): HTMLElement {
  const button = row(anchor).querySelectorAll("button")[1];
  if (!button) throw new Error(`no file picker in row ${anchor}`);
  return button;
}

describe("font preference stacks", () => {
  it("maps 系统默认/custom values to CSS family stacks", () => {
    expect(uiFontStack("")).toBeNull();
    expect(uiFontStack("custom")).toBe(
      `"${CUSTOM_UI_FONT_FAMILY}", ${UI_SYSTEM_STACK}`,
    );
    expect(codeFontStack("")).toBeNull();
    expect(codeFontStack("custom")).toContain(`"${CUSTOM_CODE_FONT_FAMILY}"`);
    // The legacy system option remains a default alias; family names are now usable.
    expect(uiFontStack("system")).toBeNull();
    expect(codeFontStack("system")).toBeNull();
    expect(uiFontStack("LXGW WenKai")).toContain("LXGW WenKai");
  });

  it("rejects declarations, CSS variables and resets while allowing local font lists", () => {
    for (const family of ['"Maple Mono", monospace', 'Microsoft YaHei', '"苹方", sans-serif', '"Family, With Commas"']) {
      expect(isValidFontFamily(family)).toBe(true);
    }
    for (const family of ['font-family: monospace;', 'Foo; color: red', 'var(--font-sans)', 'inherit', 'unset', 'revert', 'Foo\nBar']) {
      expect(isValidFontFamily(family)).toBe(false);
    }
  });

  it("preserves typed CSS font-family lists without reading an uploaded file", () => {
    readFontFile.mockClear();
    const family = '"Maple Mono", "Microsoft YaHei", monospace';
    applyFontPreferences({
      fontFamily: '"Microsoft YaHei", sans-serif',
      codeFontFamily: family,
      fontFile: "/tmp/remembered-ui.ttf",
      codeFontFile: "/tmp/remembered-code.ttf",
    });
    expect(document.documentElement.style.getPropertyValue("--font-inter")).toContain('"Microsoft YaHei"');
    expect(document.documentElement.style.getPropertyValue("--font-mono-source")).toContain(family);
    expect(readCachedFontPreferences().codeFontFamily).toBe(family);
    expect(terminalFontFamily()).toContain(family);
    expect(readFontFile).not.toHaveBeenCalled();
  });

  it("applies preferences to root variables, mirrors storage, and notifies", () => {
    let notified = 0;
    const listener = () => {
      notified += 1;
    };
    window.addEventListener(FONT_CHANGE_EVENT, listener);
    try {
      applyFontPreferences({
        fontFamily: "custom",
        codeFontFamily: "custom",
        fontFile: "/tmp/My Font.ttf",
        codeFontFile: "/tmp/My Code.ttf",
      });
      const style = document.documentElement.style;
      expect(style.getPropertyValue("--font-inter")).toContain(`"${CUSTOM_UI_FONT_FAMILY}"`);
      expect(style.getPropertyValue("--font-mono-source")).toContain(
        `"${CUSTOM_CODE_FONT_FAMILY}"`,
      );
      expect(readCachedFontPreferences()).toEqual({
        uiFontSize: 16,
        contentFontSize: 14,
        codeFontSize: 13,
        uiFontWeight: "standard",
        fontFamily: "custom",
        codeFontFamily: "custom",
        fontFile: "/tmp/My Font.ttf",
        codeFontFile: "/tmp/My Code.ttf",
      });
      expect(notified).toBe(1);

      // Back to 系统默认: the variables are removed so theme.css wins again.
      applyFontPreferences({
        fontFamily: "",
        codeFontFamily: "",
        fontFile: "",
        codeFontFile: "",
      });
      expect(style.getPropertyValue("--font-inter")).toBe("");
      expect(style.getPropertyValue("--font-mono-source")).toBe("");
      expect(notified).toBe(2);
    } finally {
      window.removeEventListener(FONT_CHANGE_EVENT, listener);
    }
  });

  it("normalizes the legacy system value to 系统默认 in the mirror", () => {
    applyFontPreferences({
      fontFamily: "system",
      codeFontFamily: "system",
      fontFile: "/tmp/remembered.ttf",
      codeFontFile: "",
    });
    expect(document.documentElement.style.getPropertyValue("--font-inter")).toBe("");
    expect(document.documentElement.style.getPropertyValue("--font-mono-source")).toBe("");
    // The remembered path survives so switching back to 自定义 re-applies it.
    expect(readCachedFontPreferences()).toEqual({
      uiFontSize: 16,
      contentFontSize: 14,
      codeFontSize: 13,
      uiFontWeight: "standard",
      fontFamily: "",
      codeFontFamily: "",
      fontFile: "/tmp/remembered.ttf",
      codeFontFile: "",
    });
  });

  it("older font loads cannot replace a newer registered face", async () => {
    const olderSource = btoa("older-font");
    const latestSource = btoa("latest-font");
    let resolveOlder!: (value: string) => void;
    readFontFile.mockImplementationOnce(() => new Promise<string>((resolve) => { resolveOlder = resolve; }));
    readFontFile.mockResolvedValueOnce(latestSource);
    const older = ensureCustomFontLoaded("ui", "/tmp/older-face.ttf", { force: true });
    await ensureCustomFontLoaded("ui", "/tmp/latest-face.ttf", { force: true });
    resolveOlder(olderSource);
    await older;
    const active = [...registeredFaces].find((face) => face.family === CUSTOM_UI_FONT_FAMILY) as FakeFontFace;
    expect(new TextDecoder().decode(active.source as Uint8Array)).toBe("latest-font");
  });

  it("terminal font follows the shared code font stack", () => {
    applyFontPreferences({
      fontFamily: "",
      codeFontFamily: "",
      fontFile: "",
      codeFontFile: "",
    });
    expect(terminalFontFamily()).toBe(DEFAULT_CODE_FONT_STACK);
    applyFontPreferences({
      fontFamily: "",
      codeFontFamily: "custom",
      fontFile: "",
      codeFontFile: "/tmp/MapleMono.ttf",
    });
    expect(terminalFontFamily()).toBe(codeFontStack("custom"));
    applyFontPreferences({
      fontFamily: "",
      codeFontFamily: "",
      fontFile: "",
      codeFontFile: "",
    });
  });
});

describe("interface zoom", () => {
  beforeEach(() => localStorage.removeItem(ZOOM_KEY));

  it("snaps to the step grid, clamps to bounds, and notifies listeners", () => {
    const seen: number[] = [];
    const off = onZoomChange((pct) => seen.push(pct));
    try {
      expect(changeZoom(124)).toBe(120);
      expect(changeZoom(999)).toBe(200);
      expect(changeZoom(1)).toBe(50);
      expect(seen).toEqual([120, 200, 50]);
      expect(readZoomPct()).toBe(50);
    } finally {
      off();
    }
  });

  it("falls back to 100 on missing or corrupt storage", () => {
    expect(readZoomPct()).toBe(100);
    localStorage.setItem(ZOOM_KEY, "not-a-number");
    expect(readZoomPct()).toBe(100);
    localStorage.setItem(ZOOM_KEY, "9999");
    expect(readZoomPct()).toBe(100);
  });
});

describe("General section rows", () => {
  let container: HTMLDivElement;
  let root: Root;

  async function mount(settings: Partial<AppSettings> = {}) {
    getAppSettings.mockResolvedValue({ ...structuredClone(SETTINGS), ...settings });
    refreshAppSettings.mockImplementation(() => getAppSettings());
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root.render(<GeneralSection />);
    });
  }

  beforeEach(async () => {
    platform.isWeb = false;
    resetPromptSuggestions();
    useChatStore.setState({ alwaysShowReplyDetails: false, thinkingAutoCollapse: true, thinkingDefaultCollapsed: false });
    localStorage.clear();
    registeredFaces.clear();
    document.documentElement.style.removeProperty("--font-inter");
    document.documentElement.style.removeProperty("--font-mono-source");
    updateAppSettings.mockClear();
    setPromptSuggestions.mockClear();
    readFontFile.mockClear();
    pickFile.mockReset();
    pickFile.mockResolvedValue(null);
    await mount();
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  it("edits thread count locally, then saves one bounded value per Enter or blur", async () => {
    const input = row("sidebarThreadLimit").querySelector("input")!;
    act(() => {
      input.focus();
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "5x1");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(input.value).toBe("51");
    expect(updateAppSettings).not.toHaveBeenCalled();
    await act(async () => {
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    });
    expect(updateAppSettings).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ sidebarThreadLimit: 30 }));
    await editSize("sidebarThreadLimit", "0");
    expect(updateAppSettings).toHaveBeenCalledTimes(2);
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({ sidebarThreadLimit: 1 }));
  });

  function predictionSwitch(): HTMLInputElement {
    return row("promptSuggestions").querySelector("input")!;
  }

  function seedSuggestion() {
    setPromptSuggestionsEnabled(true);
    beginPromptSuggestionTurn("claude/s1", "run-1");
    const base = { runId: "run-1", engine: "claude", sessionId: "s1", seq: 1, data: { text: "继续测试" } };
    observePromptSuggestion("claude/s1", { ...base, kind: "done" });
    observePromptSuggestion("claude/s1", { ...base, kind: "prompt_suggestion" });
  }

  it("旧设置的下一句开关默认关闭，成功保存后开启预测", async () => {
    expect(predictionSwitch().checked).toBe(false);
    await press(predictionSwitch());
    expect(setPromptSuggestions).toHaveBeenCalledExactlyOnceWith(true);
    expect(updateAppSettings).not.toHaveBeenCalled();
    expect(predictionSwitch().checked).toBe(true);
    beginPromptSuggestionTurn("claude/s1", "run-1");
    const base = { runId: "run-1", engine: "claude", sessionId: "s1", seq: 1, data: { text: "继续测试" } };
    observePromptSuggestion("claude/s1", { ...base, kind: "done" });
    observePromptSuggestion("claude/s1", { ...base, kind: "prompt_suggestion" });
    expect(getPromptSuggestion("claude/s1")).toBe("继续测试");
  });

  it.each([true, false])("写入预测开关 %s 后返回警告，按磁盘值同步开关和建议", async (enabled) => {
    if (!enabled) {
      await act(async () => root.unmount());
      container.remove();
      await mount({ promptSuggestions: true });
      seedSuggestion();
    }
    setPromptSuggestions.mockRejectedValueOnce(new Error("rejected settings: terminalShellPath"));
    refreshAppSettings.mockResolvedValueOnce({ ...SETTINGS, promptSuggestions: enabled });
    await press(predictionSwitch());
    expect(predictionSwitch().checked).toBe(enabled);
    expect(predictionSwitch().disabled).toBe(false);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("terminalShellPath");
    if (enabled) {
      beginPromptSuggestionTurn("claude/s1", "run-1");
      const base = { runId: "run-1", engine: "claude", sessionId: "s1", seq: 1, data: { text: "继续" } };
      observePromptSuggestion("claude/s1", { ...base, kind: "done" });
      observePromptSuggestion("claude/s1", { ...base, kind: "prompt_suggestion" });
    }
    expect(getPromptSuggestion("claude/s1")).toBe(enabled ? "继续" : null);
  });

  it("写入与回读都失败时解除禁用并保留原始错误", async () => {
    setPromptSuggestions.mockRejectedValueOnce(new Error("write failed"));
    refreshAppSettings.mockRejectedValueOnce(new Error("read failed"));
    await press(predictionSwitch());
    expect(predictionSwitch().checked).toBe(false);
    expect(predictionSwitch().disabled).toBe(false);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("write failed");
  });

  it("下一句开关保存失败时恢复原值，并显示错误", async () => {
    setPromptSuggestions.mockRejectedValueOnce(new Error("write failed"));
    await press(predictionSwitch());
    expect(predictionSwitch().checked).toBe(false);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("write failed");
    beginPromptSuggestionTurn("claude/s1", "run-1");
    observePromptSuggestion("claude/s1", { runId: "run-1", engine: "claude", sessionId: "s1", seq: 1, kind: "done", data: {} });
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });

  it("关闭预测只有保存成功后才清除已有建议，保存期间阻断重复点击", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ promptSuggestions: true });
    seedSuggestion();
    let resolveSave!: (value: undefined) => void;
    setPromptSuggestions.mockImplementationOnce(() => new Promise<undefined>((resolve) => { resolveSave = resolve; }));
    await press(predictionSwitch());
    expect(predictionSwitch().disabled).toBe(true);
    expect(getPromptSuggestion("claude/s1")).toBe("继续测试");
    await press(predictionSwitch());
    expect(setPromptSuggestions).toHaveBeenCalledOnce();
    await act(async () => resolveSave(undefined));
    expect(predictionSwitch().disabled).toBe(false);
    expect(predictionSwitch().checked).toBe(false);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });

  it("关闭预测保存失败时保留建议并恢复开关", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ promptSuggestions: true });
    seedSuggestion();
    setPromptSuggestions.mockRejectedValueOnce(new Error("write failed"));
    await press(predictionSwitch());
    expect(predictionSwitch().checked).toBe(true);
    expect(predictionSwitch().disabled).toBe(false);
    expect(getPromptSuggestion("claude/s1")).toBe("继续测试");
  });

  it("同步其它端保存的下一句开关并清除旧建议", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ promptSuggestions: true });
    seedSuggestion();
    getAppSettings.mockResolvedValueOnce({ ...SETTINGS, promptSuggestions: false });
    await act(async () => {
      window.dispatchEvent(new Event(APP_SETTINGS_CHANGED_EVENT));
      await Promise.resolve();
    });
    expect(predictionSwitch().checked).toBe(false);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });

  it.each([true, false])("设置首读晚于跨端刷新时保留最新开关 (%s)", async (enabled) => {
    await act(async () => root.unmount());
    container.remove();
    const initial = Promise.withResolvers<AppSettings>();
    getAppSettings.mockReturnValueOnce(initial.promise);
    await mount();
    getAppSettings.mockResolvedValueOnce({ ...SETTINGS, promptSuggestions: enabled });
    await act(async () => { window.dispatchEvent(new Event(APP_SETTINGS_CHANGED_EVENT)); });
    await act(async () => initial.resolve({ ...SETTINGS, promptSuggestions: !enabled }));
    expect(predictionSwitch().checked).toBe(enabled);
  });

  it("设置回读乱序时丢弃较早的开关结果", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ promptSuggestions: true });
    seedSuggestion();

    let resolveOld!: (value: unknown) => void;
    let resolveNew!: (value: unknown) => void;
    const oldRead = new Promise<unknown>((resolve) => { resolveOld = resolve; });
    const newRead = new Promise<unknown>((resolve) => { resolveNew = resolve; });
    getAppSettings
      .mockImplementationOnce(() => oldRead as never)
      .mockImplementationOnce(() => newRead as never);
    await act(async () => {
      window.dispatchEvent(new Event(APP_SETTINGS_CHANGED_EVENT));
      window.dispatchEvent(new Event(APP_SETTINGS_CHANGED_EVENT));
    });
    await act(async () => {
      resolveNew({ ...SETTINGS, promptSuggestions: false });
      await Promise.resolve();
    });
    await act(async () => {
      resolveOld({ ...SETTINGS, promptSuggestions: true });
      await Promise.resolve();
    });
    expect(predictionSwitch().checked).toBe(false);
    expect(getPromptSuggestion("claude/s1")).toBeNull();
  });

  it("independent px sizes and weight persist and restore before paint", async () => {
    await press(row("typographyAdvanced"));
    await editSize("uiFontSize", "18");
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({ uiFontSize: 18 }));
    expect(document.documentElement.style.getPropertyValue("--ui-font-scale")).toBe("1.125");
    getAppSettings.mockResolvedValue({ ...SETTINGS, uiFontSize: 18 });
    await editSize("contentFontSize", "20");
    expect(document.documentElement.style.getPropertyValue("--content-font-scale")).toBe(String(20 / 14));
    getAppSettings.mockResolvedValue({ ...SETTINGS, uiFontSize: 18, contentFontSize: 20 });
    await editSize("codeFontSize", "15");
    expect(document.documentElement.style.getPropertyValue("--code-font-size")).toBe("15px");
    getAppSettings.mockResolvedValue({ ...SETTINGS, uiFontSize: 18, contentFontSize: 20, codeFontSize: 15 });
    await selectOption("uiFontWeight", i18n.t("settings.uiFontWeight_medium"));
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({
      uiFontSize: 18, contentFontSize: 20, codeFontSize: 15, uiFontWeight: "medium",
    }));
    const cached = readCachedFontPreferences();
    document.documentElement.removeAttribute("style");
    applyFontPreferences(cached);
    expect(document.documentElement.style.getPropertyValue("--ui-font-scale")).toBe("1.125");
    expect(document.documentElement.style.getPropertyValue("--content-font-scale")).toBe(String(20 / 14));
    expect(document.documentElement.style.getPropertyValue("--code-font-size")).toBe("15px");
    expect(document.documentElement.style.getPropertyValue("--ui-font-weight-offset")).toBe("100");
    expect(terminalFontFamily()).toBe(DEFAULT_CODE_FONT_STACK);
  });

  it("a failed typography save restores the applied preference and shows the error", async () => {
    await press(row("typographyAdvanced"));
    updateAppSettings.mockRejectedValueOnce(new Error("write failed"));
    await editSize("uiFontSize", "20");
    expect(document.documentElement.style.getPropertyValue("--ui-font-scale")).toBe("1");
    expect(readCachedFontPreferences().uiFontSize).toBe(16);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("write failed");
  });

  it("invalid sizes keep the current value without saving", async () => {
    await press(row("typographyAdvanced"));
    for (const value of ["", "9", "33", "14.5"]) {
      await editSize("contentFontSize", value);
      expect(row("contentFontSize").querySelector("input")?.value).toBe("14");
    }
    expect(updateAppSettings).not.toHaveBeenCalled();
  });

  it("reset restores only typography preferences in one save", async () => {
    const reset = [...container.querySelectorAll("button")].find(
      (button) => button.textContent?.trim() === i18n.t("settings.typographyReset"),
    )!;
    await press(reset);
    expect(updateAppSettings).toHaveBeenCalledTimes(1);
    expect(updateAppSettings).toHaveBeenCalledWith(expect.objectContaining({
      uiFontSize: 16, contentFontSize: 14, codeFontSize: 13, uiFontWeight: "standard",
      theme: "light", fontFamily: "", codeFontFamily: "",
    }));
  });

  it("web hides upload mode but keeps custom family input available", async () => {
    await act(async () => root.unmount());
    container.remove();
    platform.isWeb = true;
    await mount({ fontFamily: "custom", fontFile: "/tmp/desktop-only.ttf" });
    const trigger = row("fontFamily").querySelector("button")!;
    // Web 端读不到上传文件，但下拉框仍如实显示「自定义」（禁用态），不伪装成默认。
    expect(trigger.textContent).toContain(i18n.t("settings.fontCustom"));
    await press(trigger);
    const options = [...document.querySelectorAll('[role="option"]')].map((el) => el.textContent?.trim());
    expect(options).toContain(i18n.t("settings.fontCustomFamily"));
    expect(options).toContain(i18n.t("settings.fontCustom"));
    const uploadOption = [...document.querySelectorAll('[role="option"]')].find((el) => el.textContent?.trim() === i18n.t("settings.fontCustom"))!;
    expect(uploadOption.getAttribute("aria-disabled")).toBe("true");
    const familyOption = [...document.querySelectorAll('[role="option"]')].find((el) => el.textContent?.trim() === i18n.t("settings.fontCustomFamily"))!;
    await press(familyOption);
    await editSize("fontFamily", '"Microsoft YaHei", sans-serif');
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({ fontFamily: '"Microsoft YaHei", sans-serif' }));
    expect(readFontFile).not.toHaveBeenCalled();
  });

  it("returning to upload retries a remembered file and reports load failure", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ fontFile: "/tmp/retry-remembered.ttf" });
    readFontFile.mockRejectedValueOnce("font.err.read_failed");
    await selectOption("fontFamily", i18n.t("settings.fontCustom"));
    await flush();
    expect(updateAppSettings).not.toHaveBeenCalled();
    expect(container.querySelector('[role="alert"]')?.textContent).toContain(i18n.t("settings.fontErrRead"));
    await selectOption("fontFamily", i18n.t("settings.fontDefault"));
    updateAppSettings.mockClear();
    await selectOption("fontFamily", i18n.t("settings.fontCustom"));
    await flush();
    expect(readFontFile).toHaveBeenCalledTimes(2);
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({ fontFamily: "custom" }));
  });

  it("typography reset preserves a stored font-family list and uploaded path", async () => {
    await act(async () => root.unmount());
    container.remove();
    const saved = { ...SETTINGS, codeFontFamily: '"Consolas", monospace', codeFontFile: "/tmp/remembered.ttf", codeFontSize: 20 };
    await mount(saved);
    const reset = [...container.querySelectorAll("button")].find(
      (button) => button.textContent?.trim() === i18n.t("settings.typographyReset"),
    )!;
    await press(reset);
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({
      codeFontFamily: saved.codeFontFamily, codeFontFile: saved.codeFontFile, codeFontSize: 13,
    }));
  });

  it("自定义字体族 has a separate input and persists on blur without file reads", async () => {
    await selectOption("fontFamily", i18n.t("settings.fontCustomFamily"));
    const input = row("fontFamily").querySelector("input")!;
    expect(input.disabled).toBe(false);
    expect(fileButton("fontFamily").getAttribute("disabled")).not.toBeNull();
    expect(row("fontFamily").textContent).not.toContain("填写本机字体");
    await editSize("fontFamily", '"Microsoft YaHei", sans-serif');
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({
      fontFamily: '"Microsoft YaHei", sans-serif',
    }));
    expect(readFontFile).not.toHaveBeenCalled();
    expect(pickFile).not.toHaveBeenCalled();
    expect(document.documentElement.style.getPropertyValue("--font-inter")).toContain('"Microsoft YaHei"');
    expect(row("fontFamily").textContent).toContain(i18n.t("settings.fontCustomFamily"));
  });

  it("invalid family input shows only an error and leaves settings intact", async () => {
    await selectOption("codeFontFamily", i18n.t("settings.fontCustomFamily"));
    await editSize("codeFontFamily", "font-family: Foo;");
    expect(updateAppSettings).not.toHaveBeenCalled();
    expect(row("codeFontFamily").textContent).toContain(i18n.t("settings.fontFamilyInvalid"));
    expect(document.documentElement.style.getPropertyValue("--font-mono-source")).toBe("");
  });

  it("a failed font-family save restores the font and cache", async () => {
    await selectOption("codeFontFamily", i18n.t("settings.fontCustomFamily"));
    updateAppSettings.mockRejectedValueOnce(new Error("font save failed"));
    await editSize("codeFontFamily", '"Maple Mono", monospace');
    expect(readCachedFontPreferences().codeFontFamily).toBe("");
    expect(document.documentElement.style.getPropertyValue("--font-mono-source")).toBe("");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("font save failed");
  });

  it("stored family lists open in the family category, not upload mode", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ codeFontFamily: '"Consolas", monospace', codeFontFile: "/tmp/remembered.ttf" });
    expect(row("codeFontFamily").textContent).toContain(i18n.t("settings.fontCustomFamily"));
    expect(row("codeFontFamily").querySelector("input")?.value).toBe('"Consolas", monospace');
    expect(fileButton("codeFontFamily").getAttribute("disabled")).not.toBeNull();
    expect(readFontFile).not.toHaveBeenCalled();
    await selectOption("codeFontFamily", i18n.t("settings.fontCustom"));
    await flush();
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({ codeFontFamily: "custom" }));
    expect(readFontFile).toHaveBeenCalledWith("/tmp/remembered.ttf");
    expect(row("codeFontFamily").querySelector("input")?.disabled).toBe(true);
  });

  it("自定义 shows a file picker; picking a font applies and persists it", async () => {
    await selectOption("fontFamily", i18n.t("settings.fontCustom"));
    expect(row("fontFamily").textContent).toContain(i18n.t("settings.fontChooseFile"));
    expect(updateAppSettings).not.toHaveBeenCalled();

    pickFile.mockResolvedValue("/Users/me/Fonts/LXGWWenKai.ttf");
    await press(fileButton("fontFamily"));
    await flush();

    expect(pickFile).toHaveBeenCalledWith(
      i18n.t("settings.fontPickTitle"),
      expect.arrayContaining([
        expect.objectContaining({ extensions: ["ttf", "otf", "ttc", "woff", "woff2"] }),
      ]),
    );
    expect(readFontFile).toHaveBeenCalledWith("/Users/me/Fonts/LXGWWenKai.ttf");
    expect(updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ fontFamily: "custom", fontFile: "/Users/me/Fonts/LXGWWenKai.ttf" }),
    );
    expect(document.documentElement.style.getPropertyValue("--font-inter")).toContain(
      `"${CUSTOM_UI_FONT_FAMILY}"`,
    );
    // The picker now shows the uploaded file instead of the prompt.
    expect(row("fontFamily").textContent).toContain("LXGWWenKai.ttf");
    expect([...registeredFaces].some((face) => face.family === CUSTOM_UI_FONT_FAMILY)).toBe(true);
  });

  it("a cancelled dialog keeps the picker and leaves settings untouched", async () => {
    await selectOption("codeFontFamily", i18n.t("settings.fontCustom"));
    pickFile.mockResolvedValue(null);
    await press(fileButton("codeFontFamily"));
    await flush();
    expect(readFontFile).not.toHaveBeenCalled();
    expect(updateAppSettings).not.toHaveBeenCalled();
    expect(row("codeFontFamily").textContent).toContain(i18n.t("settings.fontChooseFile"));
  });

  it("an unreadable file reports the localized error and keeps the old mode", async () => {
    await selectOption("fontFamily", i18n.t("settings.fontCustom"));
    pickFile.mockResolvedValue("/tmp/not-really-a-font.bin");
    readFontFile.mockRejectedValueOnce("font.err.unsupported");
    await press(fileButton("fontFamily"));
    await flush();

    const alert = document.querySelector('[role="alert"]');
    expect(alert?.textContent).toContain(i18n.t("settings.fontErrUnsupported"));
    expect(updateAppSettings).not.toHaveBeenCalled();
    expect(document.documentElement.style.getPropertyValue("--font-inter")).toBe("");
    expect(row("fontFamily").textContent).toContain(i18n.t("settings.fontChooseFile"));
  });

  it("returning to 自定义 re-applies the remembered file without a new pick", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ fontFile: "/Users/me/Fonts/Remembered.otf" });

    await selectOption("fontFamily", i18n.t("settings.fontCustom"));
    await flush();

    expect(pickFile).not.toHaveBeenCalled();
    expect(readFontFile).toHaveBeenCalledWith("/Users/me/Fonts/Remembered.otf");
    expect(updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ fontFamily: "custom" }),
    );
    expect(row("fontFamily").textContent).toContain("Remembered.otf");
  });

  it("shows a stored uploaded file name in custom mode", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ fontFamily: "custom", fontFile: "/Users/me/Fonts/Already On.ttf" });
    expect(row("fontFamily").textContent).toContain("Already On.ttf");
    expect(row("fontFamily").textContent).toContain(i18n.t("settings.fontCustom"));
  });

  it("switching back to 系统默认 clears the custom stack and persists the default", async () => {
    await act(async () => root.unmount());
    container.remove();
    await mount({ codeFontFamily: "custom", codeFontFile: "/tmp/MyCode.ttf" });
    // The row opens in custom mode with the remembered file…
    expect(row("codeFontFamily").textContent).toContain("MyCode.ttf");
    // …and the merged 系统默认 option drops the custom stack again.
    await selectOption("codeFontFamily", i18n.t("settings.fontDefault"));
    expect(updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ codeFontFamily: "" }),
    );
    expect(document.documentElement.style.getPropertyValue("--font-mono-source")).toBe("");
  });

  it("zoom select writes the shared zoom storage the status bar reads", async () => {
    await selectOption("uiZoom", "120%");
    expect(readZoomPct()).toBe(120);
  });

  it("宽幕布 switch drives the chat column and persists the app setting", async () => {
    const toggle = row("chatWideLayout").querySelector<HTMLElement>('input[type="checkbox"]');
    expect(toggle).not.toBeNull();
    expect(useChatStore.getState().wideLayout).toBe(false);

    await press(toggle!);
    expect(useChatStore.getState().wideLayout).toBe(true);
    expect(updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ chatWideLayout: true }),
    );

    await press(toggle!);
    expect(useChatStore.getState().wideLayout).toBe(false);
    expect(updateAppSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ chatWideLayout: false }),
    );
  });

  const switchInput = (name: string) =>
    row(name).querySelector<HTMLInputElement>('input[type="checkbox"]')!;

  it("restores the saved reply preference after a failed write, including after remount", async () => {
    updateAppSettings.mockRejectedValueOnce(new Error("write failed"));
    await press(switchInput("alwaysShowReplyDetails"));
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("write failed");
    expect(switchInput("alwaysShowReplyDetails").checked).toBe(false);
    await act(async () => root.unmount());
    container.remove();
    await mount();
    expect(switchInput("alwaysShowReplyDetails").checked).toBe(false);
    expect(useChatStore.getState().alwaysShowReplyDetails).toBe(false);
  });

  it("uses the saved value if native validation reports a warning after writing", async () => {
    updateAppSettings.mockImplementationOnce(async () => {
      getAppSettings.mockResolvedValue({ ...SETTINGS, alwaysShowReplyDetails: true });
      throw new Error("validation warning");
    });
    await press(switchInput("alwaysShowReplyDetails"));
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("validation warning");
    expect(switchInput("alwaysShowReplyDetails").checked).toBe(true);
    expect(useChatStore.getState().alwaysShowReplyDetails).toBe(true);
  });

  it("keeps a newer toggle while a previous write reports a late warning", async () => {
    const first = Promise.withResolvers<null>();
    const second = Promise.withResolvers<null>();
    updateAppSettings.mockImplementationOnce(() => first.promise).mockImplementationOnce(() => second.promise);
    await press(switchInput("alwaysShowReplyDetails"));
    await press(switchInput("alwaysShowReplyDetails"));
    getAppSettings.mockResolvedValue({ ...SETTINGS, alwaysShowReplyDetails: true });
    first.reject(new Error("late warning"));
    await flush();
    const checked = switchInput("alwaysShowReplyDetails").checked;
    const chat = useChatStore.getState().alwaysShowReplyDetails;
    second.resolve(null);
    await flush();
    expect(checked).toBe(false);
    expect(chat).toBe(false);
    expect(updateAppSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ alwaysShowReplyDetails: false }),
    );
  });

  it("serializes overlapping switches without reverting the newer choice on screen", async () => {
    const first = Promise.withResolvers<null>();
    const second = Promise.withResolvers<null>();
    updateAppSettings.mockImplementationOnce(() => first.promise).mockImplementationOnce(() => second.promise);
    await press(switchInput("alwaysShowReplyDetails"));
    await press(switchInput("thinkingAutoCollapse"));
    expect(switchInput("thinkingAutoCollapse").checked).toBe(false);
    const pending = updateAppSettings.mock.calls.length;
    getAppSettings.mockResolvedValue({ ...SETTINGS, alwaysShowReplyDetails: true });
    first.resolve(null);
    await flush();
    const thinkingWhileSaving = switchInput("thinkingAutoCollapse").checked;
    second.resolve(null);
    await flush();
    expect(pending).toBe(1);
    expect(thinkingWhileSaving).toBe(false);
    expect(updateAppSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ alwaysShowReplyDetails: true, thinkingAutoCollapse: false }),
    );
    expect(switchInput("alwaysShowReplyDetails").checked).toBe(true);
    expect(useChatStore.getState().alwaysShowReplyDetails).toBe(true);
  });

  it("thinking default collapse is off for existing settings and persists independently", async () => {
    expect(switchInput("thinkingDefaultCollapsed").checked).toBe(false);
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(false);
    await press(switchInput("thinkingDefaultCollapsed"));
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(true);
    expect(switchInput("thinkingAutoCollapse").checked).toBe(true);
    expect(updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ thinkingDefaultCollapsed: true, thinkingAutoCollapse: true }),
    );
    await press(switchInput("thinkingDefaultCollapsed"));
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(false);
    expect(updateAppSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ thinkingDefaultCollapsed: false, thinkingAutoCollapse: true }),
    );
  });

  it("restores the saved thinking preference after a failed write", async () => {
    updateAppSettings.mockRejectedValueOnce(new Error("write failed"));
    await press(switchInput("thinkingDefaultCollapsed"));
    expect(switchInput("thinkingDefaultCollapsed").checked).toBe(false);
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(false);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("write failed");
  });

  it("keeps the latest thinking choice across a late warning and a failed end-fold save", async () => {
    const first = Promise.withResolvers<null>();
    updateAppSettings.mockImplementationOnce(() => first.promise);
    await press(switchInput("thinkingDefaultCollapsed"));
    await press(switchInput("thinkingDefaultCollapsed"));
    getAppSettings.mockResolvedValue({ ...SETTINGS, thinkingDefaultCollapsed: true });
    first.reject(new Error("committed with warning"));
    await flush();
    expect(updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({ thinkingDefaultCollapsed: false }));
    expect(switchInput("thinkingDefaultCollapsed").checked).toBe(false);
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(false);

    getAppSettings.mockResolvedValue({ ...SETTINGS, thinkingDefaultCollapsed: false });
    updateAppSettings.mockRejectedValueOnce(new Error("write failed"));
    await press(switchInput("thinkingAutoCollapse"));
    expect(switchInput("thinkingAutoCollapse").checked).toBe(true);
    expect(useChatStore.getState().thinkingAutoCollapse).toBe(true);
    expect(useChatStore.getState().thinkingDefaultCollapsed).toBe(false);
  });

  it("始终显示回复明细 switch updates the chat store and persists the app setting", async () => {
    const toggle = row("alwaysShowReplyDetails").querySelector<HTMLElement>(
      'input[type="checkbox"]',
    );
    expect(toggle).not.toBeNull();
    expect(useChatStore.getState().alwaysShowReplyDetails).toBe(false);

    await press(toggle!);
    expect(useChatStore.getState().alwaysShowReplyDetails).toBe(true);
    expect(updateAppSettings).toHaveBeenCalledWith(
      expect.objectContaining({ alwaysShowReplyDetails: true }),
    );

    await press(toggle!);
    expect(useChatStore.getState().alwaysShowReplyDetails).toBe(false);
    expect(updateAppSettings).toHaveBeenLastCalledWith(
      expect.objectContaining({ alwaysShowReplyDetails: false }),
    );
  });
});
