import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import "@/lib/i18n";
import i18n from "@/lib/i18n";

import { ImageLightbox } from "./image-lightbox";

// jsdom has no dialog modal support; the lightbox calls showModal on mount.
HTMLDialogElement.prototype.showModal = vi.fn();

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

// 192000 bytes → "187.5 KB", the reference screenshot's value.
const bytes = Array.from({ length: 192000 }, (_, i) => i % 256);
const SRC = `data:image/png;base64,${Buffer.from(bytes).toString("base64")}`;

function render() {
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  const onClose = vi.fn();
  act(() => {
    root.render(<ImageLightbox src={SRC} name="douyin.png" onClose={onClose} />);
  });
  return { container, root, onClose };
}

describe("ImageLightbox", () => {
  let container: HTMLDivElement;
  let root: Root;
  let onClose: Mock;

  beforeEach(async () => {
    // The app defaults to zh; assert against the English labels.
    await i18n.changeLanguage("en");
    ({ container, root, onClose } = render());
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
  });

  const dialog = () => container.querySelector("dialog")!;
  const img = () => container.querySelector("img")!;
  const zoomLabel = () =>
    Array.from(container.querySelectorAll("button")).find((b) =>
      b.textContent?.endsWith("%"),
    )!;

  it("shows name, dimensions and file size in the header", async () => {
    Object.defineProperties(img(), {
      naturalWidth: { value: 792, configurable: true },
      naturalHeight: { value: 964, configurable: true },
    });
    await act(async () => {
      img().dispatchEvent(new Event("load"));
    });
    expect(container.textContent).toContain("douyin.png");
    expect(container.textContent).toContain("792 × 964 · 187.5 KB");
  });

  it("zooms in via toolbar and resets to fit via the percent button", async () => {
    expect(zoomLabel().textContent).toBe("100%");
    const zoomIn = container.querySelector('button[aria-label="Zoom in"]')!;
    await act(async () => {
      zoomIn.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(zoomLabel().textContent).toBe("125%");
    expect(img().style.transform).toContain("scale(1.25)");
    await act(async () => {
      zoomLabel().dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(zoomLabel().textContent).toBe("100%");
    expect(img().style.transform).toContain("scale(1)");
  });

  it("zooms with the mouse wheel without closing", async () => {
    await act(async () => {
      dialog().dispatchEvent(
        new WheelEvent("wheel", { deltaY: -100, bubbles: true, cancelable: true }),
      );
    });
    expect(Number(zoomLabel().textContent!.replace("%", ""))).toBeGreaterThan(100);
    expect(onClose).not.toHaveBeenCalled();
  });

  it("closes on × and on backdrop press, not on toolbar presses", async () => {
    const close = container.querySelector('button[aria-label="Close preview"]')!;
    await act(async () => {
      close.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(1);

    await act(async () => {
      zoomLabel().dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(1);

    await act(async () => {
      dialog().dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("keeps wheel zoom anchored to the cursor, clamps bounds and recenters at fit", () => {
    vi.spyOn(dialog(), "getBoundingClientRect").mockReturnValue(new DOMRect(12, 32, 200, 100));
    const wheel = (deltaY: number) => {
      const event = new WheelEvent("wheel", {
        deltaY, clientX: 142, clientY: 72, bubbles: true, cancelable: true,
      });
      act(() => { dialog().dispatchEvent(event); });
      expect(event.defaultPrevented).toBe(true);
    };
    wheel(-5000);
    expect(img().style.transform).toBe("translate(-270px, 90px) scale(10)");
    wheel(5000);
    expect(img().style.transform).toBe("translate(0px, 0px) scale(0.25)");
  });

  it("pans only the captured pointer and stops moving after cancellation", () => {
    const image = img();
    image.setPointerCapture = vi.fn();
    image.releasePointerCapture = vi.fn();
    const pointer = (type: string, pointerId: number, clientX: number) => {
      const e = new MouseEvent(type, { bubbles: true, clientX, clientY: 20 });
      Object.defineProperty(e, "pointerId", { value: pointerId });
      act(() => { image.dispatchEvent(e); });
    };
    act(() => container.querySelector<HTMLButtonElement>('button[aria-label="Zoom in"]')!.click());
    pointer("pointerdown", 7, 40);
    expect(image.setPointerCapture).toHaveBeenCalledWith(7);
    pointer("pointermove", 9, 90);
    expect(image.style.transform).toBe("translate(0px, 0px) scale(1.25)");
    pointer("pointermove", 7, 55);
    expect(image.style.cursor).toBe("grabbing");
    pointer("pointercancel", 7, 55);
    expect(image.releasePointerCapture).toHaveBeenCalledWith(7);
    pointer("pointermove", 7, 99);
    expect(image.style.transform).toBe("translate(15px, 0px) scale(1.25)");
    expect(image.style.cursor).toBe("grab");
  });

  it("uses the latest close handler after switching images and releases native listeners", () => {
    const previous = dialog();
    const next = vi.fn();
    act(() => root.render(<ImageLightbox src="data:image/png;base64,AAAA" name="new" onClose={next} />));
    expect(img().alt).toBe("new");
    previous.dispatchEvent(new Event("close"));
    expect(next).toHaveBeenCalledTimes(1);
    expect(onClose).not.toHaveBeenCalled();
    act(() => root.render(null));
    previous.dispatchEvent(new Event("close"));
    previous.dispatchEvent(new MouseEvent("mousedown"));
    const wheel = new WheelEvent("wheel", { deltaY: -100, cancelable: true });
    previous.dispatchEvent(wheel);
    expect(wheel.defaultPrevented).toBe(false);
    expect(next).toHaveBeenCalledTimes(1);
  });
});
