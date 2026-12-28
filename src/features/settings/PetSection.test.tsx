import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import "@/lib/i18n";
import { PetSection } from "./PetSection";

const ipc = vi.hoisted(() => ({
  getAppSettings: vi.fn(),
  refreshAppSettings: vi.fn(),
  updateAppSettings: vi.fn(),
  setPetVisible: vi.fn(),
  listPets: vi.fn(),
}));
vi.mock("@/lib/ipc", () => ({ ipc }));

it("a failed pet toggle retains the stored value, releases controls and never opens a window", async () => {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const settings = { petId: "otter", petEnabled: false };
  ipc.getAppSettings.mockResolvedValue(settings);
  ipc.refreshAppSettings.mockResolvedValue({ ...settings, theme: "dark" });
  ipc.listPets.mockResolvedValue([{ id: "otter", displayName: "Otter" }]);
  ipc.updateAppSettings.mockRejectedValue(new Error("read-only"));
  try {
    await act(async () => root.render(<PetSection />));
    const toggle = container.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(toggle.checked).toBe(false);
    await act(async () => toggle.click());
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("read-only");
    expect(toggle.checked).toBe(false);
    expect(toggle.disabled).toBe(false);
    expect(ipc.updateAppSettings).toHaveBeenCalledWith({ ...settings, theme: "dark", petEnabled: true });
    expect(ipc.setPetVisible).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  }
});
