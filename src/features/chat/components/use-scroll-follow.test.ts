import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  shouldReturnToTail,
  useScrollFollow,
  type ScrollFollow,
} from "./use-scroll-follow";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** jsdom has no PointerEvent constructor; the handlers read type, pointerType
 *  and offsets, so a MouseEvent with those fields filled in is the closest
 *  stand-in. */
function pointerEvent(
  type: string,
  init: { pointerType?: string; offsetX?: number; offsetY?: number },
) {
  const ev = new MouseEvent(type, { bubbles: true });
  Object.assign(ev, init);
  return ev;
}

/** The hook throttles scroll handling through rAF and the stub would recurse
 *  into itself if it ran the callback inline; queue frames and flush them
 *  explicitly instead. */
let pendingFrames: FrameRequestCallback[] = [];

function flushFrames() {
  const queued = pendingFrames;
  pendingFrames = [];
  for (const cb of queued) cb(0);
}

describe("useScrollFollow touch intent", () => {
  let container: HTMLDivElement;
  let root: Root;
  let el: HTMLDivElement;
  let geometry: { scrollHeight: number; clientHeight: number; scrollTop: number };
  let follow: ScrollFollow;
  let scrollToSpy: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    pendingFrames = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      pendingFrames.push(cb);
      return pendingFrames.length;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => {
      pendingFrames[id - 1] = () => {};
    });

    geometry = { scrollHeight: 5000, clientHeight: 600, scrollTop: 4400 };
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  function mount() {
    function Probe() {
      const scrollRef = { current: el };
      follow = useScrollFollow({ scrollRef });
      return null;
    }
    el = document.createElement("div");
    scrollToSpy = vi.fn();
    Object.defineProperties(el, {
      scrollHeight: { get: () => geometry.scrollHeight, configurable: true },
      clientHeight: { get: () => geometry.clientHeight, configurable: true },
      scrollTop: {
        get: () => geometry.scrollTop,
        set: (v: number) => {
          geometry.scrollTop = v;
        },
        configurable: true,
      },
      // Edge jumps glide by default; the spy records the request so tests can
      // settle the animation themselves (jsdom never runs one).
      scrollTo: { value: scrollToSpy, configurable: true },
    });
    container.appendChild(el);
    act(() => {
      root.render(createElement(Probe));
    });
  }

  /** One step of a finger drag: the browser emits a scroll event as the content
   *  moves under the finger. */
  function scrollTo(to: number) {
    geometry.scrollTop = to;
    act(() => {
      el.dispatchEvent(new Event("scroll"));
      flushFrames();
    });
  }

  /** A finger drag: pointerdown with pointerType touch, the scroll events, then
   *  the lift. */
  function touchDrag(to: number) {
    act(() => {
      el.dispatchEvent(pointerEvent("pointerdown", { pointerType: "touch" }));
    });
    scrollTo(to);
    act(() => {
      el.dispatchEvent(pointerEvent("pointerup", { pointerType: "touch" }));
    });
  }

  it("pauses following when a finger drags up into history", () => {
    mount();
    expect(follow.isFollowing()).toBe(true);

    touchDrag(3000);

    expect(follow.isFollowing()).toBe(false);
  });

  it("resumes following when a finger drags back down to the tail", () => {
    mount();
    touchDrag(3000);
    expect(follow.isFollowing()).toBe(false);

    // Back within the bottom threshold.
    touchDrag(4450);

    expect(follow.isFollowing()).toBe(true);
  });

  it("holds the gesture through momentum after the finger lifts", () => {
    vi.useFakeTimers();
    mount();
    act(() => {
      el.dispatchEvent(pointerEvent("pointerdown", { pointerType: "touch" }));
    });
    scrollTo(3000);
    act(() => {
      el.dispatchEvent(pointerEvent("pointerup", { pointerType: "touch" }));
    });

    // Inertial scrolling is still moving the list, well after the lift.
    act(() => {
      vi.advanceTimersByTime(100);
    });
    scrollTo(2000);

    expect(follow.isFollowing()).toBe(false);

    // Once the list settles, a later virtualizer measurement shift must not
    // read as intent and re-follow the tail.
    act(() => {
      vi.advanceTimersByTime(400);
    });
    scrollTo(2100);

    expect(follow.isFollowing()).toBe(false);
  });

  it("remembers reaching the tail before the virtualizer remounts a taller reply", () => {
    mount();
    geometry.scrollTop = 3000;
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: -1400 }));
    expect(follow.isFollowing()).toBe(false);

    // Chromium already scrolled when the wheel event arrives. A virtualized
    // reply can grow between that event and the next animation frame.
    geometry.scrollTop = 4400;
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: 1500 }));
    geometry.scrollHeight += 640;
    flushFrames();
    expect(follow.isFollowing()).toBe(true);
  });

  it("handles a wheel before native scrolling and lets a newer upward gesture win", () => {
    mount();
    geometry.scrollTop = 3000;
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: -1400 }));
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: 1400 }));
    scrollTo(4400);
    expect(follow.isFollowing()).toBe(true);

    geometry.scrollTop = 3000;
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: -1400 }));
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: 1400 }));
    geometry.scrollTop = 4390;
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: -10 }));
    flushFrames();
    expect(follow.isFollowing()).toBe(false);
  });

  it("glides to the tail and hard-pins only once the slide settles", () => {
    mount();
    geometry.scrollTop = 3000;

    act(() => follow.scrollToEdge("bottom"));
    expect(scrollToSpy).toHaveBeenCalledWith({ top: 4400, behavior: "smooth" });

    // A stream flush mid-slide must not cut the transition short.
    act(() => follow.scrollToBottom());
    expect(geometry.scrollTop).toBe(3000);

    // Content grew while gliding: the settle pin lands on the true tail.
    geometry.scrollHeight = 5200;
    act(() => {
      el.dispatchEvent(new Event("scrollend"));
    });
    expect(geometry.scrollTop).toBe(4600);
  });

  it("lets a wheel-up mid-slide take over instead of yanking the tail back", () => {
    mount();
    geometry.scrollTop = 3000;
    act(() => follow.scrollToEdge("bottom"));

    geometry.scrollTop = 3400;
    act(() => {
      el.dispatchEvent(new WheelEvent("wheel", { deltaY: -120 }));
      el.dispatchEvent(new Event("scrollend"));
    });

    expect(geometry.scrollTop).toBe(3400);
    expect(follow.isFollowing()).toBe(false);
  });

  it("glides to the top and pauses following on a top-edge jump", () => {
    mount();
    geometry.scrollTop = 3000;

    act(() => follow.scrollToEdge("top"));

    expect(scrollToSpy).toHaveBeenCalledWith({ top: 0, behavior: "smooth" });
    expect(follow.isFollowing()).toBe(false);
  });

  it("jumps instantly when the system asks for reduced motion", () => {
    vi.stubGlobal("matchMedia", () => ({ matches: true }));
    mount();
    geometry.scrollTop = 3000;

    act(() => follow.scrollToEdge("bottom"));

    expect(scrollToSpy).not.toHaveBeenCalled();
    expect(geometry.scrollTop).toBe(4400);
  });

  it("resumeFollow cancels an in-flight glide and pins instantly", () => {
    mount();
    geometry.scrollTop = 3000;
    act(() => follow.scrollToEdge("bottom"));

    act(() => follow.resumeFollow());
    expect(geometry.scrollTop).toBe(4400);

    // The cancelled glide's settle must not pin a second time.
    geometry.scrollTop = 1000;
    act(() => {
      el.dispatchEvent(new Event("scrollend"));
    });
    expect(geometry.scrollTop).toBe(1000);
    expect(follow.isFollowing()).toBe(true);
  });
});

describe("tail return decision", () => {
  it("a send returns to the tail even while the user reads history", () => {
    expect(
      shouldReturnToTail({ justSent: true, atBottom: false, userPaused: true }),
    ).toBe(true);
  });

  it("a send at the tail keeps following", () => {
    expect(
      shouldReturnToTail({ justSent: true, atBottom: true, userPaused: false }),
    ).toBe(true);
  });

  it("browsing history does not get yanked back to the tail", () => {
    expect(
      shouldReturnToTail({ justSent: false, atBottom: false, userPaused: true }),
    ).toBe(false);
  });

  it("a deliberate pause at the tail stays paused", () => {
    expect(
      shouldReturnToTail({ justSent: false, atBottom: true, userPaused: true }),
    ).toBe(false);
  });

  it("an at-bottom viewport without a send keeps following", () => {
    expect(
      shouldReturnToTail({ justSent: false, atBottom: true, userPaused: false }),
    ).toBe(true);
  });
});
