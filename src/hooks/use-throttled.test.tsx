import { act, useLayoutEffect } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useCoalescedValue, useLiveMarkdownText } from "./use-throttled";

it("backs off after a slow Markdown commit even when the next store updates are cheap", () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  vi.useFakeTimers();
  let now = 0;
  const clock = vi.spyOn(performance, "now").mockImplementation(() => now);
  const container = document.createElement("div");
  const root = createRoot(container);
  function Body({ text }: { text: string }) {
    // Child layout work finishes before the parent's measurement.
    useLayoutEffect(() => {
      // A fast commit can finish within a single WebView clock tick.
      if (text !== "abcde") now += text === "ab" ? 25 : 1;
    }, [text]);
    return <p>{text}</p>;
  }
  function Probe({ source, live }: { source: string; live: boolean }) {
    return <Body text={useLiveMarkdownText(source, live, true)} />;
  }
  function render(source: string, live = true) {
    act(() => root.render(<Probe source={source} live={live} />));
    return container.textContent;
  }
  try {
    expect(render("a")).toBe("a");
    expect(render("ab")).toBe("ab");
    expect(render("abc")).toBe("ab");
    expect(render("abcd")).toBe("ab");
    now += 49;
    act(() => vi.advanceTimersByTime(49));
    expect(container.textContent).toBe("ab");
    now += 1;
    act(() => vi.advanceTimersByTime(1));
    expect(container.textContent).toBe("abcd");
    expect(render("abcde")).toBe("abcde");
    expect(render("abcdef")).toBe("abcdef");
    expect(render("abcdefg", false)).toBe("abcdefg");
  } finally {
    act(() => root.unmount());
    clock.mockRestore();
    vi.useRealTimers();
  }
});

const A = [1];
const B = [2];
const C = [3];

function mount(initial: number[]) {
  let latest: number[] = initial;
  const result: { current: number[] } = { current: initial };
  function TestComponent() {
    result.current = useCoalescedValue(latest, 250);
    return null;
  }
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  act(() => {
    root.render(<TestComponent />);
  });
  return {
    result,
    push(value: number[]) {
      latest = value;
      act(() => {
        root.render(<TestComponent />);
      });
    },
    unmount() {
      act(() => {
        root.unmount();
      });
      container.remove();
    },
  };
}

describe("useCoalescedValue", () => {
  beforeEach(() => {
    globalThis.IS_REACT_ACT_ENVIRONMENT = true;
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("publishes the newest value at most once per interval", () => {
    const hook = mount(A);
    expect(hook.result.current).toBe(A);

    // First change is the leading edge: visible before paint.
    hook.push(B);
    expect(hook.result.current).toBe(B);

    // Changes inside the window are held, and the newest one wins.
    hook.push(A);
    hook.push(C);
    expect(hook.result.current).toBe(B);

    act(() => vi.advanceTimersByTime(249));
    expect(hook.result.current).toBe(B);
    act(() => vi.advanceTimersByTime(1));
    expect(hook.result.current).toBe(C);

    // The window restarts at the trailing publish, not at the last input.
    hook.push(A);
    expect(hook.result.current).toBe(C);
    act(() => vi.advanceTimersByTime(250));
    expect(hook.result.current).toBe(A);

    hook.unmount();
  });

  it("cancels the pending publish on unmount", () => {
    const hook = mount(A);
    hook.push(B);
    hook.push(C);
    hook.unmount();
    expect(() => vi.advanceTimersByTime(1000)).not.toThrow();
  });

  it("skips inputs the consumer cannot tell apart", () => {
    const sameLength = (a: number[], b: number[]) => a.length === b.length;
    let latest: number[] = A;
    let result: number[] = A;
    function TestComponent() {
      result = useCoalescedValue(latest, 250, sameLength);
      return null;
    }
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    act(() => {
      root.render(<TestComponent />);
    });
    latest = B;
    act(() => {
      root.render(<TestComponent />);
    });
    expect(result).toBe(A);
    act(() => vi.advanceTimersByTime(500));
    expect(result).toBe(A);
    latest = [1, 2];
    act(() => {
      root.render(<TestComponent />);
    });
    expect(result).toEqual([1, 2]);
    act(() => {
      root.unmount();
    });
    container.remove();
  });

  it("shows a new source at once and drops the old source's pending publish", () => {
    const D = [4];
    let latest: number[] = A;
    let key = "session-a";
    const renders: number[][] = [];
    function TestComponent() {
      const value = useCoalescedValue(latest, 250, Object.is, key);
      renders.push(value);
      return null;
    }
    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);
    const push = (value: number[], nextKey = key) => {
      latest = value;
      key = nextKey;
      act(() => {
        root.render(<TestComponent />);
      });
    };
    act(() => {
      root.render(<TestComponent />);
    });
    push(B); // leading edge: published, window open
    push(C); // held for the trailing publish
    expect(renders.at(-1)).toBe(B);

    const before = renders.length;
    push(D, "session-b");
    // Not one render of the new source may show the old source's value.
    expect(renders.slice(before).every((value) => value === D)).toBe(true);
    act(() => vi.advanceTimersByTime(1000));
    expect(renders.at(-1)).toBe(D);

    act(() => {
      root.unmount();
    });
    container.remove();
  });
});
