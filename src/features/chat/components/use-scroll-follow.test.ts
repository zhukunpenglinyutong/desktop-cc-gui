import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useScrollFollow, type ScrollFollow } from "./use-scroll-follow";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** jsdom has no PointerEvent constructor; the handlers read type, pointerType
 *  and offsets, so a MouseEvent with those fields filled in is the closest
 *  stand-in. */
function pointerEvent(
  type: string,
  init: { pointerType?: string; offsetX?: number; offsetY?: number },
) {
  const ev = new MouseEvent(type, { bubbles: true });
  for (const [name, value] of Object.entries(init)) Object.defineProperty(ev, name, { value });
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

  it("honors Page Up even in the same frame as a send pin", () => {
    mount();
    follow.resumeFollow();
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp" }));
    scrollTo(3500);
    expect(follow.isFollowing()).toBe(false);
  });

  it("ignores the pin itself, then measures touch movement from the pinned position", () => {
    mount();
    geometry.scrollTop = 2000;
    el.dispatchEvent(pointerEvent("pointerdown", { pointerType: "touch" }));
    follow.resumeFollow();
    el.dispatchEvent(new Event("scroll"));
    expect(follow.isFollowing()).toBe(true);
    scrollTo(3700);
    expect(follow.isFollowing()).toBe(false);
  });

  it("pauses on Page Up and resumes after End reaches the tail", () => {
    mount();
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "PageUp" }));
    scrollTo(3500);
    expect(follow.isFollowing()).toBe(false);
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "End" }));
    scrollTo(4400);
    expect(follow.isFollowing()).toBe(true);
  });

  it("keeps End pinned when measuring newly visible replies moves the tail", () => {
    mount();
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: -1400 }));
    scrollTo(3000);
    el.dispatchEvent(new KeyboardEvent("keydown", { key: "End" }));
    scrollTo(3400);
    geometry.scrollHeight += 250;
    scrollTo(4400); // Chromium still targets the old end.
    expect(follow.isFollowing()).toBe(true);
    expect(el.scrollTop).toBe(4650);
  });

  it("ignores editing keys and scrolls without user intent", () => {
    mount();
    const input = el.appendChild(document.createElement("textarea"));
    input.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, key: "Home" }));
    scrollTo(3100);
    expect(follow.isFollowing()).toBe(true);
  });

  it("allows a scrollbar drag back to the tail after a wheel pause", () => {
    mount();
    el.dispatchEvent(new WheelEvent("wheel", { deltaY: -1000 }));
    scrollTo(3400);
    el.dispatchEvent(pointerEvent("pointerdown", { pointerType: "mouse", offsetX: 501 }));
    scrollTo(4400);
    window.dispatchEvent(pointerEvent("pointerup", { pointerType: "mouse" }));
    expect(follow.isFollowing()).toBe(true);
  });

  it("uses the final thumb position even if pointerup precedes the scroll event", () => {
    mount();
    el.dispatchEvent(pointerEvent("pointerdown", { pointerType: "mouse", offsetX: 501 }));
    geometry.scrollTop = 3100;
    window.dispatchEvent(pointerEvent("pointerup", { pointerType: "mouse" }));
    scrollTo(3100);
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

  it("releases the scrollend listener and timer on cancellation and unmount", () => {
    vi.useFakeTimers();
    mount();
    geometry.scrollTop = 1300;
    const add = vi.spyOn(el, "addEventListener");
    const remove = vi.spyOn(el, "removeEventListener");
    act(() => follow.scrollToEdge("bottom"));
    const first = add.mock.calls.find(([type]) => type === "scrollend")?.[1];
    expect(first).toBeDefined();
    act(() => follow.resumeFollow());
    expect(remove).toHaveBeenCalledWith("scrollend", first);
    expect(vi.getTimerCount()).toBe(0);

    geometry.scrollTop = 1800;
    act(() => follow.scrollToEdge("bottom"));
    const second = add.mock.calls.filter(([type]) => type === "scrollend").at(-1)?.[1];
    expect(second).not.toBe(first);
    act(() => root.render(null));
    expect(remove).toHaveBeenCalledWith("scrollend", second);
    expect(vi.getTimerCount()).toBe(0);
    el.dispatchEvent(new Event("scrollend"));
    expect(geometry.scrollTop).toBe(1800);
  });
});
