import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import type { AppSettings } from "@/lib/ipc";
import { GeneralSection } from "./GeneralSection";
import {
  needsWindowControls,
  needsWindowsCaptionControls,
  useTitlebarStyle,
  type TitlebarStyle,
} from "./titlebar";

const { platform, ipc } = vi.hoisted(() => ({
  platform: { IS_WINDOWS: true, isWeb: false, setWebviewZoom: vi.fn(), pickFile: vi.fn() },
  ipc: {
    getAppSettings: vi.fn<() => Promise<AppSettings>>(),
    refreshAppSettings: vi.fn<() => Promise<AppSettings>>(),
    updateAppSettings: vi.fn<(settings: AppSettings) => Promise<void>>(),
    restartApp: vi.fn<() => Promise<void>>(),
  },
}));
vi.mock("@/lib/platform", () => platform);
vi.mock("@/lib/ipc", () => ({ ipc }));

let saved: AppSettings;
let container: HTMLDivElement;
let root: Root;

function startup(mode: TitlebarStyle) {
  Object.defineProperty(window, "__CCGUI_APPLIED_TITLEBAR__", { value: mode, configurable: true });
}

function Chrome() {
  const mode = useTitlebarStyle();
  const controls = needsWindowControls(mode) ? "mac" : needsWindowsCaptionControls(mode) ? "win" : "none";
  return <output data-chrome>{mode}/{controls}</output>;
}

function chrome() {
  return container.querySelector("[data-chrome]")?.textContent;
}

async function openGeneral() {
  await act(async () => root.render(<><Chrome /><GeneralSection /></>));
}

function buttons() {
  const [select, restart] = container.querySelectorAll<HTMLButtonElement>('[data-setting-anchor="titlebar"] button');
  return { select, restart };
}

async function press(element: Element) {
  await act(async () => {
    for (const type of ["pointerdown", "mousedown", "mouseup", "click"]) {
      element.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true }));
    }
  });
}

async function choose(mode: TitlebarStyle) {
  await press(buttons().select);
  const option = document.querySelector(`[role="option"][data-key="${mode}"]`);
  if (!option) throw new Error(`Missing titlebar option: ${mode}`);
  await press(option);
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  // jsdom lacks CSS.escape, which react-aria uses to locate a selected option.
  if (!window.CSS?.escape) vi.stubGlobal("CSS", { ...window.CSS, escape: (key: string) => key });
  platform.IS_WINDOWS = true;
  platform.isWeb = false;
  saved = {
    titlebar: "integrated", theme: "light", language: "en", sidebarThreadLimit: 5,
    composerSendShortcut: "enter", fontFamily: "", codeFontFamily: "",
    uiFontSize: 16, contentFontSize: 14, codeFontSize: 13, uiFontWeight: "standard",
  } as AppSettings;
  ipc.getAppSettings.mockImplementation(async () => saved);
  ipc.refreshAppSettings.mockImplementation(async () => saved);
  ipc.updateAppSettings.mockImplementation(async (next) => { saved = next; });
  ipc.restartApp.mockResolvedValue(undefined);
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  Reflect.deleteProperty(window, "__CCGUI_APPLIED_TITLEBAR__");
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

describe("applied titlebar", () => {
  it.each([
    ["native", "none"],
    ["integrated", "win"],
    ["mac", "mac"],
  ] as const)("renders %s controls without reading preferences", async (mode, controls) => {
    startup(mode);
    await act(async () => root.render(<Chrome />));
    expect(chrome()).toBe(`${mode}/${controls}`);
    expect(ipc.getAppSettings).not.toHaveBeenCalled();
  });

  it.each([[true, true], [false, false]])("uses native chrome on web or non-Windows (%s, %s)", async (windows, web) => {
    platform.IS_WINDOWS = windows;
    platform.isWeb = web;
    startup("mac");
    await openGeneral();
    expect(chrome()).toBe("native/none");
    expect(needsWindowControls("mac")).toBe(false);
    expect(needsWindowsCaptionControls("integrated")).toBe(false);
    expect(buttons().restart).toBeUndefined();
  });

  it("uses the integrated default for a missing snapshot and unknown preference", async () => {
    saved.titlebar = "unsupported";
    await openGeneral();
    expect(chrome()).toBe("integrated/win");
    expect(buttons().select.textContent).toContain(i18n.t("settings.titlebarIntegrated"));
    expect(buttons().restart.disabled).toBe(true);
  });

  it("keeps Native → Integrated restartable after leaving and reopening General", async () => {
    startup("native");
    saved.titlebar = "native";
    await openGeneral();
    expect(buttons().restart.disabled).toBe(true);
    await choose("integrated");
    expect(saved.titlebar).toBe("integrated");
    await act(async () => root.render(null));
    await openGeneral();
    expect(chrome()).toBe("native/none");
    expect(buttons().restart.disabled).toBe(false);
    await press(buttons().restart);
    expect(ipc.restartApp).toHaveBeenCalledTimes(1);
  });

  it.each([["integrated", "mac"], ["mac", "integrated"]] as const)(
    "keeps %s controls while saving %s and disables restart on revert",
    async (mode, next) => {
      startup(mode);
      saved.titlebar = mode;
      await openGeneral();
      await choose(next);
      expect(buttons().restart.disabled).toBe(false);
      expect(chrome()).toBe(mode === "mac" ? "mac/mac" : "integrated/win");
      await choose(mode);
      expect(saved.titlebar).toBe(mode);
      expect(buttons().restart.disabled).toBe(true);
    },
  );

  it("waits for a pending revert before deciding whether to restart", async () => {
    startup("native");
    await openGeneral();
    const revert = Promise.withResolvers<void>();
    ipc.updateAppSettings.mockImplementationOnce(async (next) => {
      await revert.promise;
      saved = next;
    });
    try {
      await choose("native");
      expect(buttons().restart.disabled).toBe(false);
      await press(buttons().restart);
      expect(ipc.restartApp).not.toHaveBeenCalled();
    } finally {
      await act(async () => revert.resolve());
    }
    expect(buttons().restart.disabled).toBe(true);
    expect(ipc.restartApp).not.toHaveBeenCalled();
  });

  it("includes a revert queued while Restart Now is waiting for an earlier save", async () => {
    startup("native");
    await openGeneral();
    const saving = Promise.withResolvers<void>();
    const reverting = Promise.withResolvers<void>();
    ipc.updateAppSettings.mockImplementationOnce(async (next) => {
      await saving.promise;
      saved = next;
    }).mockImplementationOnce(async (next) => {
      await reverting.promise;
      saved = next;
    });
    try {
      await choose("mac");
      await press(buttons().restart);
      await choose("native");
      await act(async () => saving.resolve());
      expect(ipc.restartApp).not.toHaveBeenCalled();
    } finally {
      await act(async () => { saving.resolve(); reverting.resolve(); });
    }
    expect(buttons().restart.disabled).toBe(true);
    expect(ipc.restartApp).not.toHaveBeenCalled();
  });

  it("checks the queue again if a revert joins during the final restart read", async () => {
    startup("native");
    await openGeneral();
    const read = Promise.withResolvers<AppSettings>();
    const stale = saved;
    ipc.getAppSettings.mockReturnValueOnce(read.promise);
    await press(buttons().restart);
    await choose("native");
    await act(async () => read.resolve(stale));
    expect(saved.titlebar).toBe("native");
    expect(ipc.restartApp).not.toHaveBeenCalled();
  });

  it("rolls back a failed write but recognizes a committed write with a warning", async () => {
    startup("integrated");
    await openGeneral();
    ipc.updateAppSettings.mockRejectedValueOnce(new Error("write failed"));
    await choose("mac");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("write failed");
    expect(buttons().select.textContent).toContain(i18n.t("settings.titlebarIntegrated"));
    expect(buttons().restart.disabled).toBe(true);
    ipc.updateAppSettings.mockImplementationOnce(async (next) => {
      saved = next;
      throw new Error("committed with warning");
    });
    await choose("mac");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("committed with warning");
    expect(buttons().restart.disabled).toBe(false);
  });

  it("keeps the latest selection during rapid writes and restores the last success on failure", async () => {
    startup("integrated");
    await openGeneral();
    const first = Promise.withResolvers<void>();
    const last = Promise.withResolvers<void>();
    ipc.updateAppSettings.mockImplementationOnce(async (next) => {
      await first.promise;
      saved = next;
    }).mockImplementationOnce(() => last.promise);
    try {
      await choose("mac");
      await choose("native");
      expect(ipc.updateAppSettings).toHaveBeenCalledTimes(1);
      expect(buttons().restart.disabled).toBe(true);
      await act(async () => first.resolve());
      expect(buttons().select.textContent).toContain(i18n.t("settings.titlebarNative"));
      expect(buttons().restart.disabled).toBe(false);
      await act(async () => last.reject(new Error("second write failed")));
      expect(buttons().select.textContent).toContain(i18n.t("settings.titlebarMac"));
      expect(buttons().restart.disabled).toBe(false);
    } finally {
      await act(async () => { first.resolve(); last.resolve(); });
    }
  });
});
