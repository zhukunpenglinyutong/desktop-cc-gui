import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ShortcutsSection } from "./ShortcutsSection";
import { isMacPlatform } from "./shortcuts";

const ipc = vi.hoisted(() => ({ getAppSettings: vi.fn(), updateAppSettings: vi.fn() }));
vi.mock("@/lib/ipc", () => ({ ipc }));

let container: HTMLDivElement;
let root: Root;
function row() {
  return container.querySelector('[data-setting-anchor="newSession"]')!;
}

async function record(key: string, modifiers: KeyboardEventInit = {}) {
  const button = row().querySelector<HTMLButtonElement>("button[title]:last-child")!;
  act(() => button.focus());
  const event = new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...modifiers });
  await act(async () => {
    button.dispatchEvent(event);
  });
  return event.defaultPrevented;
}

beforeEach(async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  await i18n.changeLanguage("zh");
  ipc.getAppSettings.mockReset().mockResolvedValue({ theme: "light" });
  ipc.updateAppSettings.mockReset().mockResolvedValue(null);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root.render(<ShortcutsSection />));
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("ShortcutsSection", () => {
  it("preserves tab navigation, allows escape and blocks a conflicting shortcut", async () => {
    expect(await record("Tab")).toBe(false);
    expect(await record("Escape")).toBe(true);
    await record("k", isMacPlatform() ? { metaKey: true } : { ctrlKey: true });
    expect(row().textContent).toContain(i18n.t("shortcuts.actions.commandPalette"));
    expect(ipc.updateAppSettings).not.toHaveBeenCalled();
  });

  it("keeps clearing different from resetting and uses a fresh snapshot both times", async () => {
    ipc.getAppSettings.mockResolvedValueOnce({ theme: "dark" });
    await record("Backspace");
    expect(ipc.updateAppSettings).toHaveBeenCalledWith({ theme: "dark", newSessionShortcut: "" });
    expect(row().textContent).toContain(i18n.t("shortcuts.notSet"));
    await act(async () => row().querySelector<HTMLButtonElement>("button[aria-label]")!.click());
    expect(ipc.updateAppSettings).toHaveBeenLastCalledWith({ theme: "light", newSessionShortcut: "cmd+n" });
  });

  it("waits for the previous write before checking the next key or resetting the full list", async () => {
    let release!: () => void;
    ipc.updateAppSettings.mockImplementationOnce(() => new Promise<void>((resolve) => { release = resolve; }));
    await record("j", { altKey: true });
    await record("u", { altKey: true });
    expect(ipc.getAppSettings).toHaveBeenCalledTimes(2);
    expect(ipc.updateAppSettings).toHaveBeenCalledTimes(1);
    ipc.getAppSettings.mockResolvedValue({ theme: "dark", newSessionShortcut: "alt+j" });
    await act(async () => release());
    expect(ipc.updateAppSettings).toHaveBeenLastCalledWith({ theme: "dark", newSessionShortcut: "alt+u" });
    await act(async () => container.querySelector("button")!.click());
    expect(ipc.updateAppSettings).toHaveBeenLastCalledWith(expect.objectContaining({
      theme: "dark", newSessionShortcut: "cmd+n", commandPaletteShortcut: "cmd+k",
    }));
  });

  it("checks for conflicts against the latest settings before overwriting another binding", async () => {
    ipc.getAppSettings.mockResolvedValueOnce({ commandPaletteShortcut: "alt+j" });
    await record("j", { altKey: true });
    expect(row().textContent).toContain(i18n.t("shortcuts.actions.commandPalette"));
    expect(ipc.updateAppSettings).not.toHaveBeenCalled();
  });
});
