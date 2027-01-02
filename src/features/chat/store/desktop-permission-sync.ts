import { getCurrentWebview } from "@tauri-apps/api/webview";
import { invoke, isWeb } from "@/lib/transport";
import { useChatStore } from "../store";

/** Only the main desktop composer owns the preference. Other webviews have
 * their own copy of the store and may still have the startup default. */
export function startDesktopPermissionSync() {
  if (isWeb || getCurrentWebview().label !== "main") return;

  let disposed = false;
  let sending = false;
  let retry: number | undefined;
  async function publish() {
    if (sending || disposed) return;
    window.clearTimeout(retry);
    sending = true;
    const { permission } = useChatStore.getState();
    try {
      await invoke("publish_composer_permission", { permission });
    } catch {
      if (!disposed) retry = window.setTimeout(publish, 2000);
    } finally {
      sending = false;
    }
    // Coalesce rapid switches and never let an older IPC finish last.
    if (permission !== useChatStore.getState().permission) void publish();
  }

  const unsubscribe = useChatStore.subscribe((next, prev) => {
    if (next.permission !== prev.permission) void publish();
  });
  void publish();
  return () => {
    disposed = true;
    unsubscribe();
    window.clearTimeout(retry);
  };
}
