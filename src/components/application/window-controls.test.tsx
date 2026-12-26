import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { WindowControls, WindowsCaptionControls } from "./window-controls";

const win = vi.hoisted(() => ({
  isMaximized: vi.fn(async () => false),
  onResized: vi.fn(async (_refresh: () => void) => vi.fn()),
  close: vi.fn(),
  minimize: vi.fn(),
  toggleMaximize: vi.fn(),
}));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => win }));
vi.mock("@/lib/platform", () => ({ isWeb: false }));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

describe.each([
  ["integrated", WindowsCaptionControls],
  ["mac", WindowControls],
] as const)("%s captions", (_mode, Controls) => {
  let host: HTMLDivElement;
  let root: Root;
  const originalLanguage = i18n.language;

  beforeEach(() => {
    vi.clearAllMocks();
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    await i18n.changeLanguage(originalLanguage);
  });

  it("ignores a slow initial maximization read after a resize has already reported restore", async () => {
    await i18n.changeLanguage("en");
    const initial = Promise.withResolvers<boolean>();
    win.isMaximized.mockReturnValueOnce(initial.promise).mockResolvedValueOnce(true);
    await act(async () => root.render(<Controls />));
    await act(async () => win.onResized.mock.calls[0][0]());
    await act(async () => initial.resolve(false));
    expect(host.querySelector('[aria-label="Restore"]')).not.toBeNull();
  });

  it("ignores a resize queued after unmount and releases the late subscription", async () => {
    const pending = Promise.withResolvers<ReturnType<typeof vi.fn>>();
    const stop = vi.fn();
    win.onResized.mockReturnValueOnce(pending.promise);
    await act(async () => root.render(<Controls />));
    const refresh = win.onResized.mock.calls[0][0];
    await act(async () => root.render(null));
    await act(async () => {
      refresh();
      pending.resolve(stop);
    });
    expect(stop).toHaveBeenCalledTimes(1);
    expect(win.isMaximized).not.toHaveBeenCalled();
  });

  it.each([
    ["en", "Minimize", "Maximize", "Restore", "Close"],
    ["zh", "最小化", "最大化", "还原", "关闭"],
    ["ko", "최소화", "최대화", "이전 크기로", "닫기"],
  ])("keeps %s titles and accessible names in sync on resize", async (lang, min, max, restore, close) => {
    await i18n.changeLanguage(lang);
    await act(async () => root.render(<Controls />));
    const buttons = [...host.querySelectorAll("button")];
    expect(buttons).toHaveLength(3);
    const check = (label: string) => {
      const button = buttons.find((item) => item.getAttribute("aria-label") === label);
      expect(button?.title).toBe(label);
      return button!;
    };
    check(min).click();
    check(max).click();
    check(close).click();
    expect(win.minimize).toHaveBeenCalledTimes(1);
    expect(win.toggleMaximize).toHaveBeenCalledTimes(1);
    expect(win.close).toHaveBeenCalledTimes(1);
    win.isMaximized.mockResolvedValueOnce(true);
    const refresh = win.onResized.mock.calls[0][0];
    await act(async () => refresh());
    check(restore).click();
    expect(win.toggleMaximize).toHaveBeenCalledTimes(2);
    await act(async () => refresh());
    check(max);
  });
});
