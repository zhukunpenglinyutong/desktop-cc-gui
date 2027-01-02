import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AgentThinking } from "./agent-thinking";
import "../../../index.css";

const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

describe("AgentThinking", () => {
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

  it("renders label and timer correctly", () => {
    act(() => {
      root.render(
        <AgentThinking
          label="响应中"
          startedAt={Date.now() - 5000}
        />,
      );
    });

    expect(container.textContent).toContain("响应中");
    expect(container.textContent).toMatch(/\d+\.\d+s/);
  });

  it("carries a timer tick just before one minute and keeps counting from the original start", () => {
    vi.useFakeTimers();
    act(() => root.render(<AgentThinking label="响应中" startedAt={Date.now() - 59_475} />));
    expect(container.textContent).toContain("59.5s");

    act(() => { vi.advanceTimersByTime(500); });
    expect(container.textContent).toContain("1m0s");
    act(() => { vi.advanceTimersByTime(500); });
    expect(container.textContent).toContain("1m0s");
    act(() => { vi.advanceTimersByTime(1000); });
    expect(container.textContent).toContain("1m1s");
  });

  it.each([
    [59_949, "59.9s"],
    [59_950, "1m0s"],
    [59_999, "1m0s"],
    [3_600_000, "1h0m"],
  ] as const)("shows the current elapsed time when a hidden tab resumes at %i ms", (ms, expected) => {
    vi.useFakeTimers();
    const startedAt = Date.now();
    act(() => root.render(<AgentThinking label="响应中" startedAt={startedAt} paused />));
    act(() => { vi.advanceTimersByTime(ms); });
    expect(container.textContent).toBe("响应中0.0s");

    act(() => root.render(<AgentThinking label="响应中" startedAt={startedAt} />));
    expect(container.textContent).toContain(expected);
  });

  it("applies custom durationFormatter", () => {
    act(() => {
      root.render(
        <AgentThinking
          label="响应中"
          startedAt={Date.now() - 5000}
          durationFormatter={(d) => `耗时 ${d}`}
        />,
      );
    });

    expect(container.textContent).toContain("响应中");
    expect(container.textContent).toMatch(/耗时 \d+\.\d+s/);
  });

  it("renders model and effort with separator", () => {
    act(() => {
      root.render(
        <AgentThinking
          label="响应中"
          startedAt={Date.now() - 65000}
          durationFormatter={(d) => `耗时 ${d}`}
          model="模型 gemini-3.8-flash"
          effort="推理档位 high"
        />,
      );
    });

    const text = container.textContent ?? "";
    expect(text).toContain("响应中");
    expect(text).toContain("耗时 1m5s");
    expect(text).toContain("模型 gemini-3.8-flash");
    expect(text).toContain("推理档位 high");
    expect(text).toContain("·");
  });

  it("shows reported token usage between the timer and the model", () => {
    // Live consumption for the running turn: engines report it mid-turn, so
    // the strip must render it without waiting for the turn to settle.
    act(() => {
      root.render(
        <AgentThinking
          label="响应中"
          startedAt={Date.now() - 5000}
          durationFormatter={(d) => `耗时 ${d}`}
          usage="↑12.3k ↓412"
          model="模型 deepseek-v4-flash"
        />,
      );
    });

    const text = container.textContent ?? "";
    expect(text).toContain("↑12.3k ↓412");
    // Order mirrors the settled rows: duration · usage · model.
    expect(text.indexOf("耗时")).toBeLessThan(text.indexOf("↑12.3k"));
    expect(text.indexOf("↑12.3k")).toBeLessThan(text.indexOf("模型"));
  });

  it("renders the meta slot right after the effort label", () => {
    act(() => {
      root.render(
        <AgentThinking
          label="响应中"
          startedAt={Date.now() - 5000}
          durationFormatter={(d) => `耗时 ${d}`}
          model="模型 gemini-3.8-flash"
          effort="推理档位 xhigh"
          metaExtra={<span data-testid="badge">badge</span>}
        />,
      );
    });

    const badge = container.querySelector('[data-testid="badge"]');
    expect(badge).not.toBeNull();
    const text = container.textContent ?? "";
    expect(text.indexOf("推理档位 xhigh")).toBeLessThan(
      text.indexOf("badge"),
    );
  });

  it("omits the usage segment when the engine has not reported yet", () => {
    act(() => {
      root.render(<AgentThinking label="响应中" startedAt={Date.now() - 5000} usage={null} />);
    });
    expect(container.textContent ?? "").not.toContain("↑");
  });

  it("pauses visual heartbeat while waiting for a provider retry", () => {
    act(() => {
      root.render(
        <AgentThinking
          label="响应中"
          retry="重试中 8/50"
          startedAt={Date.now() - 5000}
        />,
      );
    });

    expect(container.querySelector(".bui-agent-thinking-label")).toBeNull();
    expect(container.querySelector(".bui-agent-thinking-dot")).toBeNull();
    expect(container.textContent).toContain("重试中 8/50");
  });

  it("keeps the stars indicator visible while waiting for a retry", () => {
    act(() => {
      root.render(
        <AgentThinking
          variant="stars"
          label="响应中"
          retry="重试中 3/10"
          startedAt={Date.now() - 5000}
        />,
      );
    });

    const star = container.querySelector<SVGElement>(".bui-agent-thinking-star");
    expect(star).not.toBeNull();
    expect(getComputedStyle(star!).opacity).toBe("0.7");
  });

  it("pauses elapsed timer when document is hidden and uses compositor CSS for dots", () => {
    let hidden = true;
    Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
    const setIntervalSpy = vi.spyOn(window, "setInterval");
    const clearIntervalSpy = vi.spyOn(window, "clearInterval");
    try {
      act(() => {
        root.render(<AgentThinking label="响应中" startedAt={Date.now() - 5000} />);
      });
      expect(setIntervalSpy).not.toHaveBeenCalled();
      expect(container.querySelectorAll(".bui-agent-thinking-dot")).toHaveLength(9);

      hidden = false;
      act(() => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      expect(setIntervalSpy).toHaveBeenCalledWith(expect.any(Function), 500);
      expect(setIntervalSpy).not.toHaveBeenCalledWith(expect.any(Function), 80);

      const clearBefore = clearIntervalSpy.mock.calls.length;
      hidden = true;
      act(() => {
        document.dispatchEvent(new Event("visibilitychange"));
      });
      expect(clearIntervalSpy.mock.calls.length).toBeGreaterThanOrEqual(clearBefore + 1);
    } finally {
      setIntervalSpy.mockRestore();
      clearIntervalSpy.mockRestore();
      Reflect.deleteProperty(document, "hidden");
    }
  });

  it("stops animations and elapsed timer while paused in a hidden keep-alive tab", () => {
    const setIntervalSpy = vi.spyOn(window, "setInterval");
    try {
      act(() => {
        root.render(<AgentThinking label="响应中" paused startedAt={Date.now() - 5000} />);
      });
      expect(setIntervalSpy).not.toHaveBeenCalled();
      expect(container.querySelector(".bui-agent-thinking-label")).toBeNull();
      expect(container.querySelector(".bui-agent-thinking-dot")).toBeNull();
    } finally {
      setIntervalSpy.mockRestore();
    }
  });
});
