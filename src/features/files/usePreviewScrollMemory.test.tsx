import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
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

  it("forgets the offset when the editor remounts (reload / close)", () => {
    act(() => root.render(<Harness path="/a.md" active />));
    scroll(scrollEl("/a.md"), 320);
    expect(recallPreviewScroll("/a.md")).toBe(320);

    act(() => root.unmount());
    root = createRoot(container);

    act(() => root.render(<Harness path="/a.md" active />));
    expect(scrollEl("/a.md").scrollTop).toBe(0);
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
