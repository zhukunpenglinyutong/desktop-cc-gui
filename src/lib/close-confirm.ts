import { getCurrentWindow } from "@tauri-apps/api/window";
import { subscribeTauriEvent } from "@/hooks/use-tauri-event";
import i18n from "./i18n";
import { IS_MAC } from "./platform";
import { invoke, isWeb, listen } from "./transport";

/** The native host keeps the main window alive on close. Only an explicit
 * quit request (tray, command palette, or guarded macOS quit) asks the user
 * to end their sessions. The event name matches src-tauri/src/quit_guard.rs. */
const EXIT_REQUESTED_EVENT = "app://exit-requested";

let pending = false;
const listeners = new Set<() => void>();

function setPending(next: boolean) {
  if (pending === next) return;
  pending = next;
  for (const cb of listeners) cb();
}

/** useSyncExternalStore wiring for CloseConfirmDialogHost. */
export function subscribeCloseConfirm(cb: () => void): () => void {
  listeners.add(cb);
  return () => {
    listeners.delete(cb);
  };
}

export function closeConfirmPending(): boolean {
  return pending;
}

export function requestAppClose(): void {
  if (!isWeb) setPending(true);
}

export function cancelAppClose(): void {
  setPending(false);
}

/** destroy() bypasses CloseRequested and runs native process/terminal cleanup. */
export function confirmAppClose(): void {
  if (!pending) return;
  setPending(false);
  void getCurrentWindow().destroy().catch((error) => {
    console.error("[window] failed to quit", error);
  });
}

function syncTrayMenu(): void {
  void invoke<void>("configure_main_tray", {
    showLabel: i18n.t("common.showMainWindow"),
    quitLabel: i18n.t("common.quitApp"),
  }).catch((error) => {
    console.warn("[window] could not configure tray menu", error);
  });
}

let installed = false;

export function installCloseConfirm(): (() => void) | undefined {
  if (installed || isWeb) return;
  installed = true;
  const stopClose = subscribeTauriEvent(() =>
    getCurrentWindow().onCloseRequested((event) => {
      // Tauri's JS handler otherwise calls destroy() even if Rust vetoed
      // closing. Never leave a stale quit prompt behind on the next reopen.
      event.preventDefault();
      cancelAppClose();
    }),
  );
  const stopQuit = subscribeTauriEvent(() => listen(EXIT_REQUESTED_EVENT, requestAppClose));
  if (!IS_MAC) {
    syncTrayMenu();
    i18n.on("languageChanged", syncTrayMenu);
  }
  return () => {
    installed = false;
    stopClose();
    stopQuit();
    i18n.off("languageChanged", syncTrayMenu);
  };
}
