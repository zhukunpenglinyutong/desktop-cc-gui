import { ipc } from "@/lib/ipc";
import { useChatStore } from "@/features/chat/store";
import { useTerminalStore } from "@/features/terminal/store";
import {
  buildShellInvocation,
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

  let launched = false;
  try {
    const settings = await ipc.getAppSettings();
    const host = await waitForSessionHost(id);
    if (!host) return false;
    const executable = (engine === "pi" ? settings.piBin : settings.ompBin) || engine;
    if (engine === "omp") {
      const command = buildShellInvocation(executable, ["auth-broker", action, provider], host);
      await ipc.terminalWrite(id, command + ENTER);
      launched = true;
    } else {
      const command = buildShellInvocation(executable, [], host);
      const slash = action === "login" ? `/login ${provider}` : "/logout";
      launched = await runCliLogin(id, command, slash);
    }
    return launched;
  } catch (error) {
    // The logout UI displays the IPC failure. Login consumes a boolean.
    if (action === "logout") throw error;
    return false;
  } finally {
    if (!launched) useTerminalStore.getState().closeTab(workspacePath, id);
  }
}

/** A terminal write cannot report the shell command's exit status. Verify the
 * credential store instead; a timeout never counts as a successful logout. */
export async function waitForPiFamilyLogout(
  engine: "pi" | "omp",
  statusIds: readonly string[],
): Promise<boolean> {
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    await new Promise<void>((resolve) => setTimeout(resolve, 1000));
    try {
      const result = await ipc.piFamilyAuthList(engine);
      if (statusIds.every((id) => !result.oauthProviders.includes(id))) return true;
    } catch {
      // The next read may succeed; a failed read cannot prove logout.
    }
  }
  return false;
}
