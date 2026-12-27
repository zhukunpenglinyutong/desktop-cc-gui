import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { commandRegistry } from "@ccgui/plugin-sdk";
import type { CommandDef, Disposer } from "@ccgui/plugin-sdk";
import { CommandPalette } from "./CommandPalette";
import { startShortcutRuntime } from "@/features/shortcuts/runtime";

// The palette toggle key lives in the shortcut runtime; its settings load
// and backend listener are mocked so defaults (⌘K) apply.
vi.mock("@/lib/ipc", () => ({
  ipc: { getAppSettings: vi.fn(async () => ({})) },
}));
vi.mock("@/lib/events", () => ({
  listenSettingsChanged: vi.fn(async () => () => {}),
}));

const pinPlatform = (platform: string) => {
  Object.defineProperty(window.navigator, "platform", {
    value: platform,
    configurable: true,
  });
};

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

// jsdom implements <dialog> but not its modal methods; the palette drives
// showModal()/close() to keep the element in sync with React state.
if (typeof HTMLDialogElement.prototype.showModal !== "function") {
  HTMLDialogElement.prototype.showModal = function showModal(this: HTMLDialogElement) {
    this.open = true;
  };
  HTMLDialogElement.prototype.close = function close(this: HTMLDialogElement) {
    this.open = false;
  };
}

const keydown = (init: KeyboardEventInit, target: EventTarget = window) => {
  const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
  act(() => {
    target.dispatchEvent(event);
  });
  return event;
};

const typeQuery = (input: HTMLInputElement, value: string) => {
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(
      window.HTMLInputElement.prototype,
      "value",
    )!.set!;
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
};

const openPalette = () => keydown({ key: "k", metaKey: true });
// The native <dialog> stays mounted across open/close; its `open` property
// is the observable open state.
const dialog = () => document.querySelector("dialog");
const cancelDialog = () => {
  const event = new Event("cancel", { cancelable: true });
  act(() => { dialog()!.dispatchEvent(event); });
  return event;
};
const optionTexts = () =>
  [...document.querySelectorAll('[role="option"]')].map((el) => el.textContent);

describe("CommandPalette", () => {
  let container: HTMLDivElement;
  let root: Root;
  let disposers: Disposer[];
  let stopRuntime: () => void;

  const register = (def: CommandDef) => {
    act(() => {
      disposers.push(commandRegistry.register(def));
    });
  };

  beforeEach(() => {
    disposers = [];
    container = document.createElement("div");
    document.body.appendChild(container);
    // Dispatch resolves the ⌘K default per-platform; pin macOS.
    pinPlatform("MacIntel");
    stopRuntime = startShortcutRuntime();
    root = createRoot(container);
    act(() => root.render(<CommandPalette />));
  });

  afterEach(() => {
    act(() => {
      for (const dispose of disposers.splice(0)) dispose();
    });
    act(() => root.unmount());
    stopRuntime();
    container.remove();
  });

  it("⌘K opens the palette listing builtin and registered commands; Esc closes it", () => {
    expect(dialog()!.open).toBe(false);
    register({ id: "test:hello", title: () => "Hello Command", run: () => {} });

    openPalette();
    expect(dialog()!.open).toBe(true);
    // Builtin dogfood commands register at module scope via ./builtins.
    expect(optionTexts()).toContain("打开设置");
    expect(optionTexts()).toContain("Hello Command");

    keydown({ key: "Escape" });
    expect(dialog()!.open).toBe(false);
  });

  it("Ctrl+K also toggles the palette (non-macOS)", () => {
    pinPlatform("Win32");
    keydown({ key: "k", ctrlKey: true });
    expect(dialog()!.open).toBe(true);
    keydown({ key: "k", ctrlKey: true });
    expect(dialog()!.open).toBe(false);
  });

  it("filters by case-insensitive substring over title and keywords", () => {
    register({
      id: "test:deploy",
      title: () => "Deploy Production",
      keywords: () => ["Ship It"],
      run: () => {},
    });
    openPalette();
    const input = document.querySelector("input")!;

    typeQuery(input, "ship");
    expect(optionTexts()).toEqual(["Deploy Production"]);

    typeQuery(input, "DEPLOY");
    expect(optionTexts()).toEqual(["Deploy Production"]);

    typeQuery(input, "nothing-matches-this");
    expect(optionTexts()).toEqual([]);
    expect(dialog()!.textContent).toContain("没有匹配的命令");
  });

  it("runs a command once even when two confirmations arrive before close commits", () => {
    const run = vi.fn();
    register({ id: "test:once", title: () => "OnceOnly", run });
    for (let count = 1; count <= 2; count++) {
      openPalette();
      typeQuery(document.querySelector("input")!, "OnceOnly");
      act(() => {
        for (let i = 0; i < 2; i++) {
          window.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
        }
      });
      expect(run).toHaveBeenCalledTimes(count);
      expect(dialog()!.open).toBe(false);
    }
  });

  it("keeps a valid cursor when a matching command registers after an empty result", () => {
    const run = vi.fn();
    openPalette();
    typeQuery(document.querySelector("input")!, "New registration");
    keydown({ key: "ArrowDown" });
    register({ id: "test:late", title: () => "New registration", run });
    expect(document.querySelector('[aria-selected="true"]')?.textContent).toBe("New registration");
    keydown({ key: "Enter" });
    expect(run).toHaveBeenCalledOnce();
  });

  it("Enter runs the active command and closes the palette", () => {
    const run = vi.fn();
    register({ id: "test:run", title: () => "Runnable", run });
    openPalette();
    typeQuery(document.querySelector("input")!, "runnable");

    keydown({ key: "Enter" });
    expect(run).toHaveBeenCalledTimes(1);
    expect(dialog()!.open).toBe(false);
  });

  it.each([
    { isComposing: true, keyCode: 229 },
    { isComposing: true },
    { isComposing: false, keyCode: 229 },
  ])("leaves candidate keys to the IME with %o", (flags) => {
    const runs = [vi.fn(), vi.fn(), vi.fn()];
    runs.forEach((run, i) => {
      register({ id: `test:ime${i}`, title: () => `Runnable ${i}`, run });
    });
    openPalette();
    const input = document.querySelector("input")!;
    typeQuery(input, "runnable");
    keydown({ key: "ArrowDown" }, input);
    for (const key of ["ArrowDown", "ArrowUp", "Enter", "Escape"]) {
      const event = keydown({ key, ...flags }, input);
      expect(event.defaultPrevented).toBe(false);
      expect(document.querySelector('[aria-selected="true"]')?.textContent).toBe("Runnable 1");
      expect(dialog()!.open).toBe(true);
    }
    for (const run of runs) expect(run).not.toHaveBeenCalled();
    keydown({ key: "Enter" }, input);
    expect(runs[1]).toHaveBeenCalledTimes(1);
    expect(dialog()!.open).toBe(false);
  });

  it("tracks composition across unmarked keydowns and resumes immediately after commit", () => {
    const run = vi.fn();
    register({ id: "test:ime", title: () => "Runnable", run });
    openPalette();
    const input = document.querySelector("input")!;
    typeQuery(input, "runnable");
    input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    expect(keydown({ key: "Enter", keyCode: 13 }, input).defaultPrevented).toBe(false);
    input.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    expect(keydown({ key: "Enter", keyCode: 229 }, input).defaultPrevented).toBe(false);
    expect(run).not.toHaveBeenCalled();
    keydown({ key: "Enter" }, input);
    expect(run).toHaveBeenCalledTimes(1);
  });

  it("cancels native dialog dismissal for IME Escape, then honors a new Escape", () => {
    openPalette();
    const input = document.querySelector("input")!;
    input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    expect(keydown({ key: "Escape" }, input).defaultPrevented).toBe(false);
    input.dispatchEvent(new CompositionEvent("compositionend", { bubbles: true }));
    input.dispatchEvent(new KeyboardEvent("keyup", { key: "Escape", bubbles: true }));
    expect(cancelDialog().defaultPrevented).toBe(true);
    expect(dialog()!.open).toBe(true);
    keydown({ key: "Escape" }, input);
    expect(dialog()!.open).toBe(false);
  });

  it("does not swallow an unrelated native cancel if IME Escape produced no cancel", async () => {
    openPalette();
    const input = document.querySelector("input")!;
    keydown({ key: "Escape", keyCode: 229 }, input);
    input.dispatchEvent(new KeyboardEvent("keyup", { key: "Escape", bubbles: true }));
    await new Promise((resolve) => window.setTimeout(resolve, 0));
    expect(cancelDialog().defaultPrevented).toBe(false);
    expect(dialog()!.open).toBe(false);
  });

  it("drops unfinished composition when the palette closes and reopens", () => {
    openPalette();
    const input = document.querySelector("input")!;
    input.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true }));
    keydown({ key: "Escape", isComposing: true }, input);
    keydown({ key: "k", metaKey: true });
    expect(dialog()!.open).toBe(false);
    openPalette();
    expect(dialog()!.open).toBe(true);
    keydown({ key: "Escape" }, input);
    expect(dialog()!.open).toBe(false);
  });

  it("arrow keys move the active row before Enter runs it", () => {
    const first = vi.fn();
    const second = vi.fn();
    register({ id: "test:first", title: () => "Pair First", run: first });
    register({ id: "test:second", title: () => "Pair Second", run: second });
    openPalette();
    typeQuery(document.querySelector("input")!, "pair");

    keydown({ key: "ArrowDown" });
    keydown({ key: "Enter" });
    expect(second).toHaveBeenCalledTimes(1);
    expect(first).not.toHaveBeenCalled();
  });

  it("a throwing command is logged and the palette stays alive", () => {
    const error = new Error("boom");
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    register({
      id: "test:broken",
      title: () => "Broken Command",
      run: () => {
        throw error;
      },
    });
    openPalette();
    typeQuery(document.querySelector("input")!, "broken");

    keydown({ key: "Enter" });
    expect(spy).toHaveBeenCalledWith('[commands] "test:broken" failed', error);
    expect(dialog()!.open).toBe(true);
    spy.mockRestore();
  });
});
