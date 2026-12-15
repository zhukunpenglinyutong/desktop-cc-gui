import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  forgetPreviewScroll,
  recallPreviewScroll,
  rememberPreviewScroll,
} from "./preview-scroll-memory";
import { usePreviewScrollMemory } from "./usePreviewScrollMemory";

// React's testing flag is a test-runner global, not part of the DOM globals.
const reactTestGlobal = globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean };
reactTestGlobal.IS_REACT_ACT_ENVIRONMENT = true;

function Harness({ path, active, suspended = false }: {
  path: string;
  active: boolean;
  suspended?: boolean;
}) {
  const ref = usePreviewScrollMemory(path, active, suspended);
  return <div ref={ref} data-scroll={path}><div /></div>;
}

describe("markdown preview scroll memory", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.useRealTimers();
  });

  const scrollEl = (path: string) =>
    container.querySelector<HTMLElement>(`[data-scroll="${path}"]`)!;
  const scroll = (el: HTMLElement, top: number) => {
    el.scrollTop = top;
    el.dispatchEvent(new Event("scroll"));
  };

  it("restores each file's own offset after switching away and back", () => {
    act(() => root.render(
      <>
        <Harness path="/a.md" active />
        <Harness path="/b.md" active={false} />
      </>,
    ));
    const a = scrollEl("/a.md");
    scroll(a, 480);

    act(() => root.render(
      <>
        <Harness path="/a.md" active={false} />
        <Harness path="/b.md" active />
      </>,
    ));
    const b = scrollEl("/b.md");
    scroll(b, 260);
    // The inactive keep-alive surface collapses the scroll box: emulate the
    // clamp and its scroll event; it must not overwrite the saved offset.
    a.scrollTop = 0;
    a.dispatchEvent(new Event("scroll"));

    act(() => root.render(
      <>
        <Harness path="/a.md" active />
        <Harness path="/b.md" active={false} />
      </>,
    ));
    expect(a.scrollTop).toBe(480);

    act(() => root.render(
      <>
        <Harness path="/a.md" active={false} />
        <Harness path="/b.md" active />
      </>,
    ));
    expect(b.scrollTop).toBe(260);
  });

  it("lets the reader scroll away from a clamped bottom after resizing while hidden", () => {
    vi.useFakeTimers();
    const path = "/a.md";
    const show = (active: boolean) => act(() => root.render(<Harness path={path} active={active} />));
    show(true);
    const el = scrollEl(path);
    // jsdom has no layout. Reproduce the browser's scrollTop limit as the
    // viewport gets taller, then let the document grow again.
    let top = 0;
    let max = 4107;
    Object.defineProperty(el, "scrollTop", {
      get: () => top,
      set: (value: number) => { top = Math.min(value, max); },
    });
    scroll(el, max);
    show(false);
    scroll(el, 0);
    max = 3807;
    el.style.overflowAnchor = "auto";
    show(true);
    expect(el.scrollTop).toBe(3807);
    expect(recallPreviewScroll(path)).toBe(3807);
    expect(el.style.overflowAnchor).toBe("none");

    scroll(el, 3307);
    vi.advanceTimersByTime(50);
    expect(el.scrollTop).toBe(3307);
    expect(el.style.overflowAnchor).toBe("auto");
    max = 4707;
    vi.advanceTimersByTime(3000);
    expect(el.scrollTop).toBe(3307);
    show(false);
    scroll(el, 0);
    show(true);
    expect(el.scrollTop).toBe(3307);
    show(false);
    expect(el.style.overflowAnchor).toBe("auto");
    expect(vi.getTimerCount()).toBe(0);
  });

  it("forgets the offset when the editor remounts (reload / close)", () => {
    act(() => root.render(<Harness path="/a.md" active />));
    scroll(scrollEl("/a.md"), 320);
    expect(recallPreviewScroll("/a.md")).toBe(320);

    act(() => root.unmount());
    root = createRoot(container);

    act(() => root.render(<Harness path="/a.md" active />));
    expect(scrollEl("/a.md").scrollTop).toBe(0);
  });

  it("keeps the browser's reflowed position and forgets the old bottom", () => {
    const path = "/a.md";
    act(() => root.render(<Harness path={path} active />));
    const el = scrollEl(path);
    scroll(el, 900);
    act(() => root.render(<Harness path={path} active={false} />));
    scroll(el, 650);
    expect(recallPreviewScroll(path)).toBe(900);
    act(() => root.render(<Harness path={path} active />));
    expect(el.scrollTop).toBe(650);
    expect(recallPreviewScroll(path)).toBe(650);
  });

  it("does not undo a search jump to the top when Find closes before the scroll event", () => {
    const path = "/a.md";
    act(() => root.render(<Harness path={path} active />));
    const el = scrollEl(path);
    scroll(el, 480);
    act(() => root.render(<Harness path={path} active suspended />));
    el.scrollTop = 0;
    act(() => root.render(<Harness path={path} active />));
    expect(el.scrollTop).toBe(0);
    el.dispatchEvent(new Event("scroll"));
    expect(recallPreviewScroll(path)).toBe(0);
  });

  it("does not restore a file that was never scrolled", () => {
    act(() => root.render(<Harness path="/new.md" active />));
    expect(scrollEl("/new.md").scrollTop).toBe(0);
  });

  it("does not take the scroll box while the find bar is open", () => {
    act(() => root.render(<Harness path="/a.md" active />));
    scroll(scrollEl("/a.md"), 480);
    act(() => root.render(<Harness path="/a.md" active={false} suspended />));
    const el = scrollEl("/a.md");
    el.scrollTop = 0;
    el.dispatchEvent(new Event("scroll"));
    act(() => root.render(<Harness path="/a.md" active suspended />));
    expect(scrollEl("/a.md").scrollTop).toBe(0);
  });

  it("forgetPreviewScroll drops a remembered offset", () => {
    rememberPreviewScroll("/stale.md", 640);
    forgetPreviewScroll("/stale.md");
    expect(recallPreviewScroll("/stale.md")).toBeUndefined();
  });
});
