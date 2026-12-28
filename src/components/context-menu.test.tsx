import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ContextMenu } from "./context-menu";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("ContextMenu", () => {
  let root: Root;
  const onSelect = vi.fn();

  beforeEach(() => {
    root = createRoot(document.createElement("div"));
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 220, 90));
  });
  afterEach(() => {
    act(() => root.unmount());
    vi.restoreAllMocks();
  });

  function renderMenu(x: number, y: number, onClose = vi.fn()) {
    act(() => root.render(
      <ContextMenu
        x={x}
        y={y}
        ariaLabel="Files"
        entries={[{ id: "new", icon: null, label: "New", onSelect }]}
        onClose={onClose}
      />,
    ));
    return document.body.querySelector<HTMLElement>('[role="menu"]')!;
  }

  it("clamps the measured menu to a margin at each corner", () => {
    const { innerWidth: w, innerHeight: h } = window;
    for (const x of [0, w]) {
      for (const y of [0, h]) {
        const menu = renderMenu(x, y);
        expect(parseFloat(menu.style.left)).toBe(x === 0 ? 8 : w - 220 - 8);
        expect(parseFloat(menu.style.top)).toBe(y === 0 ? 8 : h - 90 - 8);
      }
    }
  });

  it("dismisses once per outside press and Escape using the latest handler until unmounted", () => {
    const previous = vi.fn();
    const current = vi.fn();
    renderMenu(20, 30, previous);
    const menu = renderMenu(20, 30, current);
    const outside = () => document.body.dispatchEvent(new MouseEvent("pointerdown", { bubbles: true }));
    const escape = () => window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    menu.querySelector("button")!.dispatchEvent(new MouseEvent("pointerdown", { bubbles: true }));
    expect(current).not.toHaveBeenCalled();
    outside();
    expect(current).toHaveBeenCalledTimes(1);
    escape();
    expect(current).toHaveBeenCalledTimes(2);
    act(() => root.render(null));
    outside();
    escape();
    expect(current).toHaveBeenCalledTimes(2);
    expect(previous).not.toHaveBeenCalled();
  });
});
