import { ipc } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { getOpenedTerminal } from "@/features/terminal/sessions";
import {
  buildShellInvocation,
  closeLoginTab,
  ENTER,
  openDedicatedTerminalTab,
  runCliLogin,
  waitForSessionHost,
} from "./terminalLogin";

export async function launchPiFamilyLogin(
  engine: "pi" | "omp",
  loginArg: string,
): Promise<boolean> {
  return launchPiFamilyAuth(engine, "login", loginArg);
}

export async function launchPiFamilyLogout(
  engine: "pi" | "omp",
  providerId: string,
): Promise<boolean> {
  return launchPiFamilyAuth(engine, "logout", providerId);
}

/** OMP takes a provider as argv. Pi accepts slash commands only in its TUI,
 * where /logout opens the account picker without choosing an account. */
async function launchPiFamilyAuth(
  engine: "pi" | "omp",
  action: "login" | "logout",
  provider: string,
): Promise<boolean> {
  const workspacePath = useChatStore.getState().active?.workspacePath;
  if (!workspacePath) return false;
  const id = openDedicatedTerminalTab(workspacePath);
  if (!id) return false;

  const tab = { id };
  let launched = false;
  try {
    const host = await waitForSessionHost(tab, engine);
    if (!host) return false;
    const executable = host.authExecutable;
    if (engine === "omp") {
      const command = buildShellInvocation(executable, ["auth-broker", action, provider], host);
      if (getOpenedTerminal(id)?.instanceId !== host.instanceId) return false;
      await ipc.terminalWrite(id, command + ENTER, host.instanceId);
      launched = true;
    } else {
      const command = buildShellInvocation(executable, [], host);
      const slash = action === "login" ? `/login ${provider}` : "/logout";
      launched = await runCliLogin(id, command, slash, host.instanceId);
    }
    return launched;
  } catch (error) {
    // The logout UI displays the IPC failure. Login consumes a boolean.
    if (action === "logout") throw error;
    return false;
  } finally {
    if (!launched) closeLoginTab(workspacePath, tab);
  }
}

// Rows come from the static OAuth catalog. Keep only those row identities,
// never credentials or snapshots. The terminal cannot prove a logout, so
// confirm it from the next authorized read of that engine's settings page.
const pendingLogouts: Record<"pi" | "omp", Set<readonly string[]>> = {
  pi: new Set(),
  omp: new Set(),
};

export function notePiFamilyLogout(engine: "pi" | "omp", statusIds: readonly string[]) {
  pendingLogouts[engine].add(statusIds);
}

export function confirmPiFamilyLogouts(engine: "pi" | "omp", oauthProviders: readonly string[]) {
  const pending = pendingLogouts[engine];
  let changed = false;
  for (const ids of pending) {
    if (ids.some((id) => oauthProviders.includes(id))) continue;
    pending.delete(ids);
    changed = true;
  }
  return changed;
}
