import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CustomColorPicker } from "./custom-color-picker";

let root: Root;
let container: HTMLDivElement;
const onChange = vi.fn();
function render(value: string) {
  act(() => root.render(<CustomColorPicker value={value} onChange={onChange} />));
}

function step(key: string, slider = "Hue") {
  const target = container.querySelector('[aria-label="' + slider + '"]')!;
  act(() => {
    target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
  });
}

function submit(text: string) {
  const input = container.querySelector("input")!;
  act(() => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  act(() => {
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  });
}

beforeEach(() => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
  onChange.mockClear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  render("#ff0000");
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

describe("CustomColorPicker", () => {
  it("coalesces hue steps and preserves hue when a grey value echoes back", () => {
    render("#ffffff");
    step("ArrowRight");
    step("ArrowRight");
    act(() => { vi.advanceTimersToNextFrame(); });
    expect(onChange).toHaveBeenCalledExactlyOnceWith("#ffffff");
    render("#ffffff");
    expect(container.querySelector('[aria-label="Hue"]')!.getAttribute("aria-valuenow")).toBe("6");
  });

  it("drops an unfinished drag when an external preset replaces it", () => {
    const rail = container.querySelector<HTMLDivElement>('[aria-label="Hue"]')!;
    rail.setPointerCapture = vi.fn();
    rail.getBoundingClientRect = () => new DOMRect(0, 0, 120, 20);
    act(() => {
      rail.dispatchEvent(new MouseEvent("pointerdown", { clientX: 40, bubbles: true }));
    });
    expect(rail.getAttribute("aria-valuenow")).toBe("120");
    render("#0000ff");
    act(() => { vi.advanceTimersToNextFrame(); });
    expect(onChange).not.toHaveBeenCalled();
    expect(container.querySelector("input")!.value).toBe("#0000ff");
  });

  it("rejects an incomplete draft and lets a valid submission replace a scheduled step", () => {
    submit("#aa");
    expect(onChange).not.toHaveBeenCalled();
    expect(container.querySelector("input")!.value).toBe("#ff0000");
    step("ArrowLeft", "Saturation and brightness");
    submit("FF00AB");
    act(() => { vi.advanceTimersToNextFrame(); });
    expect(onChange).toHaveBeenCalledExactlyOnceWith("#ff00ab");
  });

  it("cancels the pending frame on unmount", () => {
    step("ArrowRight");
    act(() => root.render(null));
    act(() => { vi.advanceTimersToNextFrame(); });
    expect(onChange).not.toHaveBeenCalled();
  });
});
