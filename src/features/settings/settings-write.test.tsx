import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import "@/lib/i18n";
import { ShortcutsSection } from "../shortcuts/ShortcutsSection";
import { useGeneralSettings } from "./useGeneralSettings";

const ipc = vi.hoisted(() => ({ getAppSettings: vi.fn(), updateAppSettings: vi.fn() }));
vi.mock("@/lib/ipc", () => ({ ipc }));
vi.mock("@/features/chat/store", () => ({
  useChatStore: { getState: () => ({ setThreadLimit: vi.fn() }) },
}));
vi.mock("@/lib/notifications", () => ({}));

function ThreadLimit() {
  const { appearance } = useGeneralSettings();
  return (
    <>
      <button id="edit" onClick={() => appearance.onThreadLimitChange("25")} />
      <button id="save" onClick={appearance.onThreadLimitCommit} />
    </>
  );
}

it("preserves an in-flight General edit when the shortcut editor saves a full snapshot", async () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  const pending = Promise.withResolvers<void>();
  const settings = { theme: "light", sidebarThreadLimit: 8 };
  ipc.getAppSettings.mockResolvedValue(settings);
  ipc.updateAppSettings.mockReturnValueOnce(pending.promise);
  try {
    await act(async () => root.render(<><ThreadLimit /><ShortcutsSection /></>));
    act(() => container.querySelector<HTMLButtonElement>("#edit")!.click());
    await act(async () => container.querySelector<HTMLButtonElement>("#save")!.click());
    expect(ipc.updateAppSettings).toHaveBeenCalledWith({ ...settings, sidebarThreadLimit: 25 });

    const record = container.querySelector<HTMLButtonElement>(
      '[data-setting-anchor="newSession"] button[title]:last-child',
    )!;
    act(() => record.focus());
    await act(async () => {
      record.dispatchEvent(new KeyboardEvent("keydown", { key: "Backspace", bubbles: true }));
    });
    const writesBeforeCompletion = ipc.updateAppSettings.mock.calls.length;
    ipc.getAppSettings.mockResolvedValue({ ...settings, sidebarThreadLimit: 25 });
    await act(async () => pending.resolve());
    expect(writesBeforeCompletion).toBe(1);
    expect(ipc.updateAppSettings).toHaveBeenLastCalledWith({
      ...settings, sidebarThreadLimit: 25, newSessionShortcut: "",
    });
  } finally {
    pending.resolve();
    act(() => root.unmount());
    container.remove();
  }
});
