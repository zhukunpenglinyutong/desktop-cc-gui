import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/**
 * TerminalView drives xterm through a small public surface; the heavy
 * environment (xterm modules, FitAddon, ResizeObserver, IPC, FontFaceSet) is
 * mocked so the test asserts the wiring: what font/size reach xterm, when the
 * PTY cols/rows sync, and that late async work is dropped after unmount.
 *
 *  Settings implementations stay real so their events and storage wiring are tested.
 */

const ipcMocks = vi.hoisted(() => ({
  terminalOpen: vi.fn(async () => ({ instanceId: "pty-1", host: null })),
  terminalClose: vi.fn(async () => {}),
  terminalWrite: vi.fn(async () => {}),
  terminalResize: vi.fn(async () => {}),
  revealInFileManager: vi.fn(async () => {}),
}));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    terminalOpen: ipcMocks.terminalOpen,
    terminalClose: ipcMocks.terminalClose,
    terminalWrite: ipcMocks.terminalWrite,
    terminalResize: ipcMocks.terminalResize,
    revealInFileManager: ipcMocks.revealInFileManager,
  },
}));

const output = vi.hoisted(() => ({
  deliver: (_chunks: import("@/lib/events").TerminalOutputPayload[]) => {},
}));
vi.mock("@/lib/events", () => ({
  listenTerminalOutput: async (deliver: typeof output.deliver) => {
    output.deliver = deliver;
    return () => {};
  },
}));

const xtermMocks = vi.hoisted(() => {
  const instances: FakeTerminal[] = [];
  const fits: FakeFitAddon[] = [];

  class FakeTerminal {
    cols = 80;
    rows = 24;
    writes: string[] = [];
    openedWith: Element | null = null;
    disposed = false;
    /** fontFamily values that actually changed (OptionsService ignores same-value sets). */
    fontFamilySets: string[] = [];
    /** fontSize values that actually changed. */
    fontSizeSets: number[] = [];
    options: Record<string, unknown>;
    private family: string;
    private size: number;

    constructor(options: { fontFamily: string; fontSize: number; theme: unknown }) {
      this.family = options.fontFamily;
      this.size = options.fontSize;
      const self = this;
      this.options = {
        theme: options.theme,
        get fontFamily() {
          return self.family;
        },
        set fontFamily(value: string) {
          if (self.family === value) return; // same-value no-op, like xterm
          self.family = value;
          self.fontFamilySets.push(value);
        },
        get fontSize() {
          return self.size;
        },
        set fontSize(value: number) {
          if (self.size === value) return;
          self.size = value;
          self.fontSizeSets.push(value);
        },
      };
      instances.push(this);
    }

    loadAddon() {}
    open(el: Element) {
      this.openedWith = el;
    }
    write(data: string) {
      this.writes.push(data);
    }
    registerLinkProvider() {
      return { dispose() {} };
    }
    onData(handler: (data: string) => void) {
      this.dataHandler = handler;
      return {
        dispose: () => {
          this.dataHandler = null;
        },
      };
    }
    dataHandler: ((data: string) => void) | null = null;
    emitData(data: string) {
      this.dataHandler?.(data);
    }
    getSelection() {
      return "";
    }
    dispose() {
      this.disposed = true;
    }
  }

  class FakeFitAddon {
    fit = vi.fn();
    dispose() {}
    constructor() {
      fits.push(this);
    }
  }

  class FakeWebglAddon {
    onContextLoss() {}
    dispose() {}
  }

  return { instances, fits, FakeTerminal, FakeFitAddon, FakeWebglAddon };
});

vi.mock("./xterm-loader", () => ({
  loadXterm: async () => ({
    Terminal: xtermMocks.FakeTerminal,
    FitAddon: xtermMocks.FakeFitAddon,
    WebglAddon: xtermMocks.FakeWebglAddon,
  }),
}));

const resizeMocks = vi.hoisted(() => {
  const callbacks: ResizeObserverCallback[] = [];
  class FakeResizeObserver {
    constructor(cb: ResizeObserverCallback) {
      callbacks.push(cb);
    }
    observe() {}
    unobserve() {}
    disconnect() {}
  }
  return { callbacks, FakeResizeObserver };
});

const fontMocks = vi.hoisted(() => {
  const pending: Array<{ font: string; resolve: () => void }> = [];
  const load = vi.fn(
    (font: string) =>
      new Promise<void>((resolve) => {
        pending.push({ font, resolve });
      }),
  );
  return { pending, load };
});


import i18n from "@/lib/i18n";
import { runLaunchScript } from "@/features/launch-script/run";
import { useTerminalStore } from "./store";
import { TerminalView } from "./TerminalView";
import { computedMonoFontStack, terminalFontFamily, terminalFontSize } from "./appearance";
import {
  CODE_FONT_FAMILY_STORAGE_KEY,
  CUSTOM_CODE_FONT_FAMILY,
  DEFAULT_CODE_FONT_STACK,
  FONT_CHANGE_EVENT,
} from "@/features/settings/font";
import { applyInterfaceTypography } from "@/features/settings/interface-typography";
import { clearTerminalSessionState, markTerminalClosed, terminalBacklog, hasTerminalSession, openTerminalSession } from "./sessions";

void i18n;
(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const ID = "tab-1";
const CWD = "/tmp/project";

/** jsdom resolves no custom properties, so the terminal falls back to the
 *  localStorage mirror / bundled default; the computed-stack path is covered
 *  directly below. */
function stubComputedMono(value: string) {
  return vi.spyOn(window, "getComputedStyle").mockReturnValue({
    getPropertyValue: (name: string) => (name === "--font-mono" ? value : ""),
  } as unknown as CSSStyleDeclaration);
}

describe("terminal font/size resolution", () => {
  beforeEach(() => localStorage.clear());
  afterEach(() => {
    vi.restoreAllMocks();
    localStorage.clear();
  });

  it("prefers the computed --font-mono stack (trimmed)", () => {
    const spy = stubComputedMono('  "Foo Bar", monospace  ');
    try {
      expect(computedMonoFontStack()).toBe('"Foo Bar", monospace');
      expect(terminalFontFamily()).toBe('"Foo Bar", monospace');
    } finally {
      spy.mockRestore();
    }
  });

  it("falls back to the cached code font, then the bundled default", () => {
    expect(terminalFontFamily()).toBe(DEFAULT_CODE_FONT_STACK);
    expect(terminalFontSize()).toBe(13);

    localStorage.setItem(CODE_FONT_FAMILY_STORAGE_KEY, "custom");
    expect(terminalFontFamily()).toContain(CUSTOM_CODE_FONT_FAMILY);

    applyInterfaceTypography({ codeFontSize: 18 });
    expect(terminalFontSize()).toBe(18);
  });
});

describe("TerminalView wiring", () => {
  let container: HTMLDivElement | null = null;
  let root: Root | null = null;

  async function flush() {
    await act(async () => {
      await Promise.resolve();
    });
  }

  async function mount(purpose: "interactive" | "installer" | "legacyCmd" = "interactive") {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root!.render(<TerminalView id={ID} cwd={CWD} purpose={purpose} />);
    });
    // loadXterm() → setXterm → setup effect → ipc.terminalOpen.
    await flush();
    await flush();
  }

  async function unmount() {
    await act(async () => {
      root?.unmount();
    });
    container?.remove();
    root = null;
    container = null;
  }

  beforeEach(() => {
    localStorage.clear();
    xtermMocks.instances.length = 0;
    xtermMocks.fits.length = 0;
    resizeMocks.callbacks.length = 0;
    fontMocks.pending.length = 0;
    fontMocks.load.mockClear();
    ipcMocks.terminalOpen.mockClear();
    ipcMocks.terminalClose.mockClear();
    ipcMocks.terminalWrite.mockClear();
    ipcMocks.terminalResize.mockClear();
    clearTerminalSessionState(ID);
    vi.stubGlobal("ResizeObserver", resizeMocks.FakeResizeObserver);
    Object.defineProperty(document, "fonts", {
      configurable: true,
      value: { load: fontMocks.load, add: () => {}, delete: () => {}, has: () => false },
    });
  });

  afterEach(async () => {
    if (root) await unmount();
    vi.unstubAllGlobals();
  });

  it("opens with the resolved default stack and cached 代码字号", async () => {
    applyInterfaceTypography({ codeFontSize: 16 });
    await mount();

    const term = xtermMocks.instances[0];
    expect(term.options.fontFamily).toBe(DEFAULT_CODE_FONT_STACK);
    expect(term.options.fontSize).toBe(16);
    expect(term.openedWith).not.toBeNull();
    expect(xtermMocks.fits[0].fit).toHaveBeenCalled();
    // Waits for the bundled webfont with a legal font shorthand.
    expect(fontMocks.load).toHaveBeenCalledWith(expect.stringMatching(/^16px .*monospace$/));
  });

  it("font-change event re-reads the family, refits, and debounces the PTY resize", async () => {
    await mount();
    const term = xtermMocks.instances[0];
    const fit = xtermMocks.fits[0];
    const fitCalls = fit.fit.mock.calls.length;

    localStorage.setItem(CODE_FONT_FAMILY_STORAGE_KEY, "custom");
    await act(async () => {
      window.dispatchEvent(new Event(FONT_CHANGE_EVENT));
    });

    expect(term.options.fontFamily).toContain(CUSTOM_CODE_FONT_FAMILY);
    expect(term.fontFamilySets).toContain(term.options.fontFamily);
    expect(fit.fit.mock.calls.length).toBeGreaterThan(fitCalls);

    expect(ipcMocks.terminalResize).not.toHaveBeenCalled(); // debounced
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 170));
    });
    expect(ipcMocks.terminalResize).toHaveBeenCalledExactlyOnceWith(ID, term.cols, term.rows);
  });

  it("typography-change event updates the font size and refits", async () => {
    await mount();
    const term = xtermMocks.instances[0];
    const fit = xtermMocks.fits[0];
    const fitCalls = fit.fit.mock.calls.length;

    await act(async () => {
      applyInterfaceTypography({ codeFontSize: 19 });
    });

    expect(term.options.fontSize).toBe(19);
    expect(fit.fit.mock.calls.length).toBeGreaterThan(fitCalls);
  });

  it("re-measures the same family once its webfont finishes loading", async () => {
    await mount();
    const term = xtermMocks.instances[0];
    const family = term.options.fontFamily as string;
    expect(term.fontFamilySets).toEqual([]); // nothing re-assigned yet

    await act(async () => {
      fontMocks.pending.splice(0).forEach((entry) => entry.resolve());
      await Promise.resolve();
    });
    await flush();

    // Probe value forces OptionsService to fire a real change, then the real
    // family is restored — two measures against the freshly loaded face.
    expect(term.fontFamilySets).toEqual([`${family}, monospace`, family]);
  });

  it("debounces and collapses container resize churn into one PTY resize", async () => {
    await mount();
    const term = xtermMocks.instances[0];
    const onChange = resizeMocks.callbacks[0];
    expect(onChange).toBeTypeOf("function");

    act(() => {
      onChange([], {} as ResizeObserver);
      onChange([], {} as ResizeObserver);
    });
    expect(xtermMocks.fits[0].fit).toHaveBeenCalled();
    expect(ipcMocks.terminalResize).not.toHaveBeenCalled();

    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 170));
    });
    expect(ipcMocks.terminalResize).toHaveBeenCalledExactlyOnceWith(ID, term.cols, term.rows);
  });

  it("ignores an older font load after a newer font choice", async () => {
    await mount();
    const term = xtermMocks.instances[0];
    const older = fontMocks.pending.shift()!;
    localStorage.setItem(CODE_FONT_FAMILY_STORAGE_KEY, '"Consolas", monospace');
    await act(async () => window.dispatchEvent(new Event(FONT_CHANGE_EVENT)));
    const latest = term.options.fontFamily;
    const sets = [...term.fontFamilySets];
    await act(async () => {
      older.resolve();
      await Promise.resolve();
    });
    expect(term.options.fontFamily).toBe(latest);
    expect(term.fontFamilySets).toEqual(sets);
  });

  it("drops a late font load after unmount and detaches listeners", async () => {
    await mount();
    const term = xtermMocks.instances[0];
    const fit = xtermMocks.fits[0];
    const setsBefore = [...term.fontFamilySets];
    const fitCalls = fit.fit.mock.calls.length;

    await unmount();

    window.dispatchEvent(new Event(FONT_CHANGE_EVENT));
    await act(async () => {
      fontMocks.pending.splice(0).forEach((entry) => entry.resolve());
      await Promise.resolve();
    });
    await flush();

    expect(term.fontFamilySets).toEqual(setsBefore);
    expect(fit.fit.mock.calls.length).toBe(fitCalls);
  });

  it("syncs refitted dimensions after a slow PTY open completes", async () => {
    let resolveOpen!: () => void;
    ipcMocks.terminalOpen.mockImplementationOnce(() => new Promise<{ instanceId: string; host: null }>((resolve) => {
      resolveOpen = () => resolve({ instanceId: "slow", host: null });
    }));
    await mount();
    const term = xtermMocks.instances[0];
    term.cols = 96;
    term.rows = 18;
    await act(async () => {
      fontMocks.pending.splice(0).forEach((entry) => entry.resolve());
      await Promise.resolve();
      await new Promise((resolve) => setTimeout(resolve, 170));
    });
    expect(ipcMocks.terminalResize).not.toHaveBeenCalled();
    await act(async () => {
      resolveOpen();
      await Promise.resolve();
    });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 170)); });
    expect(ipcMocks.terminalResize).toHaveBeenLastCalledWith(ID, 96, 18);
  });

  it("drops a pending debounced PTY resize when the view unmounts first", async () => {
    await mount();
    const onChange = resizeMocks.callbacks[0];
    act(() => {
      onChange([], {} as ResizeObserver);
    });

    await unmount();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 170));
    });
    expect(ipcMocks.terminalResize).not.toHaveBeenCalled();
  });

  it("preserves a legacy script's shell choice through its first mount", async () => {
    await mount("legacyCmd");
    expect(ipcMocks.terminalOpen).toHaveBeenCalledWith(expect.objectContaining({ purpose: "legacyCmd" }));
  });

  it("translates CLI path conflicts on terminal open", async () => {
    ipcMocks.terminalOpen.mockRejectedValueOnce(new Error("CLI_PATH_CONFLICT"));
    await mount();
    expect(container?.textContent).toContain(i18n.t("settings.cliUpdateErrors.CLI_PATH_CONFLICT"));
    expect(ipcMocks.terminalWrite).not.toHaveBeenCalled();
  });

  it("retains Ctrl+C during a slow installer reservation without sending other bytes", async () => {
    let finish!: () => void;
    ipcMocks.terminalOpen.mockImplementationOnce(() => new Promise((resolve) => {
      finish = () => resolve({ instanceId: "slow", host: null });
    }));
    await mount("installer");
    await act(async () => { xtermMocks.instances[0].emitData("paste\x03more"); });
    expect(ipcMocks.terminalWrite).not.toHaveBeenCalled();
    await act(async () => { finish(); });
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([[ID, "\x03", "slow"]]);
  });

  it("allows only Ctrl+C for installers and never reopens a finished installer", async () => {
    await mount("installer");
    const term = xtermMocks.instances[0];
    await act(async () => { term.emitData("unexpected\r"); });
    await act(async () => { term.emitData("\x03"); });
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([[ID, "\x03", "pty-1"]]);
    markTerminalClosed(ID, "pty-1");
    await unmount();
    await mount("installer");
    await act(async () => { xtermMocks.instances[1].emitData("\x03"); });
    expect(ipcMocks.terminalOpen).toHaveBeenCalledTimes(1);
    expect(ipcMocks.terminalWrite).toHaveBeenCalledTimes(1);
  });

  it("writes typed input through the ordered PTY queue", async () => {
    await mount();
    const term = xtermMocks.instances[0];
    await act(async () => {
      term.emitData("ab");
      term.emitData("c");
    });
    await flush();
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([
      [ID, "ab", "pty-1"],
      [ID, "c", "pty-1"],
    ]);
  });

  it("tab_remount_preserves_enter_and_orders_new_input", async () => {
    const first = Promise.withResolvers<void>();
    ipcMocks.terminalWrite.mockReturnValueOnce(first.promise);
    await mount();
    xtermMocks.instances[0].emitData("echo 1");
    xtermMocks.instances[0].emitData("\r");
    await unmount();
    await mount();
    xtermMocks.instances[1].emitData("echo 2\r");
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([[ID, "echo 1", "pty-1"]]);
    await act(async () => first.resolve());
    expect(ipcMocks.terminalOpen).toHaveBeenCalledOnce();
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([
      [ID, "echo 1", "pty-1"], [ID, "\recho 2\r", "pty-1"],
    ]);
  });

  it("reports a delayed write error only to the newly attached view", async () => {
    const first = Promise.withResolvers<void>();
    ipcMocks.terminalWrite.mockReturnValueOnce(first.promise);
    await mount();
    xtermMocks.instances[0].emitData("x");
    await unmount();
    await mount();
    await act(async () => first.reject(new Error("write denied")));
    expect(container?.textContent).toContain("write denied");
    expect(ipcMocks.terminalOpen).toHaveBeenCalledOnce();
  });

  it("restart_invalidates_input_before_close_ack", async () => {
    const first = Promise.withResolvers<void>();
    const closing = Promise.withResolvers<void>();
    await mount();
    useTerminalStore.setState({
      open: true,
      tabsByWorkspace: { [CWD]: [{ id: ID, purpose: "interactive" }] },
      activeByWorkspace: { [CWD]: ID },
    });
    localStorage.setItem("ccgui-next.launchTerminal.interactive." + CWD, JSON.stringify(ID));
    ipcMocks.terminalWrite.mockReturnValueOnce(first.promise);
    ipcMocks.terminalClose.mockReturnValueOnce(closing.promise);
    ipcMocks.terminalOpen.mockResolvedValueOnce({ instanceId: "pty-2", host: null });
    xtermMocks.instances[0].emitData("first");
    xtermMocks.instances[0].emitData("stale\r");
    const running = runLaunchScript(CWD, {
      id: "run", shell: "default", label: "", script: "script\r\n",
    });
    expect(ipcMocks.terminalClose).toHaveBeenCalledExactlyOnceWith(ID);
    await act(async () => first.reject(new Error("Terminal session not found")));
    xtermMocks.instances[0].emitData("during close");
    await flush();
    expect(ipcMocks.terminalOpen).toHaveBeenCalledOnce();
    await act(async () => { closing.resolve(); await running; });
    expect(ipcMocks.terminalOpen).toHaveBeenCalledTimes(2);
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([
      [ID, "first", "pty-1"], [ID, "script\r", "pty-2"],
    ]);
  });

  it("respawns the shell and resends input after the PTY session is gone", async () => {
    await mount();
    ipcMocks.terminalWrite.mockRejectedValueOnce(new Error("Terminal session not found"));
    const term = xtermMocks.instances[0];
    await act(async () => {
      term.emitData("x");
    });
    await flush();
    await flush();
    expect(ipcMocks.terminalOpen).toHaveBeenCalledTimes(2);
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([
      [ID, "x", "pty-1"],
      [ID, "x", "pty-1"],
    ]);
  });

  it("does not deliver queued bytes to a script that replaced their original shell", async () => {
    await mount();
    const blocked = Promise.withResolvers<void>();
    ipcMocks.terminalWrite.mockImplementationOnce(() => blocked.promise);
    const term = xtermMocks.instances[0];
    await act(async () => { term.emitData("first"); });
    expect(ipcMocks.terminalWrite).toHaveBeenCalledOnce();
    await act(async () => { term.emitData("old input\r"); });
    markTerminalClosed(ID, "pty-1");
    ipcMocks.terminalOpen.mockResolvedValueOnce({ instanceId: "pty-2", host: null });
    await openTerminalSession({ id: ID, cwd: CWD, cols: 80, rows: 24 });
    await act(async () => { term.emitData("new"); blocked.resolve(); });
    await flush();
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([
      [ID, "first", "pty-1"], [ID, "new", "pty-2"],
    ]);
  });

  it("opens after EOF before sending input, never writing without an instance", async () => {
    await mount();
    markTerminalClosed(ID, "pty-1");
    ipcMocks.terminalOpen.mockResolvedValueOnce({ instanceId: "pty-2", host: null });
    await act(async () => { xtermMocks.instances[0].emitData("new"); });
    expect(ipcMocks.terminalWrite.mock.calls).toEqual([[ID, "new", "pty-2"]]);
  });

  it("buffers while hidden, replays once and drops terminal output after the tab closes", async () => {
    await mount();
    output.deliver([{ id: ID, instanceId: "pty-1", terminated: false, data: "中文" }]);
    await unmount();
    output.deliver([{ id: ID, instanceId: "pty-1", terminated: false, data: "🙂" }]);
    await mount();
    expect(xtermMocks.instances[0].writes).toEqual(["中文"]);
    expect(xtermMocks.instances[1].writes).toEqual(["中文🙂"]);
    await unmount();
    clearTerminalSessionState(ID);
    output.deliver([{ id: ID, instanceId: "pty-1", terminated: false, data: "stale" }]);
    expect(terminalBacklog(ID)).toBe("");
  });

  it("does not start a bounded replay in the middle of an emoji", async () => {
    await mount();
    output.deliver([{ id: ID, instanceId: "pty-1", terminated: false, data: "🙂" + "x".repeat(199_999) }]);
    const backlog = terminalBacklog(ID);
    expect(backlog.length).toBeLessThanOrEqual(200_000);
    expect(backlog.charAt(0)).toBe("x");
    expect(backlog.endsWith("xxx")).toBe(true);
  });

  it("does not resurrect a closed tab when a write fails after teardown", async () => {
    const pending = Promise.withResolvers<void>();
    ipcMocks.terminalWrite.mockReturnValueOnce(pending.promise);
    await mount();
    xtermMocks.instances[0].emitData("first");
    xtermMocks.instances[0].emitData("queued");
    clearTerminalSessionState(ID);
    await unmount();
    await act(async () => pending.reject(new Error("Terminal session not found")));
    expect(ipcMocks.terminalOpen).toHaveBeenCalledTimes(1);
    expect(ipcMocks.terminalWrite).toHaveBeenCalledExactlyOnceWith(ID, "first", "pty-1");
  });

  it("retires a PTY that opens after the tab was removed", async () => {
    const pending = Promise.withResolvers<{ instanceId: string; host: null }>();
    ipcMocks.terminalOpen.mockReturnValueOnce(pending.promise);
    await mount();
    clearTerminalSessionState(ID);
    await unmount();
    await act(async () => pending.resolve({ instanceId: "late", host: null }));
    expect(ipcMocks.terminalClose).toHaveBeenCalledExactlyOnceWith(ID);
    expect(hasTerminalSession(ID)).toBe(false);
  });

  it("keeps a PTY that opens after the dock was only hidden", async () => {
    const pending = Promise.withResolvers<{ instanceId: string; host: null }>();
    ipcMocks.terminalOpen.mockReturnValueOnce(pending.promise);
    await mount();
    await unmount();
    await act(async () => pending.resolve({ instanceId: "late", host: null }));
    expect(ipcMocks.terminalClose).not.toHaveBeenCalled();
    expect(ipcMocks.terminalResize).not.toHaveBeenCalled();
  });
});
