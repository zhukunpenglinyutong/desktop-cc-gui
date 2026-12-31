import type { InstallTab } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { getOpenedTerminal, openTerminalSession } from "@/features/terminal/sessions";
import { useTerminalStore } from "@/features/terminal/store";

export type CliTerminalLaunch =
  | { ok: true; tab: InstallTab; release: () => void }
  | { ok: false; reason: "no-workspace" | "terminal-unavailable" };

/** Reserve a dedicated PTY without starting a shell. Settings may be open
 * before the dock mounts. The dock shares this open and replays its output. */
export async function launchCliInstallInTerminal(): Promise<CliTerminalLaunch> {
  const workspace = useChatStore.getState().active?.workspacePath;
  if (!workspace) return { ok: false, reason: "no-workspace" };

  const store = useTerminalStore.getState();
  // Creating the tab first prevents toggle from adding an interactive shell.
  const id = store.newTab(workspace, "installer");
  if (!store.open) store.toggle(workspace);
  const close = () => {
    const current = useTerminalStore.getState();
    if (current.tabsByWorkspace[workspace]?.some((tab) => tab.id === id)) {
      current.closeTab(workspace, id);
    }
  };

  try {
    const opened = await openTerminalSession({
      id, cwd: workspace, cols: 100, rows: 30, purpose: "installer",
    });
    if (!opened || opened.host !== null) {
      close();
      return { ok: false, reason: "terminal-unavailable" };
    }
    const tab = { id, instanceId: opened.instanceId };
    return {
      ok: true,
      tab,
      // Drop an unbound reservation after cancellation or failed validation.
      // A finished PTY stays in the dock for inspection.
      release: () => {
        if (getOpenedTerminal(id)?.instanceId === tab.instanceId) close();
      },
    };
  } catch (error) {
    close();
    throw error;
  }
}
