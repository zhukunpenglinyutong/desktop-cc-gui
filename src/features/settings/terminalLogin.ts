/**
 * Shared helpers for "run the CLI's interactive login in the built-in
 * terminal": open a dedicated tab, wait for the PTY, wait until the CLI has
 * taken over the screen, then type the login command. Engine-specific
 * launchers (pi/omp, codebuddy) supply the command sequence.
 */
import { ipc, type TerminalHostInfo } from "@/lib/ipc";
import {
  ensureTerminalOutputListener,
  getOpenedTerminal,
  hasTerminalSession,
  terminalBacklog,
} from "@/features/terminal/sessions";
import { useTerminalStore } from "@/features/terminal/store";

/** PTY Enter is CR, not LF. */
export const ENTER = "\r";

// A PTY interprets controls (including Enter and Esc) before the shell parser.
const TERMINAL_CONTROL = /[\p{Cc}\u2028\u2029]/u;

/** Build one shell command for the actual PTY, never the browser platform.
 * Slash commands belong to the TUI and must not be passed in args. */
export function buildShellInvocation(
  executable: string,
  args: readonly string[],
  host: TerminalHostInfo,
): string {
  const words = [executable, ...args];
  if (!executable.trim() || words.some((word) => TERMINAL_CONTROL.test(word))) {
    throw new Error("Invalid terminal command");
  }
  const shell = host.shellPath.split(/[\\/]/).pop()?.toLowerCase().replace(/\.exe$/, "");
  if (host.platform === "windows" && /\.(cmd|bat)$/i.test(executable)) {
    // Even PowerShell delegates batch files to cmd, which parses the
    // expanded arguments again. Providers are identifiers, never shell text.
    if (/["%!]/.test(executable) || args.some((arg) => !/^[a-zA-Z0-9_:@./-]+$/.test(arg))) {
      throw new Error("Invalid batch command");
    }
  }
  if (host.platform === "windows" && shell !== "powershell" && shell !== "pwsh" && shell !== "cmd") {
    words[0] = executable.replace(/\\/g, "/");
  }
  switch (shell) {
    case "powershell":
    case "pwsh":
      // PowerShell treats smart apostrophes as string delimiters too. A
      // quoted path alone would just print a string without the call operator.
      return "& " + words
        .map((word) => "'" + word.replace(/['\u2018-\u201b]/g, "$&$&") + "'")
        .join(" ");
    case "cmd":
      // cmd expands %variables% (and !variables! with delayed expansion)
      // even between quotes. A literal quote can also reopen shell syntax.
      if (words.some((word) => /["%!]/.test(word))) {
        throw new Error("Cannot safely quote this command in cmd");
      }
      return words.map((word) => '"' + word.replace(/\\+$/, "$&$&") + '"').join(" ");
    case "fish":
      return words.map((word) => "'" + word.replace(/['\\]/g, "\\$&") + "'").join(" ");
    case "sh":
    case "ash":
    case "bash":
    case "dash":
    case "ksh":
    case "zsh":
      return words.map((word) => "'" + word.replace(/'/g, "'\\''") + "'").join(" ");
    default:
      throw new Error("Unsupported terminal shell");
  }
}

/** Open exactly one dedicated login tab, including when a closed dock has no
 * tabs and toggle() itself creates the first one. */
export function openDedicatedTerminalTab(workspacePath: string): string | null {
  const term = useTerminalStore.getState();
  const needsNewTab =
    term.open || Boolean(term.tabsByWorkspace[workspacePath]?.length);
  if (!term.open) term.toggle(workspacePath);
  if (needsNewTab) useTerminalStore.getState().newTab(workspacePath);
  return useTerminalStore.getState().activeByWorkspace[workspacePath] || null;
}

function delay(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  setTimeout(resolve, ms);
  return promise;
}

/** Poll until TerminalView has spawned the backend PTY for `id`. */
export async function waitForSession(id: string, timeoutMs = 5000): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (hasTerminalSession(id)) return true;
    await delay(100);
  }
  return false;
}

/** Resolve the shell only once the requested tab has a live PTY. */
export async function waitForSessionHost(id: string, engine: "pi" | "omp" | "codebuddy") {
  if (!(await waitForSession(id))) return null;
  const instanceId = getOpenedTerminal(id)?.instanceId;
  if (!instanceId) return null;
  const host = await ipc.terminalHostInfo(id, engine, instanceId);
  if (!host.authExecutable || getOpenedTerminal(id)?.instanceId !== instanceId) return null;
  return { ...host, authExecutable: host.authExecutable, instanceId };
}

/**
 * Wait until the terminal output has settled, then return the backlog length.
 *
 * Taking the baseline as soon as the PTY exists raced the shell prompt:
 * `terminal_open` resolves when the shell is spawned, so the baseline was
 * usually 0, and a starship/zsh prompt (100–300 bytes of escapes) already
 * exceeded the readiness threshold below — `/login` was typed before the CLI
 * had started. Waiting for a quiet period puts the prompt inside the baseline.
 * A completely silent PTY is not "settled": wait until the bounded deadline.
 */
export async function settleTerminalBacklog(id: string, timeoutMs = 2000): Promise<number> {
  const deadline = Date.now() + timeoutMs;
  let last = terminalBacklog(id).length;
  let sawOutput = last > 0;
  let stableSince = Date.now();
  while (Date.now() < deadline) {
    await delay(100);
    const next = terminalBacklog(id).length;
    sawOutput ||= next > 0;
    if (next !== last) {
      last = next;
      stableSince = Date.now();
      continue;
    }
    if (sawOutput && Date.now() - stableSince >= 250) return last;
  }
  return terminalBacklog(id).length;
}

/**
 * Wait until the CLI has actually started before typing into it: output must
 * grow well past the echoed launch command (the CLI clears the screen and
 * draws its TUI). Timeout or a vanished PTY is a failed outcome, never
 * permission to type the next command into the shell.
 */
export async function waitForCliReady(
  id: string,
  baseline: number,
  echoLength: number,
  timeoutMs = 15_000,
  instanceId = getOpenedTerminal(id)?.instanceId,
): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  // Echo of the launch line plus shell control bytes; real CLI output (TUI
  // redraw) is far larger than this slack.
  const threshold = baseline + echoLength + 80;
  while (Date.now() < deadline) {
    if (!instanceId || getOpenedTerminal(id)?.instanceId !== instanceId) return false;
    if (terminalBacklog(id).length > threshold) return true;
    await delay(200);
  }
  return false;
}

/** Start a TUI and deliver its slash command only after real readiness output.
 * Both writes are awaited; every failure is a bounded false result so callers
 * cannot report a successful login launch after swallowed IPC errors. */
export async function runCliLogin(
  id: string,
  launchCommand: string,
  loginCommand: string,
  instanceId = getOpenedTerminal(id)?.instanceId,
): Promise<boolean> {
  if (TERMINAL_CONTROL.test(launchCommand) || TERMINAL_CONTROL.test(loginCommand)) return false;
  // A failed CLI may already have returned control to the shell.
  if (!/^\/(?:logout|login(?: [\w.:-]+)?)$/.test(loginCommand)) return false;
  if (!instanceId) return false;
  await ensureTerminalOutputListener();
  const baseline = await settleTerminalBacklog(id);
  if (getOpenedTerminal(id)?.instanceId !== instanceId) return false;
  try {
    await ipc.terminalWrite(id, `${launchCommand}${ENTER}`, instanceId);
  } catch {
    return false;
  }
  if (!(await waitForCliReady(id, baseline, launchCommand.length + ENTER.length, 15_000, instanceId))) return false;
  if (getOpenedTerminal(id)?.instanceId !== instanceId) return false;
  try {
    await ipc.terminalWrite(id, `${loginCommand}${ENTER}`, instanceId);
  } catch {
    return false;
  }
  return true;
}
