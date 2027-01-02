import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { Select, SelectItem } from "./select";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

async function press(key: string) {
  await act(async () => {
    for (const type of ["keydown", "keyup"]) {
      document.activeElement!.dispatchEvent(new KeyboardEvent(type, { key, bubbles: true, cancelable: true }));
    }
  });
}

it.each([
  { label: "已选 A 组", selectedKey: "a", disabled: false },
  { label: "尚未选择", selectedKey: null, disabled: false },
  { label: "原选项被禁用", selectedKey: "a", disabled: true },
])("$label，取消浏览后在收起动画内重开，焦点与首次打开一致", async ({ selectedKey, disabled }) => {
  // jsdom lacks CSS.escape. The option keys here are simple ASCII identifiers.
  vi.stubGlobal("CSS", { escape: String });
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  const onChange = vi.fn();
  try {
    await act(async () => root.render(
      <Select aria-label="项目分组" selectedKey={selectedKey} onSelectionChange={onChange}>
        <SelectItem id="none">未分组</SelectItem>
        <SelectItem id="a" isDisabled={disabled}>A 组</SelectItem>
        <SelectItem id="b">B 组</SelectItem>
      </Select>,
    ));
    const trigger = container.querySelector<HTMLButtonElement>("button")!;
    const open = async () => {
      await act(async () => {
        trigger.focus();
        trigger.click();
      });
      // React Aria defers autofocus after virtual (programmatic) clicks.
      act(() => { vi.advanceTimersToNextFrame(); });
    };
    await open();
    const list = document.querySelector<HTMLElement>('[role="listbox"]')!;
    const initialFocus = document.activeElement!.textContent;
    expect(list.contains(document.activeElement)).toBe(true);
    if (selectedKey && !disabled) expect(initialFocus).toBe("A 组");
    await press("End");
    expect(document.activeElement!.textContent).toBe("B 组");
    expect(document.activeElement!.getAttribute("aria-selected")).toBe("false");

    // Reopen the same popover before the exit transition has finished.
    const { promise: finished, resolve } = Promise.withResolvers<void>();
    Object.defineProperty(list.closest("[data-trigger]")!, "getAnimations", {
      value: () => [{ finished }],
    });
    await press("Escape");
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    expect(list.closest("[data-exiting]")).not.toBeNull();
    await open();
    await act(async () => resolve());
    const reopened = document.querySelector('[role="listbox"]')!;
    expect(reopened.contains(document.activeElement)).toBe(true);
    expect(document.activeElement!.textContent).toBe(initialFocus);
    await press(selectedKey && !disabled ? "Enter" : "Escape");
    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    expect(onChange).not.toHaveBeenCalled();
  } finally {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});
