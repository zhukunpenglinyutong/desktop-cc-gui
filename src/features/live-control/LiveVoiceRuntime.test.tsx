import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const mocks = vi.hoisted(() => ({
  state: {
    phase: "idle",
    talking: false,
    toggle: vi.fn(),
    releaseSpace: vi.fn(),
    stop: vi.fn(),
  },
}));

vi.mock("./voice-store", () => ({
  useLiveVoiceStore: {
    getState: () => mocks.state,
  },
}));

const { LiveVoiceRuntime } = await import("./LiveVoiceRuntime");

describe("LiveVoiceRuntime Space shortcut", () => {
  let container: HTMLDivElement;
  let root: ReturnType<typeof createRoot>;

  beforeEach(() => {
    vi.clearAllMocks();
    mocks.state.phase = "ready";
    mocks.state.talking = false;
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
    act(() => root.render(<LiveVoiceRuntime />));
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  it("starts talking on Space down and releases on Space up", () => {
    const down = new KeyboardEvent("keydown", {
      code: "Space",
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(down);
    expect(down.defaultPrevented).toBe(true);
    expect(mocks.state.toggle).toHaveBeenCalledTimes(1);

    const up = new KeyboardEvent("keyup", {
      code: "Space",
      bubbles: true,
      cancelable: true,
    });
    window.dispatchEvent(up);
    expect(up.defaultPrevented).toBe(true);
    expect(mocks.state.releaseSpace).toHaveBeenCalledTimes(1);
  });

  it("leaves Space untouched inside editable fields", () => {
    const textarea = document.createElement("textarea");
    document.body.append(textarea);
    const down = new KeyboardEvent("keydown", {
      code: "Space",
      bubbles: true,
      cancelable: true,
    });
    textarea.dispatchEvent(down);
    expect(down.defaultPrevented).toBe(false);
    expect(mocks.state.toggle).not.toHaveBeenCalled();
    textarea.remove();
  });

  it("uses Ctrl+Shift+Space in editable fields without inserting a space", () => {
    const textarea = document.createElement("textarea");
    document.body.append(textarea);
    const down = new KeyboardEvent("keydown", {
      code: "Space",
      ctrlKey: true,
      shiftKey: true,
      bubbles: true,
      cancelable: true,
    });
    textarea.dispatchEvent(down);
    expect(down.defaultPrevented).toBe(true);
    expect(mocks.state.toggle).toHaveBeenCalledTimes(1);

    const up = new KeyboardEvent("keyup", {
      code: "Space",
      ctrlKey: true,
      shiftKey: true,
      bubbles: true,
      cancelable: true,
    });
    textarea.dispatchEvent(up);
    expect(mocks.state.releaseSpace).toHaveBeenCalledTimes(1);
    textarea.remove();
  });
});
