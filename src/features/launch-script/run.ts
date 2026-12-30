import { readStoredJson, writeStored } from "@/lib/storage";
import { useTerminalStore, type TerminalTab } from "@/features/terminal/store";
import type { LaunchScriptEntry } from "./launch-script";
import {
  getOpenedTerminal,
  hasTerminalTab,
  openTerminalSession,
  restartTerminalSession,
  submitTerminalScript,
} from "@/features/terminal/sessions";

/**
 * Runs a workspace startup script in a dedicated terminal tab. The launch
 * tab id is persisted so repeat runs reuse the same tab; every run restarts
 * the PTY (close + reopen) so a dead shell or a still-running process from
 * the previous run never eats the command.
 */
const launching = new WeakSet<TerminalTab>();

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
  const tabs = () => useTerminalStore.getState().tabsByWorkspace[workspacePath];
  const tab = tabs()?.find((t) => t.id === id);
  if (!tab || launching.has(tab)) return;
  const current = () => hasTerminalTab(id) && tabs()?.includes(tab);
  if (!current()) return;
  launching.add(tab);
  try {
    // The mounted view refits this placeholder size. Keep the shell purpose
    // and script syntax unchanged across machines and repeated runs.
    const args = { id, cwd: workspacePath, cols: 120, rows: 30, purpose } as const;
    const previous = getOpenedTerminal(id);
    const opened = await (previous
      ? restartTerminalSession(args, previous.instanceId)
      : openTerminalSession(args));
    if (!current()) return;
    if (!opened) throw new Error("TERMINAL_SPAWN_FAILED");
    if (getOpenedTerminal(id) !== opened) return;
    // xterm sends Enter as CR across desktop PTYs.
    const terminalInput = entry.script.replace(/\r\n|\r|\n/g, "\r").replace(/\r+$/, "");
    await submitTerminalScript(id, opened, terminalInput + "\r");
  } catch (error) {
    // A removed tab must not reopen the editor on a late close/write error.
    if (current()) throw error;
  } finally {
    launching.delete(tab);
  }
}
