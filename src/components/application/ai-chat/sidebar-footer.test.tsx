import { act } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { node, platform, root } from "./ai-chat-sidebar-fixture";
import { SidebarFooter } from "./sidebar-chrome";
import { useChatStore } from "@/features/chat/store";
import { applyTheme, THEME_STORAGE_KEY } from "@/features/settings/theme";
import * as remoteControl from "@/hooks/use-remote-control";
import { ipc, type AppSettings } from "@/lib/ipc";

vi.mock("@/lib/transport", async (original) => ({
  ...(await original<typeof import("@/lib/transport")>()),
  invoke: vi.fn(async () => false),
  listen: vi.fn(async () => () => {}),
}));

const settings = { theme: "system", language: "ko" } as AppSettings;
const button = (key: string) => {
  const el = node.querySelector<HTMLButtonElement>(`button[aria-label="settings.${key}"]`);
  if (!el) throw new Error(`Missing footer action: ${key}`);
  return el;
};

beforeEach(() => {
  vi.spyOn(remoteControl, "useRemoteControl").mockReturnValue(false);
  vi.spyOn(ipc, "getAppSettings").mockResolvedValue(settings);
  vi.spyOn(ipc, "updateAppSettings").mockResolvedValue(undefined);
  vi.spyOn(ipc, "setWindowTheme").mockResolvedValue(undefined);
});

afterEach(async () => {
  platform.isWeb = true;
  await act(async () => document.documentElement.classList.remove("dark"));
});

it("keeps Settings and the remote indicator separate from the theme action", async () => {
  platform.isWeb = false;
  vi.mocked(remoteControl.useRemoteControl).mockReturnValue(true);
  const onOpenSettings = vi.fn();
  await act(async () => root.render(<SidebarFooter onOpenSettings={onOpenSettings} />));
  expect(node.textContent).toContain("settings.webRemoteActive");
  act(() => button("title").click());
  expect(onOpenSettings).toHaveBeenCalledTimes(1);
  expect(ipc.getAppSettings).not.toHaveBeenCalled();
  expect(button("switchToDark").title).toBe("settings.switchToDark");
  await act(async () => button("switchToDark").click());
  expect(onOpenSettings).toHaveBeenCalledTimes(1);
  expect(ipc.updateAppSettings).toHaveBeenCalledWith({ ...settings, theme: "dark" });
  expect(ipc.setWindowTheme).toHaveBeenCalledWith("dark");
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe("dark");
  expect(button("switchToLight").querySelector(".lucide-sun")).toBeTruthy();
});

it("follows the painted theme and switches from system dark to explicit light on the web", async () => {
  await act(async () => root.render(<SidebarFooter />));
  expect(button("switchToDark").querySelector(".lucide-moon")).toBeTruthy();
  await act(async () => applyTheme("dark", { syncNative: false }));
  expect(ipc.updateAppSettings).not.toHaveBeenCalled();
  await act(async () => button("switchToLight").click());
  expect(ipc.updateAppSettings).toHaveBeenCalledWith({ ...settings, theme: "light" });
  expect(ipc.setWindowTheme).not.toHaveBeenCalled();
  expect(document.documentElement.classList.contains("dark")).toBe(false);
  expect(button("switchToDark").title).toBe("settings.switchToDark");
});

it("prevents repeat writes, retains the theme after failure and allows retry", async () => {
  const pending = Promise.withResolvers<void>();
  vi.mocked(ipc.updateAppSettings).mockReturnValueOnce(pending.promise);
  await act(async () => root.render(<SidebarFooter />));
  const toggle = button("switchToDark");
  await act(async () => toggle.click());
  expect(toggle.disabled).toBe(true);
  act(() => toggle.click());
  await act(async () => pending.reject(new Error("disk full")));
  expect(ipc.updateAppSettings).toHaveBeenCalledTimes(1);
  expect(useChatStore.getState().actionError).toContain("disk full");
  expect(document.documentElement.classList.contains("dark")).toBe(false);
  expect(toggle.disabled).toBe(false);
  await act(async () => toggle.click());
  expect(document.documentElement.classList.contains("dark")).toBe(true);
});

it("reconciles a write that committed with a warning", async () => {
  vi.mocked(ipc.getAppSettings).mockResolvedValueOnce(settings).mockResolvedValue({ ...settings, theme: "dark" });
  vi.mocked(ipc.updateAppSettings).mockRejectedValueOnce(new Error("settings warning"));
  await act(async () => root.render(<SidebarFooter />));
  await act(async () => button("switchToDark").click());
  expect(useChatStore.getState().actionError).toContain("settings warning");
  expect(document.documentElement.classList.contains("dark")).toBe(true);
});

it("reports both errors if the failed write cannot be verified", async () => {
  vi.mocked(ipc.getAppSettings).mockResolvedValueOnce(settings).mockRejectedValueOnce(new Error("read failed"));
  vi.mocked(ipc.updateAppSettings).mockRejectedValueOnce(new Error("write failed"));
  await act(async () => root.render(<SidebarFooter />));
  await act(async () => button("switchToDark").click());
  expect(useChatStore.getState().actionError).toContain("write failed");
  expect(useChatStore.getState().actionError).toContain("read failed");
  expect(button("switchToDark").disabled).toBe(false);
});
