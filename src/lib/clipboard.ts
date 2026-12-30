/**
 * navigator.clipboard is only exposed in Secure Contexts (HTTPS or localhost).
 * When CC GUI is accessed over plain HTTP via the LAN web bridge / web access
 * (e.g. http://100.66.0.1:14200), navigator.clipboard is undefined, causing
 * "TypeError: Cannot read properties of undefined (reading 'writeText')" when
 * copy buttons or menu items are clicked.
 *
 * This module provides:
 * 1. `copyText(text: string)`: safe async copy with modern Clipboard API fallback
 *    to document.execCommand('copy'), returning Promise<boolean> and never throwing.
 * 2. `copyTextWithExecCommand(text: string)`: synchronous document.execCommand fallback
 *    with offscreen textarea and activeElement restoration.
 * 3. `installClipboardPolyfill()`: ensures `navigator.clipboard.writeText` exists on
 *    navigator (or Navigator.prototype) so third-party libraries or unpatched code paths
 *    do not crash in insecure HTTP contexts.
 */

export function copyTextWithExecCommand(text: string): boolean {
  if (typeof document === "undefined" || !document.body) {
    return false;
  }

  const previousActiveElement = document.activeElement as HTMLElement | null;
  const textarea = document.createElement("textarea");

  try {
    textarea.value = text;
    textarea.style.fontSize = "12pt";
    textarea.style.position = "fixed";
    textarea.style.top = "0";
    textarea.style.left = "-9999px";
    textarea.style.width = "2em";
    textarea.style.height = "2em";
    textarea.style.padding = "0";
    textarea.style.border = "none";
    textarea.style.outline = "none";
    textarea.style.boxShadow = "none";
    textarea.style.background = "transparent";
    textarea.setAttribute("readonly", "");

    document.body.appendChild(textarea);

    textarea.focus();
    textarea.select();
    textarea.setSelectionRange(0, textarea.value.length);

    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    if (textarea.parentNode) {
      document.body.removeChild(textarea);
    }
    if (previousActiveElement && typeof previousActiveElement.focus === "function") {
      try {
        previousActiveElement.focus();
      } catch {
        // ignore
      }
    }
  }
}

// Browser writes cannot be cancelled once started. Serialize guarded export
// writes across dialog remounts and skip obsolete queued/fallback attempts.
let pendingCopy: Promise<boolean> | undefined;

export function copyText(text: string, current?: () => boolean): Promise<boolean> {
  if (!current) return writeClipboard(text);
  const start = () => current() ? writeClipboard(text, current) : Promise.resolve(false);
  const next = pendingCopy ? pendingCopy.then(start, start) : start();
  pendingCopy = next;
  const release = () => { if (pendingCopy === next) pendingCopy = undefined; };
  void next.then(release, release);
  return next;
}

async function writeClipboard(text: string, current?: () => boolean): Promise<boolean> {
  if (
    typeof navigator !== "undefined" &&
    navigator.clipboard &&
    typeof navigator.clipboard.writeText === "function"
  ) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Modern clipboard API failed (e.g. insecure context, permission denied, focus loss)
    }
  }

  return (!current || current()) && copyTextWithExecCommand(text);
}

async function writeWithFallback(text: string): Promise<void> {
  if (!copyTextWithExecCommand(text)) throw new Error("Clipboard copy failed");
}

function defineClipboardProperty(target: object, key: string, value: unknown): boolean {
  try {
    Object.defineProperty(target, key, { value, configurable: true, writable: true });
    return true;
  } catch {
    return false;
  }
}

function installMissingClipboard(nav: { clipboard?: Clipboard }): void {
  const clipboard = {
    writeText: writeWithFallback,
    readText: async (): Promise<string> => {
      throw new Error("Clipboard readText is not supported in insecure contexts");
    },
  };
  if (defineClipboardProperty(nav, "clipboard", clipboard)) return;
  try {
    nav.clipboard = clipboard as Clipboard;
    return;
  } catch {
    // Some WebViews expose a read-only accessor on the prototype.
  }
  if (typeof Navigator !== "undefined" && Navigator.prototype) {
    defineClipboardProperty(Navigator.prototype, "clipboard", clipboard);
  }
}

export function installClipboardPolyfill(): void {
  if (typeof window === "undefined" || typeof navigator === "undefined") return;
  try {
    const nav = navigator as unknown as { clipboard?: Clipboard };
    if (!nav.clipboard) {
      installMissingClipboard(nav);
    } else if (typeof nav.clipboard.writeText !== "function") {
      defineClipboardProperty(nav.clipboard, "writeText", writeWithFallback);
    }
  } catch {
    // Getter access can be denied. copyText can still use the fallback.
  }
}

// Auto-install polyfill on module evaluation
installClipboardPolyfill();
