import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const THUMB = "data:image/png;base64,VElOVw==";
const FULL = "data:image/png;base64,RlVMTA==";
const loadSessionImage = vi.fn(
  async (_reference: string, full?: boolean): Promise<string> => (full ? FULL : THUMB),
);
const readFile = vi.fn(async (_path: string) => ({
  kind: "image" as const,
  dataUrl: "data:image/png;base64,RklMRQ==",
}));

vi.mock("@/lib/ipc", () => ({
  ipc: {
    loadSessionImage: (reference: string, full?: boolean) =>
      loadSessionImage(reference, full),
    readFile: (path: string) => readFile(path),
  },
}));
vi.mock("@/features/files/store", () => ({
  fileName: (path: string) => path.split(/[\\/]/).pop() ?? path,
}));
// Keep the close action, leaving the dialog/zoom machinery to the lightbox.
vi.mock("@/components/base/image-lightbox", () => ({
  ImageLightbox: ({ src, onClose }: { src: string; onClose: () => void }) => (
    <button type="button" data-testid="lightbox" onClick={onClose}>{src}</button>
  ),
}));

import { MessageImages } from "./MessageImages";
import { TimelineVisibleContext } from "./timeline-visibility";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const REF = `ccgui-image:${"a".repeat(64)}.png`;
const OTHER = `ccgui-image:${"f".repeat(64)}.png`;

describe("MessageImages", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    loadSessionImage.mockClear();
    readFile.mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
  });

  const render = async (images: string[]) => {
    await act(async () => {
      root.render(<MessageImages images={images} />);
    });
    await act(async () => {});
  };

  const preview = () => container.querySelector('[data-testid="lightbox"]')?.textContent;
  const click = (index = 0) => act(async () => container.querySelectorAll<HTMLButtonElement>("button[aria-label]")[index].click());

  it("loads a stored history image as a thumbnail", async () => {
    await render([REF]);
    expect(loadSessionImage).toHaveBeenCalledWith(REF, false);
    expect(container.querySelector("img")?.getAttribute("src")).toBe(THUMB);
  });

  it("repaints a remounted thumbnail from cache without another request", async () => {
    // Virtualized rows unmount on scroll; a stored reference names immutable
    // content, so coming back must not re-ask the backend or flash a placeholder.
    const ref = `ccgui-image:${"b".repeat(64)}.png`;
    await render([ref]);
    expect(loadSessionImage).toHaveBeenCalledTimes(1);
    await act(async () => {
      root.unmount();
    });
    root = createRoot(container);
    await act(async () => {
      root.render(<MessageImages images={[ref]} />);
    });
    expect(container.querySelector(".animate-pulse")).toBeNull();
    expect(container.querySelector("img")?.getAttribute("src")).toBe(THUMB);
    expect(loadSessionImage).toHaveBeenCalledTimes(1);
  });

  it("asks for the original only after a click", async () => {
    await render([REF]);
    await act(async () => {
      container.querySelector("button")?.click();
    });
    await act(async () => {});
    expect(loadSessionImage).toHaveBeenLastCalledWith(REF, true);
    expect(container.querySelector('[data-testid="lightbox"]')?.textContent).toBe(
      FULL,
    );
  });

  it("closes the lightbox when its kept-alive timeline is hidden", async () => {
    // Hidden kept timelines use visibility:hidden; a modal dialog left open
    // there would block the whole window while staying invisible.
    const view = (visible: boolean) => (
      <TimelineVisibleContext.Provider value={visible}>
        <MessageImages images={[REF]} />
      </TimelineVisibleContext.Provider>
    );
    await act(async () => root.render(view(true)));
    await act(async () => {});
    await act(async () => container.querySelector("button")?.click());
    await act(async () => {});
    expect(container.querySelector('[data-testid="lightbox"]')).not.toBeNull();
    await act(async () => root.render(view(false)));
    expect(container.querySelector('[data-testid="lightbox"]')).toBeNull();
    await act(async () => root.render(view(true)));
    expect(container.querySelector('[data-testid="lightbox"]')).toBeNull();
  });

  it("degrades an unavailable store reference to a chip", async () => {
    await render(["ccgui-image:unavailable"]);
    expect(loadSessionImage).not.toHaveBeenCalled();
    expect(container.querySelector("img")).toBeNull();
    expect(container.textContent).toContain("image");
  });

  it("keeps data URLs and file paths on their existing paths", async () => {
    const inline = "data:image/png;base64,SU5MSU5F";
    await render([inline, "/tmp/pic.png"]);
    expect(loadSessionImage).not.toHaveBeenCalled();
    expect(readFile).toHaveBeenCalledWith("/tmp/pic.png");
    const sources = Array.from(container.querySelectorAll("img")).map((img) =>
      img.getAttribute("src"),
    );
    expect(sources).toEqual([inline, "data:image/png;base64,RklMRQ=="]);
  });

  it("shares a pending thumbnail across simultaneous rows and virtualized remounts", async () => {
    const ref = `ccgui-image:${"c".repeat(64)}.png`;
    const pending = Promise.withResolvers<string>();
    loadSessionImage.mockImplementationOnce(() => pending.promise);
    const rows = (key: string) => (
      <div key={key}><MessageImages images={[ref]} /><MessageImages images={[ref]} /></div>
    );
    await act(async () => root.render(rows("first")));
    await act(async () => root.render(rows("second")));
    await act(async () => pending.resolve(THUMB));
    expect(loadSessionImage).toHaveBeenCalledTimes(1);
    expect(loadSessionImage).toHaveBeenCalledWith(ref, false);
    expect(Array.from(container.querySelectorAll("img"), img => img.src)).toEqual([THUMB, THUMB]);
  });

  it("does not accumulate promise callbacks when a slow thumbnail row keeps remounting", async () => {
    const ref = `ccgui-image:${"e".repeat(64)}.png`;
    // Only track the IPC promise and its descendants, not React's own promises.
    let attached = 0;
    class ThumbnailPromise<T> extends Promise<T> {
      override then: Promise<T>["then"] = (...args) => {
        attached++;
        return super.then(...args);
      };
    }
    const pending = ThumbnailPromise.withResolvers<string>();
    loadSessionImage.mockImplementationOnce(() => pending.promise);
    const mount = (key: number) => act(async () => root.render(<MessageImages key={key} images={[ref]} />));
    await mount(0);
    const initial = attached;
    for (let i = 1; i <= 10; i++) await mount(i);
    expect(loadSessionImage).toHaveBeenCalledTimes(1);
    expect(attached).toBe(initial);
    await act(async () => pending.resolve(THUMB));
    expect(container.querySelector("img")?.src).toBe(THUMB);
  });

  it("shares a thumbnail failure but retries after remount", async () => {
    const ref = `ccgui-image:${"d".repeat(64)}.png`;
    const pending = Promise.withResolvers<string>();
    loadSessionImage.mockImplementationOnce(() => pending.promise);
    await act(async () => root.render(<><MessageImages images={[ref]} /><MessageImages images={[ref]} /></>));
    await act(async () => pending.reject(new Error("missing thumbnail")));
    expect(loadSessionImage).toHaveBeenCalledTimes(1);
    expect(container.querySelector("img")).toBeNull();
    await act(async () => root.render(null));
    await render([ref]);
    expect(loadSessionImage).toHaveBeenCalledTimes(2);
    expect(container.querySelector("img")?.src).toBe(THUMB);
  });

  it("does not pin resolved thumbnails beyond the LRU limit", async () => {
    const refs = Array.from({ length: 49 }, (_, i) => `ccgui-image:${i.toString(16).padStart(64, "0")}.png`);
    await render(refs);
    await act(async () => root.render(null));
    loadSessionImage.mockClear();
    await render([refs[0], refs[48]]);
    expect(loadSessionImage.mock.calls).toEqual([[refs[0], false]]);
  });

  describe.each(["resolve", "reject"] as const)("late original (%s)", settle => {
    it.each(["hide", "return", "replace", "unmount"])("stays closed after %s", async change => {
      const images = [REF];
      const view = (visible: boolean, refs = images) => (
        <TimelineVisibleContext.Provider value={visible}>
          <MessageImages images={refs} />
        </TimelineVisibleContext.Provider>
      );
      await act(async () => root.render(view(true)));
      const pending = Promise.withResolvers<string>();
      loadSessionImage.mockImplementationOnce(() => pending.promise);
      await click();
      expect(loadSessionImage).toHaveBeenLastCalledWith(REF, true);
      await act(async () => {
        if (change === "unmount") root.render(null);
        else if (change === "replace") root.render(view(true, [OTHER]));
        else root.render(view(false));
      });
      if (change === "return") await act(async () => root.render(view(true)));
      await act(async () => pending[settle](FULL));
      expect(preview()).toBeUndefined();
      await act(async () => root.render(view(true)));
      expect(preview()).toBeUndefined();
    });
  });

  it.each(["resolve", "reject"] as const)("keeps the last choice when an earlier original is late (%s)", async settle => {
    await render([REF, OTHER]);
    const pending = Promise.withResolvers<string>();
    const latest = "data:image/png;base64,TkVX";
    loadSessionImage.mockImplementationOnce(() => pending.promise).mockResolvedValueOnce(latest);
    await click(0);
    await click(1);
    expect(preview()).toBe(latest);
    await act(async () => pending[settle](FULL));
    expect(preview()).toBe(latest);
  });

  describe("selections across message rows", () => {
    const rows = (first: "visible" | "hidden" | "unmounted" = "visible") => (
      <>
        <TimelineVisibleContext.Provider value={first === "visible"}>
          {first !== "unmounted" && <MessageImages images={[REF]} />}
        </TimelineVisibleContext.Provider>
        <MessageImages images={[OTHER]} />
      </>
    );
    const lightboxes = () => Array.from(container.querySelectorAll('[data-testid="lightbox"]'), box => box.textContent);

    it.each(["resolve", "reject"] as const)("ignores a late first row (%s) after the second opens", async settle => {
      await act(async () => root.render(rows()));
      const first = Promise.withResolvers<string>();
      const second = Promise.withResolvers<string>();
      loadSessionImage.mockImplementationOnce(() => first.promise).mockImplementationOnce(() => second.promise);
      await click(0);
      await click(1);
      await act(async () => second.resolve(FULL));
      expect(lightboxes()).toEqual([FULL]);
      await act(async () => first[settle](THUMB));
      expect(lightboxes()).toEqual([FULL]);
    });

    it.each(["hidden", "unmounted"] as const)("keeps the second request active when the first row is %s", async change => {
      await act(async () => root.render(rows()));
      const second = Promise.withResolvers<string>();
      loadSessionImage.mockResolvedValueOnce(FULL).mockImplementationOnce(() => second.promise);
      await click(0);
      expect(lightboxes()).toEqual([FULL]);
      await click(1);
      expect(lightboxes()).toEqual([]);
      await act(async () => root.render(rows(change)));
      await act(async () => second.reject(new Error("no original")));
      expect(lightboxes()).toEqual([THUMB]);
      await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="lightbox"]')!.click());
      expect(lightboxes()).toEqual([]);
    });
  });

  it("still opens the thumbnail when the current original fails", async () => {
    await render([REF]);
    loadSessionImage.mockRejectedValueOnce(new Error("no original"));
    await click();
    expect(preview()).toBe(THUMB);
  });
});
