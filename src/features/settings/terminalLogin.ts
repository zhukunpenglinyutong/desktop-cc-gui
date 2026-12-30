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

function absoluteExecutable(path: string, platform: string): boolean {
  return platform === "windows"
    ? /^(?:[a-z]:[\\/]|[\\/]{2}[^\\/]+[\\/][^\\/]+[\\/])/i.test(path)
    : path.startsWith("/");
}

function powershellInvocation(words: readonly string[]): string {
  // Smart apostrophes delimit strings in both Windows PowerShell and pwsh.
  return "& " + words.map((word) => "'" + word.replace(/['\u2018-\u201b]/g, "$&$&") + "'").join(" ");
}

/** Build one shell command for the actual PTY, never the browser platform.
 * Slash commands belong to the TUI and must not be passed in args. */
export function buildShellInvocation(
  executable: string,
  args: readonly string[],
  host: TerminalHostInfo,
): string {
  const shell = host.shellPath.split(/[\\/]/).pop()?.toLowerCase().replace(/\.exe$/, "");
  const words = [executable, ...args];
  const powershell = shell === "pwsh" || shell === "powershell";
  const batch = host.platform === "windows" && /\.(cmd|bat)$/i.test(executable);
  if (!executable.trim() || words.some((word) => TERMINAL_CONTROL.test(word))) {
    throw new Error("Invalid terminal command");
  }
  if (batch) {
    // Even PowerShell delegates batch files to cmd, which parses the
    // expanded arguments again. Providers are identifiers, never shell text.
    if (/["%!]/.test(executable) || args.some((arg) => !/^[a-zA-Z0-9_:@./-]+$/.test(arg))) {
      throw new Error("Invalid batch command");
    }
  }
  if (host.platform === "windows" && !powershell) {
    if (/\.ps1$/i.test(executable) || (batch && shell !== "cmd")) {
      const interpreter = host.authInterpreter;
      if (!interpreter || TERMINAL_CONTROL.test(interpreter) || !absoluteExecutable(interpreter, host.platform)) {
        throw new Error("Missing PowerShell executable");
      }
      if (batch) {
        // MSYS can lose the quotes around a spaced batch path when it
        // delegates to cmd. Give a trusted PowerShell the literal invocation.
        const script = powershellInvocation(words) + "; exit $LASTEXITCODE";
        words.splice(0, words.length, interpreter, "-NoProfile", "-Command", script);
      } else {
        words.unshift(interpreter, "-NoProfile", "-File");
      }
    }
    if (shell !== "cmd") words[0] = words[0].replace(/\\/g, "/");
  }
  switch (shell) {
    case "powershell":
    case "pwsh":
      return powershellInvocation(words);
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

interface LoginTab {
  id: string;
  instanceId?: string;
  beforeLaunch?: string;
}

export function closeLoginTab(workspace: string, tab: LoginTab) {
  const current = getOpenedTerminal(tab.id);
  if (current && current.instanceId !== tab.instanceId) return;
  // A rejected launch can leave its only diagnostic in the PTY, even if it
  // already exited. Discard only unused tabs, never the user's evidence.
  if (tab.beforeLaunch !== undefined && (!current || terminalBacklog(tab.id) !== tab.beforeLaunch)) return;
  useTerminalStore.getState().closeTab(workspace, tab.id);
}

/** Bind cleanup as well as input before waiting for executable resolution. */
export async function waitForSessionHost(tab: LoginTab, engine: "pi" | "omp" | "codebuddy") {
  const { id } = tab;
  if (!(await waitForSession(id))) return null;
  const instanceId = getOpenedTerminal(id)?.instanceId;
  if (!instanceId) return null;
  tab.instanceId = instanceId;
  const host = await ipc.terminalHostInfo(id, engine, instanceId);
  if (!host.authExecutable || !absoluteExecutable(host.authExecutable, host.platform) ||
      getOpenedTerminal(id)?.instanceId !== instanceId) return null;
  tab.beforeLaunch = terminalBacklog(id);
  return { ...host, authExecutable: host.authExecutable, instanceId };
}

/**
 * Wait until the terminal output has settled, then return the backlog length.
 *
 * Taking the baseline as soon as the PTY exists raced the shell prompt:
 * `terminal_open` resolves when the shell is spawned, so the baseline was
 * usually 0. Waiting for a quiet period puts the prompt inside the baseline.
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

interface Launch {
  instanceId: string;
  baseline: string;
  launchCommand: string;
  engine: "pi" | "codebuddy";
}

// Re-read the bounded suffix so escape sequences, echoes and hints split
// across PTY events are matched together. OSC titles are not screen text.
const ANSI = /\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\))/g;
const LAUNCH_FAILURE = /\b(?:error|failed|fatal|denied|ENOENT|not recognized|not found|cannot find|no such file|bad interpreter|cannot execute)\b/i;
const POWERSHELL_FAILURE = /PSSecurityException|UnauthorizedAccess|CommandNotFoundException|ExecutionPolicy|cannot be loaded|running scripts is disabled|禁止运行脚本|无法加载文件|无法将.+识别为|找不到|拒绝访问/i;

function isShellPrompt(line: string) {
  const text = line.trim();
  // PowerShell and cmd include the current directory. A trailing percentage
  // in a TUI usage meter must not be mistaken for a zsh prompt.
  return /^(?:PS(?: .*)?|[a-z]:[\\/].*)>$/i.test(text) || /[$#]$|(?:^|\D)%$/.test(text);
}

function readiness(output: string, launch: Launch): "ready" | "wait" | "failed" {
  const plain = output.replace(ANSI, "");
  // Do not interpret the payload of an unfinished escape as visible text.
  if (plain.includes("\x1b")) return "wait";
  // A shell can redraw its prompt and echo the command on a later line.
  // Keep any diagnostic prefix, but never count the quoted path as UI text.
  const lines = plain.split(/[\r\n]+/).map((line) => {
    const text = line.trimEnd();
    if (!text.endsWith(launch.launchCommand)) return line;
    const prefix = text.slice(0, -launch.launchCommand.length);
    return isShellPrompt(prefix) ? "" : prefix;
  });
  const screen = lines.join("\n");
  const prompt = launch.baseline.replace(ANSI, "").trimEnd().split(/[\r\n]+/).pop();
  if (LAUNCH_FAILURE.test(screen) || POWERSHELL_FAILURE.test(screen) || lines.some(isShellPrompt) ||
      (prompt && screen.trimEnd().endsWith(prompt))) return "failed";

  // Pi's compact and expanded startup help both pair the version banner
  // with a slash-command hint. CodeBuddy's composer has a shortcuts footer.
  const ready = launch.engine === "pi"
    ? /\bpi v\d+\.\d+\.\d+\b/i.test(screen) && /\/\s+(?:for )?commands\b/i.test(screen)
    : /\bCodeBuddy Code\b/i.test(screen) && /\?\s+for shortcuts\b/i.test(screen);
  return ready ? "ready" : "wait";
}

export async function waitForCliReady(
  id: string,
  launch: Launch,
  timeoutMs = 15_000,
): Promise<boolean> {
  const deadline = Date.now() + timeoutMs;
  let sawScreen = false;
  while (Date.now() < deadline) {
    if (getOpenedTerminal(id)?.instanceId !== launch.instanceId) return false;
    const backlog = terminalBacklog(id);
    if (!backlog.startsWith(launch.baseline) || backlog.length - launch.baseline.length > 65_536) return false;
    const result = readiness(backlog.slice(launch.baseline.length), launch);
    if (result === "failed") return false;
    // A banner may be immediately followed by an error or shell prompt.
    if (result === "ready" && sawScreen) return true;
    sawScreen = result === "ready";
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
  await settleTerminalBacklog(id);
  if (getOpenedTerminal(id)?.instanceId !== instanceId) return false;
  const baseline = terminalBacklog(id);
  try {
    await ipc.terminalWrite(id, `${launchCommand}${ENTER}`, instanceId);
  } catch {
    return false;
  }
  // Only CodeBuddy uses a bare /login. Pi receives a provider or /logout.
  const engine = loginCommand === "/login" ? "codebuddy" : "pi";
  if (!(await waitForCliReady(id, { instanceId, baseline, launchCommand, engine }))) return false;
  if (getOpenedTerminal(id)?.instanceId !== instanceId) return false;
  try {
    await ipc.terminalWrite(id, `${loginCommand}${ENTER}`, instanceId);
  } catch {
    return false;
  }
  return true;
}
