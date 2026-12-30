/**
 * Login launch for CodeBuddy: the CLI owns the interactive OAuth/login flow,
 * so the app drives its built-in terminal: open the dock on a fresh tab,
 * wait for the PTY, then run codebuddy and trigger /login.
 */
import { useChatStore } from "@/features/chat/store";
import {
  buildShellInvocation,
  closeLoginTab,
  openDedicatedTerminalTab,
  runCliLogin,
  waitForSessionHost,
} from "./terminalLogin";

export type CodeBuddyLoginResult =
  | { ok: true }
  /** No active chat tab to host the terminal. */
  | { ok: false; reason: "no-workspace" }
  /** The terminal tab opened but its PTY never became usable. */
  | { ok: false; reason: "terminal-unavailable" };

/**
 * Open the terminal dock on exactly one fresh tab and start CodeBuddy login.
 * The result covers both PTY writes and the bounded CLI readiness wait; any
 * failure leaves diagnostic output on the original tab for inspection.
 */
export async function launchCodeBuddyLogin(): Promise<CodeBuddyLoginResult> {
  const workspacePath = useChatStore.getState().active?.workspacePath;
  if (!workspacePath) return { ok: false, reason: "no-workspace" };

  const id = openDedicatedTerminalTab(workspacePath);
  if (!id) return { ok: false, reason: "terminal-unavailable" };
  const tab = { id };
  const unavailable = (): CodeBuddyLoginResult => {
    closeLoginTab(workspacePath, tab);
    return { ok: false, reason: "terminal-unavailable" };
  };

  try {
    const host = await waitForSessionHost(tab, "codebuddy");
    if (!host) return unavailable();
    const command = buildShellInvocation(host.authExecutable, [], host);
    if (!(await runCliLogin(id, command, "/login", host.instanceId))) return unavailable();
    return { ok: true };
  } catch {
    return unavailable();
  }
}
