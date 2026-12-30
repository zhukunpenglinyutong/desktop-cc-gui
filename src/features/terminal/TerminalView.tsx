import { memo, useEffect, useRef, useState } from "react";
import type { IDisposable, Terminal } from "@xterm/xterm";
import type { FitAddon } from "@xterm/addon-fit";
import { useTranslation } from "react-i18next";
import { isMacPlatform } from "@/features/shortcuts/shortcuts";
import { ipc, type TerminalPurpose } from "@/lib/ipc";
import { loadXterm, type XtermModules } from "./xterm-loader";
import { terminalFontFamily, terminalFontSize, terminalTheme } from "./appearance";
import { FONT_CHANGE_EVENT } from "@/features/settings/font";
import { TYPOGRAPHY_CHANGE_EVENT } from "@/features/settings/interface-typography";
import { createPathLinkProvider } from "./links";
import { attachInputBridge } from "./input-bridge";
import { createInputQueue } from "./input-queue";
import { TerminalContextMenu, type TerminalMenuState } from "./TerminalContextMenu";
import {
  getOpenedTerminal,
  hasTerminalSession,
  markTerminalClosed,
  hasTerminalTab,
  openTerminalSession,
  setTerminalWriter,
  terminalBacklog,
} from "./sessions";

/** PTY cols/rows wait this long after the last size change: one IPC per frame
 *  stalled the backend and made height drags feel sticky. Shared by the
 *  container observer and font/size edits (which change cell metrics without
 *  any container resize). */
const PTY_RESIZE_DEBOUNCE_MS = 150;

/** xterm measures glyphs when it opens or when font options change; a bundled
 *  webfont that has not loaded yet would bake the fallback's cell metrics into
 *  the canvas. `document.fonts.load` takes a CSS font shorthand. */
function waitForFontLoad(family: string, size: number): Promise<void> {
  const fonts = typeof document !== "undefined" ? document.fonts : undefined;
  if (!fonts || typeof fonts.load !== "function") return Promise.resolve();
  try {
    return fonts.load(`${size}px ${family}`).then(
      () => undefined,
      () => undefined,
    );
  } catch {
    // Unparseable shorthand: nothing to wait on; the caller re-measures anyway.
    return Promise.resolve();
  }
}

function terminalLayout(term: Terminal, fit: FitAddon, id: string) {
  let disposed = false;
  let resizeTimer: number | undefined;
  const safeFit = () => {
    try {
      fit.fit();
    } catch {
      // Zero-size host mid-layout; the next ResizeObserver tick refits.
    }
  };

  // Debounced PTY size sync. Fit every frame so the canvas tracks drags, but
  // only push cols/rows once the change settles.
  const schedulePtyResize = () => {
    clearTimeout(resizeTimer);
    resizeTimer = window.setTimeout(() => {
      resizeTimer = undefined;
      if (!disposed && hasTerminalSession(id)) {
        void ipc.terminalResize(id, term.cols, term.rows).catch(() => {});
      }
    }, PTY_RESIZE_DEBOUNCE_MS);
  };

  const refit = () => {
    if (disposed) return;
    safeFit();
    schedulePtyResize();
  };

  return {
    refit,
    schedulePtyResize,
    dispose() {
      disposed = true;
      clearTimeout(resizeTimer);
    },
  };
}

function watchFonts(term: Terminal, refit: () => void): IDisposable {
  let disposed = false;
  let currentFontFamily = term.options.fontFamily ?? terminalFontFamily();
  let fontLoadVersion = 0;

  // OptionsService treats an identical fontFamily assignment as a no-op, so a
  // face that finished loading after the previous measure would never be
  // picked up. Bounce through a probe stack to push xterm down its public
  // option path (re-measure char size + reset the texture atlas), then
  // restore the real family. Never touches xterm private internals.
  const remeasureFont = (family: string) => {
    term.options.fontFamily = `${family}, monospace`;
    term.options.fontFamily = family;
  };

  // Wait for the face to be usable, then re-measure. Late arrivals (unmount,
  // or a newer font choice) must not touch the live view.
  const refitAfterFontLoad = (family: string, size: number) => {
    const version = ++fontLoadVersion;
    void waitForFontLoad(family, size).then(() => {
      if (disposed || version !== fontLoadVersion) return;
      remeasureFont(family);
      refit();
    });
  };

  // Follow 设置 → 通用 → 外观 → 代码字体 changes live.
  const onFontChange = () => {
    const family = terminalFontFamily();
    const size = terminalFontSize();
    term.options.fontSize = size;
    if (family !== currentFontFamily) {
      currentFontFamily = family;
      // Assigning a new family already re-measures, but the face may not be
      // loaded yet — refitAfterFontLoad re-runs the measure once it is.
      term.options.fontFamily = family;
    } else {
      // Same family (an uploaded face finished loading): force the measure.
      remeasureFont(family);
    }
    refit();
    refitAfterFontLoad(family, size);
  };

  const onTypographyChange = () => {
    const size = terminalFontSize();
    if (term.options.fontSize === size) return;
    term.options.fontSize = size;
    refit();
    refitAfterFontLoad(currentFontFamily, size);
  };

  window.addEventListener(FONT_CHANGE_EVENT, onFontChange);
  window.addEventListener(TYPOGRAPHY_CHANGE_EVENT, onTypographyChange);
  // The bundled code font may not be ready when xterm opens.
  refitAfterFontLoad(currentFontFamily, term.options.fontSize ?? terminalFontSize());
  return {
    dispose() {
      disposed = true;
      window.removeEventListener(FONT_CHANGE_EVENT, onFontChange);
      window.removeEventListener(TYPOGRAPHY_CHANGE_EVENT, onTypographyChange);
    },
  };
}

function createTerminal(xterm: XtermModules) {
  const { Terminal } = xterm;
  const initialFontFamily = terminalFontFamily();
  const initialFontSize = terminalFontSize();
  return new Terminal({
    fontFamily: initialFontFamily,
    fontSize: initialFontSize,
    cursorBlink: true,
    scrollback: 5000,
    theme: terminalTheme(),
    // Option-as-meta so word jumps (⌥←/⌥→) reach readline on macOS.
    macOptionIsMeta: true,
    // Option+click is the reveal gesture on macOS (links.ts); xterm's
    // default alt-click-moves-cursor would fire for the same click and
    // move the shell cursor to the clicked cell. Keep the feature where
    // it cannot collide (Windows/Linux reveal with Ctrl+click).
    altClickMovesCursor: !isMacPlatform(),
  });
}

function enableWebGL(term: Terminal, xterm: XtermModules) {
  const { WebglAddon } = xterm;
  try {
    // GPU renderer; falls back to canvas when WebGL is unavailable.
    const webgl = new WebglAddon();
    webgl.onContextLoss(() => webgl.dispose());
    term.loadAddon(webgl);
  } catch {
    // Canvas renderer remains active.
  }
}

function connectTerminal(
  term: Terminal,
  id: string,
  cwd: string,
  layout: ReturnType<typeof terminalLayout>,
  purpose: TerminalPurpose,
  onError: (message: string | null) => void,
): IDisposable {
  let disposed = false;
  const openSession = async () => {
    if (!hasTerminalTab(id)) return;
    const opened = await openTerminalSession({ id, cwd, cols: term.cols, rows: term.rows, purpose });
    if (!disposed && opened) {
      layout.schedulePtyResize();
      onError(null);
    }
    return opened;
  };
  const initialOpen = openSession();
  void initialOpen.catch((error: unknown) => {
    if (!disposed) onError(String(error));
  });

  // One ordered write channel for typed input: xterm's onData plus the
  // WKWebView/IME insertion fallback (input-bridge.ts).
  // Bind before coalescing bytes. A launch script can replace the PTY
  // while an earlier write is blocked, without remounting this view.
  const queueFor = (instanceId: string) => {
    const current = () => getOpenedTerminal(id)?.instanceId === instanceId;
    const queue = createInputQueue({
      write: async (data) => {
        if (!current()) return;
        try {
          await ipc.terminalWrite(id, data, instanceId);
        } catch (e) {
          if (current() && !disposed) {
            if (!String(e).includes("Terminal session not found")) onError(String(e));
            else if (purpose === "installer") markTerminalClosed(id, instanceId);
          }
          throw e;
        }
      },
      reopen: async () => {
        if (!current()) return;
        markTerminalClosed(id, instanceId);
        try {
          const reopened = await openSession();
          if (reopened) instanceId = reopened.instanceId;
        } catch (e) {
          if (!disposed) onError(String(e));
          throw e;
        }
      },
      isSessionGone: (error) =>
        purpose !== "installer" && current() && String(error).includes("Terminal session not found"),
    });
    return { current, send: queue.send };
  };
  let inputQueue: ReturnType<typeof queueFor> | undefined;
  const input = attachInputBridge(term, async (data) => {
    if (disposed || (purpose === "installer" && !data.includes("\x03"))) return;
    try {
      const opened = getOpenedTerminal(id) ?? await (purpose === "installer" ? initialOpen : openSession());
      if (!opened || getOpenedTerminal(id)?.instanceId !== opened.instanceId) return;
      if (!inputQueue?.current()) inputQueue = queueFor(opened.instanceId);
      await inputQueue.send(purpose === "installer" ? "\x03" : data);
    } catch (e) {
      if (!disposed) onError(String(e));
    }
  });

  return {
    dispose() {
      disposed = true;
      input.dispose();
    },
  };
}

function observeTerminal(
  host: HTMLDivElement,
  term: Terminal,
  refit: () => void,
): IDisposable {
  const resize = new ResizeObserver(refit);
  const theme = new MutationObserver(() => {
    term.options.theme = terminalTheme();
  });
  resize.observe(host);
  theme.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  return {
    dispose() {
      resize.disconnect();
      theme.disconnect();
    },
  };
}

function useXterm(setError: (message: string) => void) {
  const [xterm, setXterm] = useState<XtermModules | null>(null);
  // xterm loads lazily on mount; the module-level promise caches the load,
  // so this resolves immediately for every tab after the first.
  useEffect(() => {
    let cancelled = false;
    void loadXterm()
      .then((modules) => {
        if (!cancelled) setXterm(modules);
      })
      .catch((e: unknown) => {
        if (!cancelled) setError(String(e));
      });
    return () => {
      cancelled = true;
    };
  }, []);

  return xterm;
}

/**
 * One xterm instance for the active tab; remounts per tab (key = tab id).
 * The backend PTY session persists across mounts and buffered output replays
 * into the fresh instance, so collapse/tab switches lose nothing.
 * Memoized: the dock re-renders per animation frame during height drags, and
 * an xterm re-render per frame would jank the drag.
 */
export const TerminalView = memo(function TerminalView({
  id, cwd, purpose = "interactive",
}: {
  id: string;
  cwd: string;
  purpose?: TerminalPurpose;
}) {
  const { t } = useTranslation();
  const hostRef = useRef<HTMLDivElement>(null);
  const [error, setError] = useState<string | null>(null);
  const xterm = useXterm(setError);
  const [menu, setMenu] = useState<TerminalMenuState | null>(null);
  // The live xterm instance, for the contextmenu handler outside the
  // setup effect's closure.
  const liveTermRef = useRef<Terminal | null>(null);

  useEffect(() => {
    const host = hostRef.current;
    if (!host || !xterm) return;
    const resources: IDisposable[] = [];
    const dispose = () => {
      liveTermRef.current = null;
      while (resources.length) resources.pop()?.dispose();
    };

    try {
      const term = createTerminal(xterm);
      resources.push(term);
      liveTermRef.current = term;
      const fit = new xterm.FitAddon();
      term.loadAddon(fit);
      term.open(host);
      enableWebGL(term, xterm);

      const backlog = terminalBacklog(id);
      if (backlog) term.write(backlog);
      setTerminalWriter(id, (data) => term.write(data));
      resources.push({ dispose: () => setTerminalWriter(id, null) });
      const layout = terminalLayout(term, fit, id);
      resources.push(layout);
      layout.refit();
      resources.push(connectTerminal(term, id, cwd, layout, purpose, setError));
      resources.push(watchFonts(term, layout.refit));
      resources.push(observeTerminal(host, term, layout.refit));

      // Absolute paths in output become modifier-click-to-reveal links
      // (see links.ts).
      const links = term.registerLinkProvider(
        createPathLinkProvider({
          term,
          cwd,
          onActivate: (path) => {
            void ipc.revealInFileManager(path).catch(() => {});
          },
        }),
      );
      resources.push(links);
    } catch (e: unknown) {
      dispose();
      setError(String(e));
    }

    return dispose;
  }, [xterm, id, cwd, purpose]);

  return (
    <div
      className="relative min-h-0 flex-1 bg-background-full"
      onContextMenu={(e) => {
        // Only a non-empty selection earns a menu (copy / reveal in file
        // manager); otherwise the webview default is a no-op anyway.
        const selection = liveTermRef.current?.getSelection();
        if (!selection) return;
        e.preventDefault();
        setMenu({ x: e.clientX, y: e.clientY, text: selection });
      }}
    >
      <div ref={hostRef} className="terminal-host absolute inset-0" />
      {menu && (
        <TerminalContextMenu menu={menu} cwd={cwd} onClose={() => setMenu(null)} />
      )}
      {error && (
        <div className="absolute inset-x-0 top-0 z-10 border-b border-separator-border bg-background-quaternary-error px-3 py-1.5 text-caption-1-medium text-text-error-primary">
          {t("terminal.failed", { message: error })}
        </div>
      )}
    </div>
  );
});
