import { act, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useResizableComposer } from "./use-resizable-composer";

let root: Root;
let host: HTMLDivElement;
let size: ReturnType<typeof useResizableComposer>;

function Harness() {
  const editableRef = useRef<HTMLDivElement>(null);
  size = useResizableComposer({ editableRef });
  return <div ref={editableRef} {...size.getHandleProps()} />;
}

function pointer(type: string, y: number, id = 1) {
  const event = new MouseEvent(type, { bubbles: true, cancelable: true, clientY: y });
  Object.defineProperty(event, "pointerId", { value: id });
  act(() => { host.firstElementChild!.dispatchEvent(event); });
}

function advance(ms: number) {
  act(() => { vi.advanceTimersByTime(ms); });
}

function mount(height = 66, collapsed = false) {
  localStorage.setItem("composer:size-v1", JSON.stringify({ wrapperHeightPx: height, isCollapsed: collapsed }));
  act(() => root.render(<Harness />));
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  vi.stubGlobal("innerHeight", 1000);
  document.body.style.cursor = "pointer";
  document.body.style.userSelect = "text";
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
  localStorage.removeItem("composer:size-v1");
  document.body.style.cursor = "";
  document.body.style.userSelect = "";
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("composer resizing", () => {
  it("requires the whole hold and cancels at the near side of each threshold", () => {
    mount();
    // Flush jsdom's pending storage event from the persisted fixture.
    advance(0);
    expect(vi.getTimerCount()).toBe(0);
    pointer("pointerdown", 100);
    pointer("pointermove", 136);
    advance(399);
    expect(size.isCollapsed).toBe(false);
    pointer("pointermove", 135);
    advance(400);
    expect(size.isCollapsed).toBe(false);
    pointer("pointermove", 136);
    advance(400);
    expect(size.isCollapsed).toBe(true);
    pointer("pointermove", 119);
    advance(400);
    expect(size.isCollapsed).toBe(true);
    pointer("pointermove", 118);
    advance(400);
    expect(size.manualHeightPx).toBe(66);
    pointer("pointermove", 100);
    advance(999);
    expect(size.manualHeightPx).toBe(66);
    pointer("pointermove", 75);
    advance(1);
    expect(size.manualHeightPx).toBe(109);
    pointer("pointerup", 75);
    expect(size.isResizing).toBe(false);
  });

  it.each(["pointerup", "pointercancel", "unmount", "blur"])("cleans timers and cursor after %s", (type) => {
    mount();
    // Flush jsdom's pending storage event from the persisted fixture.
    advance(0);
    expect(vi.getTimerCount()).toBe(0);
    pointer("pointerdown", 100);
    pointer("pointermove", 150);
    expect(document.body.style.cursor).toBe("ns-resize");
    expect(vi.getTimerCount()).toBe(1);
    if (type === "unmount") act(() => root.render(null));
    else if (type === "blur") act(() => { window.dispatchEvent(new Event("blur")); });
    else pointer(type, 150);
    expect(document.body.style.cursor).toBe("pointer");
    expect(document.body.style.userSelect).toBe("text");
    expect(vi.getTimerCount()).toBe(0);
    advance(400);
    expect(size.isCollapsed).toBe(false);
  });

  it("ignores a second pointer and restores the original body styles", () => {
    mount();
    // Flush jsdom's pending storage event from the persisted fixture.
    advance(0);
    expect(vi.getTimerCount()).toBe(0);
    pointer("pointerdown", 100);
    pointer("pointerdown", 50, 2);
    pointer("pointermove", 10, 2);
    pointer("pointerup", 10, 2);
    expect(size.isResizing).toBe(true);
    expect(size.manualHeightPx).toBe(66);
    pointer("pointermove", 75);
    pointer("pointerup", 75);
    expect(size.manualHeightPx).toBe(91);
    expect(document.body.style.cursor).toBe("pointer");
  });

  it("respects a shrunken window throughout a drag and persists the final size", () => {
    mount(500);
    pointer("pointerdown", 500);
    vi.stubGlobal("innerHeight", 400);
    act(() => { window.dispatchEvent(new Event("resize")); });
    expect(size.manualHeightPx).toBe(220);
    pointer("pointermove", 300);
    pointer("pointerup", 300);
    expect(size.manualHeightPx).toBe(220);
    expect(JSON.parse(localStorage.getItem("composer:size-v1")!)).toEqual({
      wrapperHeightPx: 220, isCollapsed: false,
    });
  });

  it("uses the latest size for each keyboard nudge, including batched repeats", () => {
    mount(66, true);
    act(() => size.nudge({ wrapperHeightPx: -8 }));
    expect(size.isCollapsed).toBe(true);
    act(() => {
      size.nudge({ wrapperHeightPx: 8 });
      size.nudge({ wrapperHeightPx: 24 });
    });
    expect(size.manualHeightPx).toBe(98);
    act(() => size.nudge({ wrapperHeightPx: -32 }));
    expect(size.manualHeightPx).toBe(66);
    act(() => size.nudge({ wrapperHeightPx: -8 }));
    expect(size.isCollapsed).toBe(true);
  });
});
