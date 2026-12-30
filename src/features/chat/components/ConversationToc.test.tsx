import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { useBotStore } from "@/features/bots/bot-store";
import type { Message } from "@/lib/ipc";
import type { VirtualizerOptions } from "@tanstack/react-virtual";
import { EMPTY_SESSION } from "../store/stream";
import { MessageTimeline } from "./MessageTimeline";

const virtualList = vi.hoisted(() => ({
  getVirtualItems: vi.fn(),
  getTotalSize: () => 800,
  getOffsetForIndex: (index: number) => [index * 100, "start"],
  measureElement: () => {},
  scrollToIndex: vi.fn(),
  scrollToOffset: vi.fn(),
}));

type ListOptions = VirtualizerOptions<HTMLDivElement, Element>;
const useTestVirtualizer = vi.hoisted(() => vi.fn<(_options: Partial<ListOptions>) => typeof virtualList>());
vi.mock("@tanstack/react-virtual", () => ({ useVirtualizer: useTestVirtualizer }));

class ObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const messages: Message[] = [
  { seq: 1, role: "user", text: "First prompt", ts: null },
  { seq: 2, role: "assistant", text: "First reply", ts: null },
  { seq: 3, role: "tool", text: "Read a file", ts: null },
  { seq: 4, role: "thinking", text: "Review", ts: null },
  { seq: 5, role: "user", text: "<user_query>Second\n  prompt</user_query>", ts: null },
  { seq: 6, role: "assistant", text: "Second reply", ts: null },
  { seq: 7, role: "user", text: "Third prompt", ts: null },
];

function pointer(target: Element, type: string, pointerType: string, relatedTarget?: EventTarget) {
  const event = new MouseEvent(type, { bubbles: true, relatedTarget });
  Object.defineProperty(event, "pointerType", { value: pointerType });
  target.dispatchEvent(event);
}

describe("Conversation TOC in MessageTimeline", () => {
  let container: HTMLDivElement;
  let root: Root;

  function render(visible = true, history = messages, nextBefore: number | null = null, onLoadEarlier = () => {}) {
    act(() => root.render(
      <MessageTimeline
        session={{ ...EMPTY_SESSION, messages: history, nextBefore }}
        streaming={false}
        onLoadEarlier={onLoadEarlier}
        workspacePath="/ws"
        visible={visible}
      />,
    ));
  }

  const directory = () => container.querySelector('nav[aria-label="Conversation TOC"]');
  const trigger = () => directory()!.querySelector("button")!;
  const panel = () => document.getElementById(trigger().getAttribute("aria-controls")!)!;
  const turnButton = (number: number) => panel().querySelectorAll("button")[number - 1];
  const currentTurn = () => panel().querySelector('[aria-current="location"]')?.textContent;
  const pressEscape = () => document.body.dispatchEvent(
    new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
  );

  beforeEach(async () => {
    vi.stubGlobal("ResizeObserver", ObserverStub);
    vi.stubGlobal("IntersectionObserver", ObserverStub);
    vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
    // Changing the locale refreshes the catalog over IPC. There is no
    // bridge here and its reconnect timer would outlive the jsdom window.
    vi.spyOn(useBotStore.getState(), "refresh").mockResolvedValue(undefined);
    await i18n.changeLanguage("en");
    useTestVirtualizer.mockReset().mockReturnValue(virtualList);
    // Only the latest prompt has a DOM row. The preceding prompts exist
    // solely in the virtualizer's index.
    virtualList.getVirtualItems.mockReset().mockReturnValue([{ index: 5, key: 7, start: 600 }]);
    virtualList.scrollToIndex.mockClear();
    virtualList.scrollToOffset.mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("counts visible user turns, excluding host compaction and the hidden resume nudge", () => {
    const shortHistory: Message[] = [
      ...messages.slice(0, -1),
      { seq: 7, role: "user", text: "/compact", ts: null },
      { seq: 8, role: "user", text: i18n.t("chat.autoCompactResume"), ts: null },
    ];
    render(true, shortHistory);
    expect(directory()).toBeNull();

    render();
    expect(trigger().getAttribute("aria-expanded")).toBe("false");
    expect(trigger().textContent?.split("/").at(-1)).toBe("3");
    expect(panel().querySelector("ol")).toBeNull();
  });

  it("previews and jumps by id when several prompts have the same Chinese and emoji text", () => {
    const duplicateHistory = messages.map((message) =>
      message.role === "user" ? { ...message, text: "继续 👩‍💻" } : message,
    );
    render(true, duplicateHistory);
    const second = container.querySelector<HTMLButtonElement>('[data-anchor-id="u-5"]')!;
    act(() => second.focus());
    expect(container.querySelector('[role="tooltip"]')?.textContent).toContain("2. 继续 👩‍💻");

    // The tail becomes current during a repaint. The preview stays on the
    // focused prompt, even though both labels are identical.
    act(() => { vi.advanceTimersByTime(16); });
    expect(container.querySelector('[data-anchor-id="u-7"]')?.getAttribute("aria-current")).toBe("location");
    expect(container.querySelector('[role="tooltip"]')?.textContent).toContain("2. 继续 👩‍💻");

    const enter = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
    act(() => { second.dispatchEvent(enter); });
    expect(enter.defaultPrevented).toBe(true);
    expect(virtualList.scrollToIndex).toHaveBeenCalledExactlyOnceWith(3, { align: "start", behavior: undefined });
    expect(container.querySelector('[role="tooltip"]')).toBeNull();
  });

  it("opens on hover, stays open across the pill and card, and closes on exit or Escape", () => {
    render();
    act(() => pointer(trigger(), "pointerover", "mouse"));
    expect(trigger().getAttribute("aria-expanded")).toBe("true");
    expect(panel().querySelector("header")?.firstElementChild?.textContent).toBe("Conversation TOC");
    expect(turnButton(2).textContent).toBe("#2Second prompt");

    act(() => {
      pointer(trigger(), "pointerout", "mouse", turnButton(2));
      pointer(turnButton(2), "pointerover", "mouse", trigger());
    });
    expect(trigger().getAttribute("aria-expanded")).toBe("true");
    act(() => pointer(turnButton(2), "pointerout", "mouse", document.body));
    expect(trigger().getAttribute("aria-expanded")).toBe("false");

    act(() => pointer(trigger(), "pointerover", "mouse"));
    act(() => { pressEscape(); });
    expect(trigger().getAttribute("aria-expanded")).toBe("false");
    expect(panel().hasAttribute("inert")).toBe(true);
  });

  it("opens on keyboard focus and restores focus on Escape from a turn", () => {
    render();
    act(() => trigger().focus());
    expect(trigger().getAttribute("aria-expanded")).toBe("true");
    act(() => turnButton(2).focus());
    act(() => turnButton(2).dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    ));
    expect(trigger().getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(trigger());
  });

  it("keeps a hover preview open on the first mouse click and closes on the second", () => {
    render();
    act(() => pointer(trigger(), "pointerover", "mouse"));
    act(() => {
      pointer(trigger(), "pointerdown", "mouse");
      trigger().focus();
      pointer(trigger(), "pointerup", "mouse");
      trigger().click();
    });
    expect(trigger().getAttribute("aria-expanded")).toBe("true");
    act(() => trigger().click());
    expect(trigger().getAttribute("aria-expanded")).toBe("false");
  });

  it("reveals the current item on reopen without moving the conversation", () => {
    render();
    act(() => vi.advanceTimersByTime(16));
    act(() => trigger().click());
    const list = panel().querySelector("ol")!;
    const current = turnButton(3);
    vi.spyOn(list, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 10, 100, 80));
    vi.spyOn(current, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 120, 100, 32));
    act(() => { pressEscape(); });
    act(() => trigger().click());
    expect(list.scrollTop).toBe(62);
    expect(virtualList.scrollToIndex).not.toHaveBeenCalled();
  });

  it("retains the selected turn at a shared bottom offset until scrolling resumes", () => {
    render();
    const scroller = container.querySelector("[data-virtual-inner]")!.parentElement!;
    Object.defineProperties(scroller, { scrollHeight: { value: 500 }, clientHeight: { value: 200 } });
    act(() => trigger().click());
    act(() => turnButton(2).click());
    scroller.scrollTop = 300;
    act(() => {
      scroller.dispatchEvent(new Event("scroll"));
      vi.advanceTimersByTime(16);
    });
    expect(trigger().textContent).toBe("2/3");
    act(() => scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: 100 })));
    act(() => vi.advanceTimersByTime(16));
    expect(trigger().textContent).toBe("3/3");
  });

  it("keeps the reading offset on reply growth and the same visible row on prepend", async () => {
    const { Virtualizer } = await vi.importActual<typeof import("@tanstack/react-virtual")>("@tanstack/react-virtual");
    render();
    const options = useTestVirtualizer.mock.lastCall![0];
    const viewport = document.createElement("div");
    let top = 300;
    const list = new Virtualizer<HTMLDivElement, Element>({
      ...options,
      count: 6,
      getScrollElement: () => viewport,
      estimateSize: () => 100,
      getItemKey: index => index,
      observeElementRect: (_, emit) => { emit({ height: 300, width: 500 }); },
      observeElementOffset: (_, emit) => { emit(top, false); },
      scrollToFn: (offset, { adjustments = 0 }) => { top = offset + adjustments; },
    });
    const dispose = list._didMount();
    try {
      list._willUpdate();
      list.getVirtualItems();
      list.resizeItem(5, 200);
      expect(top).toBe(300);
      list.setOptions({ ...list.options, count: 8, getItemKey: index => index - 2 });
      list._willUpdate();
      expect(top).toBe(500);
    } finally {
      dispose();
    }
  });

  it("supports touch activation and jumps to an older virtualized user row", () => {
    render();
    act(() => pointer(trigger(), "pointerover", "touch"));
    expect(trigger().getAttribute("aria-expanded")).toBe("false");
    act(() => trigger().click());
    expect(trigger().getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelector('[data-index="3"]')).toBeNull();
    act(() => turnButton(2).click());

    // The two tool/thinking messages ahead of this prompt fold into one row.
    expect(virtualList.scrollToIndex).toHaveBeenCalledExactlyOnceWith(3, { align: "start", behavior: "smooth" });
    expect(trigger().getAttribute("aria-expanded")).toBe("false");
  });

  it("keeps the selected prompt as older history is prepended during a jump", () => {
    let intersect: (() => void) | undefined;
    vi.stubGlobal("IntersectionObserver", class extends ObserverStub {
      constructor(callback: IntersectionObserverCallback) {
        super();
        intersect = () => callback([{ isIntersecting: true } as IntersectionObserverEntry], this as unknown as IntersectionObserver);
      }
    });
    const loadEarlier = vi.fn();
    render(true, messages, 1, loadEarlier);
    act(() => trigger().click());
    act(() => turnButton(2).click());
    act(() => {
      intersect!();
      vi.advanceTimersByTime(16);
    });
    expect(loadEarlier).toHaveBeenCalledOnce();
    expect(virtualList.scrollToIndex).toHaveBeenCalledExactlyOnceWith(3, { align: "start", behavior: "smooth" });

    const withEarlier: Message[] = [
      { seq: -2, role: "user", text: "Earlier prompt", ts: null },
      { seq: -1, role: "assistant", text: "Earlier reply", ts: null },
      ...messages,
    ];
    render(true, withEarlier);
    expect(virtualList.scrollToIndex).toHaveBeenLastCalledWith(5, { align: "start", behavior: "smooth" });
    expect(virtualList.scrollToIndex).toHaveBeenCalledTimes(2);

    const scroller = container.querySelector('[data-virtual-inner]')!.parentElement!;
    scroller.scrollTop = 120;
    render(false, withEarlier);
    expect(virtualList.scrollToOffset).toHaveBeenCalledExactlyOnceWith(120, { behavior: "instant" });
  });

  it("jumps instantly when the user prefers reduced motion", () => {
    vi.stubGlobal("matchMedia", vi.fn((query: string) => ({
      matches: query === "(prefers-reduced-motion: reduce)",
      addEventListener: () => {},
      addListener: () => {},
    })));
    render();
    act(() => trigger().click());
    act(() => turnButton(1).click());
    expect(virtualList.scrollToIndex).toHaveBeenCalledExactlyOnceWith(0, { align: "start", behavior: "instant" });
  });

  it("follows scroll position and cancels both queued and future tracking while hidden", () => {
    render();
    const scroller = container.querySelector('[data-virtual-inner]')!.parentElement!;
    Object.defineProperties(scroller, {
      scrollHeight: { value: 800 },
      clientHeight: { value: 200 },
    });
    scroller.scrollTop = 600;
    act(() => vi.advanceTimersByTime(16));
    act(() => trigger().click());
    expect(currentTurn()).toBe("#3Third prompt");

    virtualList.getVirtualItems.mockReturnValue([{ index: 3, key: 5, start: 300 }]);
    scroller.dispatchEvent(new WheelEvent("wheel", { deltaY: -100 }));
    scroller.scrollTop = 290;
    virtualList.getVirtualItems.mockClear();
    scroller.dispatchEvent(new Event("scroll"));
    scroller.dispatchEvent(new Event("scroll"));
    expect(virtualList.getVirtualItems).not.toHaveBeenCalled();
    act(() => vi.advanceTimersByTime(16));
    expect(currentTurn()).toBe("#2Second prompt");
    expect(trigger().textContent).toBe("2/3");
    expect(panel().querySelector("header")?.lastElementChild?.textContent).toBe("2/3");

    const removeListener = vi.spyOn(scroller, "removeEventListener");
    const cancelFrame = vi.spyOn(window, "cancelAnimationFrame");
    scroller.dispatchEvent(new Event("scroll"));
    render(false);
    expect(directory()).toBeNull();
    expect(removeListener).toHaveBeenCalledWith("scroll", expect.any(Function));
    expect(cancelFrame).toHaveBeenCalled();
    virtualList.getVirtualItems.mockClear();
    scroller.dispatchEvent(new Event("scroll"));
    act(() => vi.advanceTimersByTime(16));
    expect(virtualList.getVirtualItems).not.toHaveBeenCalled();
    removeListener.mockRestore();
    cancelFrame.mockRestore();

    render();
    act(() => vi.advanceTimersByTime(16));
    expect(trigger().getAttribute("aria-expanded")).toBe("false");
    act(() => trigger().click());
    expect(currentTurn()).toBe("#2Second prompt");
  });
});
