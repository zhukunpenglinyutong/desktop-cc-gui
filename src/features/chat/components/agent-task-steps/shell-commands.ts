import type { Message } from "@/lib/ipc";
import { argText, topLevelResultText } from "./history";
import type { CommandTaskLabel, MainFlowStepState } from "./types";

export function commandArgument(value: unknown): string | undefined {
  if (typeof value === "string") return value;
  if (!value || typeof value !== "object") return;
  const args = value as Record<string, unknown>;
  const command = args.command ?? args.cmd ?? args.script;
  if (typeof command === "string") return command;
  if (Array.isArray(command) && command.every((part) => typeof part === "string")) {
    return command.map((part, index) => index === 0 && /\s/.test(part) ? `"${part}"` : part).join(" ");
  }
}

export function commandHead(command: string) {
  const token = /^\s*(?:&\s+)?(?:"([^"]+)"|'([^']+)'|([^\s"']+))\s*/.exec(command);
  const executable = token?.[1] ?? token?.[2] ?? token?.[3] ?? "";
  return {
    name: executable.split(/[\\/]+/).at(-1)!.toLowerCase().replace(/\.exe$/, ""),
    rest: token ? command.slice(token[0].length) : "",
  };
}

export const SHELLS = /^(?:powershell|pwsh|cmd|bash|sh|zsh|dash|ksh|fish)$/;
export const COMMAND_TOOLS = /^(?:shell|shell_command|run_shell_command|exec|exec_command|run_command|terminal|command|command_execution)$/;

function unwrapShellCommand(command: string) {
  let { name, rest } = commandHead(command);
  let shell: string | undefined;
  for (let i = 0; i < 4 && SHELLS.test(name); i++) {
    const flag = /^(?:powershell|pwsh)$/.test(name)
      ? /(?:^|\s)-(?:command|c)\s+/i
      : name === "cmd" ? /(?:^|\s)\/[ck]\s+/i : /(?:^|\s)-[a-z]*c\s+/i;
    const payload = flag.exec(rest);
    if (!payload) break;
    shell = name;
    const body = rest.slice(payload.index + payload[0].length).trim();
    const quote = body[0];
    ({ name, rest } = commandHead((quote === '"' || quote === "'") && body.endsWith(quote) ? body.slice(1, -1) : body));
  }
  return { name, rest, shell };
}

/** Only recognized executables and verbs appear outside the inspector. */
export function commandTitle(command: string): string | undefined {
  let { name, rest } = unwrapShellCommand(command);
  if (/^(?:pnpm|npm|npx|yarn|bun)$/.test(name)) {
    const verb = /^(?:run|exec|x)\s+/.exec(rest)?.[0];
    const next = commandHead(rest.slice(verb?.length ?? 0));
    if (/^(?:dev|watch|serve|start|preview|test|build|check)$/.test(next.name)) return next.name;
    ({ name, rest } = next);
  }
  const verb = /^(test|build|check|lint|clippy|dev|watch|serve|start|preview)(?:\s|$)/i.exec(rest)?.[1]?.toLowerCase();
  if (verb && /^(?:cargo|go|dotnet|tauri|next|vite|npm|pnpm|yarn|bun)$/.test(name)) return name + " " + verb;
  if (/^(?:pytest|vitest|jest|ctest|tsc|eslint|vite|storybook)$/.test(name)) return name;
}

export function persistentCommand(command: string): boolean {
  const title = commandTitle(command);
  return title !== undefined && /(?:^| )(?:dev|watch|serve|preview|start|vite|storybook)$/.test(title);
}

/** Native history names the tool, older app-server and exec rows use the
 * command itself (possibly truncated). Keep the wrapper for the inspector
 * and for shell-specific quoting rules when checking an rg exit. */
export function codexCommand(row: Message): string | undefined {
  if (row.role !== "tool") return;
  const title = row.text.split("·", 1)[0].trim();
  const args = row.args && typeof row.args === "object" ? row.args as Record<string, unknown> : undefined;
  if (args?.server || args?.tool || /^mcp__/i.test(title)) return;
  const command = argText(commandArgument(row.args));
  const name = title.toLowerCase().replace(/-/g, "_");
  if (COMMAND_TOOLS.test(name) || name === "commandexecution") return command ?? title;
  if (!title) return command;
  if (command?.startsWith(title)) return command;
  const { name: executable, rest } = commandHead(title);
  if (SHELLS.test(executable) || RIPGREP.test(executable) || commandTitle(title) ||
      (rest && commandTaskLabel(title) !== "runCommand")) {
    return command ?? row.text.trim();
  }
}

export function shortTaskTitle(text: string): string {
  const title = text.split(/\r?\n/).find((line) => line.trim())?.trim().replace(/^#+\s*/, "") ?? "";
  const chars = Array.from(title);
  return chars.length > 42 ? chars.slice(0, 41).join("") + "…" : title;
}

export function taskToolName(text: string): string {
  const value = text.split("·")[0].trim();
  return /^[\w./:-]{1,80}$/.test(value) && !/^(?:[A-Za-z]:|\/)/.test(value) ? value : "shell";
}

export function commandTaskLabel(command: string): CommandTaskLabel {
  const { name, rest } = unwrapShellCommand(command);
  if (/^(?:rg|grep|ag|fd|find|findstr|select-string)$/.test(name) || name === "git" && /^grep\b/i.test(rest)) {
    return "searchCode";
  }
  if (/^(?:cat|head|tail|type|ls|dir|get-content|get-childitem)$/.test(name) || name === "sed" && /^-n\b/.test(rest)) {
    return "readFiles";
  }
  if (/^(?:apply_patch|set-content|add-content|out-file)$/.test(name) || name === "sed" && /^-i\b/.test(rest)) {
    return "editCode";
  }
  if (/^(?:get-process|get-service|tasklist|whoami|ps)$/.test(name) || name === "git" && /^status\b/i.test(rest)) {
    return "queryStatus";
  }
  const task = /^(?:(?:run|exec|x)\s+)?([a-z][\w:-]*)\b/i.exec(rest)?.[1]?.toLowerCase() ?? "";
  if (/^(?:pytest|vitest|jest|playwright|ctest)$/.test(name) ||
      /^(?:pnpm|npm|npx|yarn|bun|cargo|go|dotnet|mvn|gradle|uv)$/.test(name) &&
      /^(?:test(?::[\w-]+)?|pytest|vitest|jest|ctest)$/.test(task)) {
    return "runTests";
  }
  if (/^(?:tsc|make|cmake|eslint)$/.test(name) ||
      /^(?:pnpm|npm|npx|yarn|bun|cargo|go|dotnet|mvn|gradle|vite)$/.test(name) &&
      /^(?:build(?::[\w-]+)?|check|typecheck|lint|verify|compile|clippy|tsc|eslint)$/.test(task)) {
    return "buildCheck";
  }
  return "runCommand";
}

function outputText(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

export function commandOutput(value: unknown): { output?: string; stderr?: string } {
  const result = value && typeof value === "object" ? value as Record<string, unknown> : {};
  const nested = result.details && typeof result.details === "object" ? result.details as Record<string, unknown> : {};
  return {
    output: outputText(result.stdout) ?? outputText(nested.stdout) ?? outputText(result.aggregatedOutput) ??
      outputText(nested.output) ?? topLevelResultText(value),
    stderr: outputText(result.stderr) ?? outputText(nested.stderr),
  };
}

export const RIPGREP = /^(?:rg|ripgrep)$/;
const COMMAND_CRASH = /^(?:error|errored|declined|timed_?out|timeout)$/;
const SHELL_LAUNCH_ERROR = /command not found|CommandNotFoundException|is not recognized as (?:the name of|an internal or external command)|cannot execute|permission denied|no such file or directory|segmentation fault/i;

/** A shell wrapper can return another operation's exit code. Only accept a
 * single rg invocation, allowing operators inside quoted search patterns. */
function isRipgrepSearch(command: string): boolean {
  const { name, rest, shell } = unwrapShellCommand(command);
  if (!RIPGREP.test(name) || !rest) return false;
  const powershell = shell === "pwsh" || shell === "powershell";
  const escape = powershell ? "\x60" : shell === "cmd" ? "^" : "\\";
  let quote: string | undefined;
  for (let i = 0; i < rest.length; i++) {
    const char = rest[i];
    if (char === escape && (quote !== "'" || powershell)) {
      i++;
      continue;
    }
    if (char === quote) {
      quote = undefined;
      continue;
    }
    if (quote !== "'" && (rest.startsWith("$(", i) || (!powershell && char === "\x60"))) return false;
    if (quote) continue;
    if (char === "'" || char === '"') quote = char;
    else if (/[|&;()<>\r\n]/.test(char)) return false;
  }
  return quote === undefined;
}

function failedExit(result: unknown, command: string | undefined, codes: number[], status: string): boolean {
  if (codes.length > 0 && codes.every((code) => code === 1) && command &&
      (status === "" || status === "completed" || status === "failed") && isRipgrepSearch(command)) {
    const { output, stderr } = commandOutput(result);
    return SHELL_LAUNCH_ERROR.test(stderr ?? "") || SHELL_LAUNCH_ERROR.test(output ?? "");
  }
  return codes.some((code) => code !== 0) || status === "failed";
}

export function resultIndicatesFailure(result: unknown, command?: string): boolean {
  if (!result || typeof result !== "object") return false;
  const record = result as Record<string, unknown>;
  const status = argText(record.status)?.toLowerCase() ?? "";
  const error = record.error;
  if (record.isError === true || record.is_error === true || record.success === false || error === true ||
      Boolean(argText(error)) || (error !== null && typeof error === "object")) return true;
  if (record.killed === true || record.signal || record.exitSignal || record.signal_code ||
      COMMAND_CRASH.test(status)) return true;
  const codes = [record.exitCode, record.exit_code].filter((code) => typeof code === "number");
  return failedExit(result, command, codes, status);
}

// Native function_call_output can be a text envelope. Only the engine header
// carries an exit code. Never search through the command's own output.
function historyExitCode(text: string): number | undefined {
  const header = /^(?:Chunk ID: \S+\r?\n)?Wall time: [\d.]+ seconds\r?\nProcess exited with code (-?\d+)\r?\n(?:Original token count: \d+\r?\n)?Output:/.exec(text)
    ?? /^Exit code: (-?\d+)\r?\nWall time: [\d.]+ seconds\r?\nOutput:/.exec(text);
  return header ? Number(header[1]) : undefined;
}

/** Mirrors codex_app's handling of placeholder error and signal fields. */
function failurePayload(value: unknown): boolean {
  return value === true || !!argText(value) ||
    (value !== null && typeof value === "object" && Object.keys(value).length > 0);
}

/** A turn boundary ends activity but says nothing about the command's exit.
 * Partial and missing receipts follow the same rule until terminal evidence arrives. */
export function codexCommandState(
  row: Message, isCurrentTurn: boolean, streaming: boolean,
): MainFlowStepState | undefined {
  const command = codexCommand(row);
  if (!command) return;
  const result = row.result;
  const record = result && typeof result === "object" ? result as Record<string, unknown> : {};
  const metadata = record.metadata && typeof record.metadata === "object"
    ? record.metadata as Record<string, unknown> : undefined;
  const status = argText(record.status)?.toLowerCase() ?? "";
  const signaled = [record.signal, record.exitSignal, record.exit_signal, record.signalCode, record.signal_code]
    .some(value => typeof value === "number" ? value !== 0 : failurePayload(value));
  if (record.isError === true || record.is_error === true || record.success === false ||
      failurePayload(record.error) || failurePayload(record.failure) || record.killed === true || signaled ||
      /^(?:declined|error|errored|killed|timed_?out|timeout)$/.test(status)) return "failed";

  const codes = [
    record.exitCode, record.exit_code, metadata?.exit_code, metadata?.exitCode,
    typeof result === "string" ? historyExitCode(result) : undefined,
  ].filter((code): code is number => Number.isSafeInteger(code));
  // A stale running status on a partial receipt must not mask an actual exit.
  if (failedExit(result, command, codes, status === "failed" ? status : "")) return "failed";
  if (/^(?:stopped|interrupted|aborted|cancelled|canceled)$/.test(status)) return "stopped";
  if (status === "paused") return "paused";
  if (codes.length || record.success === true || /^(?:complete|completed|done|success|succeeded)$/.test(status)) {
    return "complete";
  }
  return isCurrentTurn && streaming ? "active" : "stopped";
}
