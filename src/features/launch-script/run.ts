import { ipc } from "@/lib/ipc";
import { readStoredJson, writeStored } from "@/lib/storage";
import { useTerminalStore } from "@/features/terminal/store";
import type { LaunchScriptEntry } from "./launch-script";
import {
  getOpenedTerminal,
  hasTerminalTab,
  markTerminalClosed,
  openTerminalSession,
} from "@/features/terminal/sessions";

/**
 * Runs a workspace startup script in a dedicated terminal tab. The launch
 * tab id is persisted so repeat runs reuse the same tab; every run restarts
 * the PTY (close + reopen) so a dead shell or a still-running process from
 * the previous run never eats the command.
 */

/** Each shell purpose needs its own tab so a remount opens the right PTY. */
function ensureLaunchTab(workspacePath: string, purpose: "interactive" | "legacyCmd"): string {
  const store = useTerminalStore.getState();
  const key = `ccgui-next.launchTerminal.${purpose}.${workspacePath}`;
  const saved = readStoredJson(key, (value) => typeof value === "string" ? value : null);
  let id: string;
  if (saved && store.tabsByWorkspace[workspacePath]?.some((tab) => tab.id === saved && tab.purpose === purpose)) {
    store.selectTab(workspacePath, saved);
    id = saved;
  } else {
    id = store.newTab(workspacePath, purpose);
    writeStored(key, JSON.stringify(id));
  }
  // The dock is the script's output surface; toggle only ever *opens* here.
  if (!useTerminalStore.getState().open) {
    useTerminalStore.getState().toggle(workspacePath);
  }
  return id;
}

export async function runLaunchScript(workspacePath: string, entry: LaunchScriptEntry): Promise<void> {
  const purpose = entry.shell === "default" ? "interactive" : "legacyCmd";
  const id = ensureLaunchTab(workspacePath, purpose);
  const previous = getOpenedTerminal(id);
  if (previous) {
    await ipc.terminalClose(id);
    markTerminalClosed(id, previous.instanceId);
    if (!useTerminalStore.getState().tabsByWorkspace[workspacePath]?.some((tab) => tab.id === id)) return;
  }
  // terminal_open is idempotent per id, and TerminalView reopens with the
  // real cols/rows on mount and refits the PTY, so this placeholder size is
  // transient when the dock is visible.
  // Only the host knows whether this is Windows and whether the user has
  // configured a shell. Preserve the script verbatim, including cmd syntax.
  const opened = await openTerminalSession({ id, cwd: workspacePath, cols: 120, rows: 30, purpose });
  if (!hasTerminalTab(id)) return;
  if (!opened || getOpenedTerminal(id)?.instanceId !== opened.instanceId) {
    throw new Error("TERMINAL_SPAWN_FAILED");
  }
  // xterm sends Enter as CR across desktop PTYs. Normalize saved line endings
  // so each command is submitted consistently on every supported platform.
  const terminalInput = entry.script.replace(/\r\n|\r|\n/g, "\r").replace(/\r+$/, "");
  await ipc.terminalWrite(id, `${terminalInput}\r`, opened.instanceId);
}
