import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TerminalHostInfo } from "@/lib/ipc";

const mocks = vi.hoisted(() => ({
  backlogs: new Map<string, string>(),
  sessions: new Set<string>(),
  instanceId: "original",
  terminalWrite: vi.fn(),
  toggle: vi.fn(),
  newTab: vi.fn(),
  closeTab: vi.fn(),
  terminalState: {
    open: true,
    tabsByWorkspace: {} as Record<string, { id: string }[]>,
    activeByWorkspace: {} as Record<string, string>,
  },
}));

vi.mock("@/lib/ipc", () => ({ ipc: { terminalWrite: mocks.terminalWrite } }));
vi.mock("@/features/terminal/sessions", () => ({
  ensureTerminalOutputListener: vi.fn(),
  hasTerminalSession: (id: string) => mocks.sessions.has(id),
  getOpenedTerminal: (id: string) => mocks.sessions.has(id) ? { instanceId: mocks.instanceId } : undefined,
  terminalBacklog: (id: string) => mocks.backlogs.get(id) ?? "",
}));
vi.mock("@/features/terminal/store", () => ({
  useTerminalStore: {
    getState: () => ({
      ...mocks.terminalState,
      toggle: mocks.toggle,
      newTab: mocks.newTab,
      closeTab: mocks.closeTab,
    }),
  },
}));

import {
  buildShellInvocation,
  openDedicatedTerminalTab,
  runCliLogin,
  settleTerminalBacklog,
  waitForCliReady,
} from "./terminalLogin";

const MAC_HOST: TerminalHostInfo = { platform: "macos", shellPath: "/bin/zsh" };
const WINDOWS_HOST: TerminalHostInfo = {
  platform: "windows",
  shellPath: "C:\\Windows\\System32\\cmd.exe",
};

beforeEach(() => {
  mocks.backlogs.clear();
  mocks.sessions.clear();
  mocks.instanceId = "original";
  mocks.sessions.add("term-1");
  for (const mock of [mocks.terminalWrite, mocks.toggle, mocks.newTab, mocks.closeTab]) {
    mock.mockReset();
  }
  mocks.terminalWrite.mockResolvedValue(undefined);
  Object.assign(mocks.terminalState, {
    open: true,
    tabsByWorkspace: {},
    activeByWorkspace: { "/project": "term-1" },
  });
});

afterEach(() => vi.useRealTimers());

describe("buildShellInvocation", () => {
  it.each(["pwsh.exe", "PowerShell.EXE", "/usr/bin/pwsh"])("invokes a literal path and argv in %s", (shellPath) => {
    const host = { platform: shellPath.startsWith("/") ? "linux" : "windows", shellPath };
    expect(buildShellInvocation("C:\\Program Files\\O'Neil\\omp.exe",
      ["auth-broker", "logout", "anthropic"], host)).toBe(
      "& 'C:\\Program Files\\O''Neil\\omp.exe' 'auth-broker' 'logout' 'anthropic'",
    );
    expect(buildShellInvocation("pi", ["$x; $(test)", "a'b", ""], host)).toBe(
      "& 'pi' '$x; $(test)' 'a''b' ''",
    );
  });

  it("uses cmd quoting for the remote cmd host, including metacharacters and empty argv", () => {
    expect(buildShellInvocation("C:\\Tools\\my cli.exe", ["one & two", "", "end\\"], WINDOWS_HOST)).toBe(
      '"C:\\Tools\\my cli.exe" "one & two" "" "end\\\\"',
    );
  });

  it.each(['bad" & other', "%PATH%", "!var!"])("rejects unsafe cmd input %s", (value) => {
    expect(() => buildShellInvocation("omp", [value], WINDOWS_HOST)).toThrow();
  });

  it("uses POSIX quoting for Git Bash on a Windows host", () => {
    const host: TerminalHostInfo = {
      platform: "windows",
      shellPath: "C:\\Program Files\\Git\\bin\\bash.exe",
    };
    expect(buildShellInvocation("C:\\Tools\\it's here\\codebuddy.exe", ["o'neil", ""], host)).toBe(
      "'C:/Tools/it'\\''s here/codebuddy.exe' 'o'\\''neil' ''",
    );
  });

  it("escapes backslashes and apostrophes inside fish single quotes", () => {
    expect(buildShellInvocation("/opt/CLI's/pi", ["a\\b", "c'\\", "$var"], {
      platform: "linux", shellPath: "/usr/bin/fish",
    })).toBe("'/opt/CLI\\'s/pi' 'a\\\\b' 'c\\'\\\\' '$var'");
  });

  it("uses the host interpreter for .ps1 overrides in cmd and Git Bash", () => {
    const exe = "C:\\O'Neil Tools\\pi.ps1";
    const cmd = { ...WINDOWS_HOST, authInterpreter: "C:\\Program Files\\PowerShell\\7\\pwsh.exe" };
    expect(buildShellInvocation(exe, [], cmd)).toBe(
      '"C:\\Program Files\\PowerShell\\7\\pwsh.exe" "-NoProfile" "-File" "C:\\O\'Neil Tools\\pi.ps1"',
    );
    expect(buildShellInvocation(exe, [], { ...cmd, shellPath: "bash.exe" })).toBe(
      "'C:/Program Files/PowerShell/7/pwsh.exe' '-NoProfile' '-File' 'C:\\O'\\''Neil Tools\\pi.ps1'",
    );
    expect(() => buildShellInvocation(exe, [], WINDOWS_HOST)).toThrow();
  });

  it.each(["bash.exe", "zsh.exe", "fish.exe"])("routes batch launchers through a trusted interpreter in %s", (shellPath) => {
    const host = { ...WINDOWS_HOST, shellPath, authInterpreter: "C:\\Program Files\\PowerShell\\7\\pwsh.exe" };
    for (const [name, args] of [
      ["pi.cmd", []], ["omp.bat", ["auth-broker", "login", "demo"]], ["codebuddy.cmd", []],
    ] as const) {
      const executable = "C:\\O'Neil Tools\\" + name;
      const line = buildShellInvocation(executable, args, host);
      expect(line).toMatch(/^'C:\/Program Files\/PowerShell\/7\/pwsh.exe' '-NoProfile' '-Command' /);
      expect(line).toContain(name);
      expect(line).toContain("$LASTEXITCODE");
      expect(() => buildShellInvocation(executable, args, { ...host, authInterpreter: undefined })).toThrow();
    }
  });

  it("keeps POSIX shell metacharacters literal", () => {
    for (const value of ["/opt/$HOME;rm -rf /", "/opt/`whoami`", "/opt/a|b&c"]) {
      expect(buildShellInvocation(value, ["a b", "$x"], MAC_HOST)).toBe(`'${value}' 'a b' '$x'`);
    }
  });

  it("rejects control characters before quoting either the executable or argv", () => {
    for (const host of [MAC_HOST, WINDOWS_HOST, { platform: "windows", shellPath: "pwsh.exe" }]) {
      for (const ch of ["\0", "\r", "\n", "\t", "\x1b", "\x7f", "\x85", "\u2028", "\u2029"]) {
        expect(() => buildShellInvocation("pi" + ch, [], host)).toThrow();
        expect(() => buildShellInvocation("pi", [ch + "next"], host)).toThrow();
      }
      expect(() => buildShellInvocation(" ", [], host)).toThrow();
    }
  });
});

describe("terminal login outcomes", () => {
  it("rejects extra terminal input before starting the CLI", async () => {
    await expect(runCliLogin("term-1", "pi", "/login arg; echo other")).resolves.toBe(false);
    expect(() => buildShellInvocation("C:\\Tools\\omp.cmd", ["arg&other"], {
      platform: "windows", shellPath: "pwsh.exe",
    })).toThrow();
    await expect(runCliLogin("term-1", "pi", "/login arg\rnext")).resolves.toBe(false);
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
  });
  it("does not create a second tab when opening an empty closed dock", () => {
    mocks.terminalState.open = false;
    expect(openDedicatedTerminalTab("/project")).toBe("term-1");
    expect(mocks.toggle).toHaveBeenCalledOnce();
    expect(mocks.newTab).not.toHaveBeenCalled();
  });

  it("creates one dedicated tab when the dock already has a shell", () => {
    mocks.terminalState.open = false;
    mocks.terminalState.tabsByWorkspace = { "/project": [{ id: "existing" }] };
    openDedicatedTerminalTab("/project");
    expect(mocks.toggle).toHaveBeenCalledOnce();
    expect(mocks.newTab).toHaveBeenCalledOnce();
  });

  it("does not treat a silent terminal as settled", async () => {
    vi.useFakeTimers();
    let settled = false;
    const result = settleTerminalBacklog("term-1", 500).then((value) => {
      settled = true;
      return value;
    });
    await vi.advanceTimersByTimeAsync(250);
    expect(settled).toBe(false);
    await vi.advanceTimersByTimeAsync(250);
    await expect(result).resolves.toBe(0);
  });

  it("settles after observed output has a quiet period", async () => {
    vi.useFakeTimers();
    const result = settleTerminalBacklog("term-1", 1000);
    await vi.advanceTimersByTimeAsync(100);
    mocks.backlogs.set("term-1", "shell prompt");
    await vi.advanceTimersByTimeAsync(400);
    await expect(result).resolves.toBe("shell prompt".length);
  });

  it("fails readiness when the user closes the PTY", async () => {
    vi.useFakeTimers();
    const result = waitForCliReady("term-1", {
      instanceId: "original", baseline: "", launchCommand: "pi", engine: "pi",
    }, 1000);
    mocks.sessions.delete("term-1");
    await vi.advanceTimersByTimeAsync(200);
    await expect(result).resolves.toBe(false);
  });

  const piScreen = "pi v0.65.0\r\nesc interrupt · ctrl+c/ctrl+d clear/exit · / commands · ! bash";
  const buddyScreen = "CodeBuddy Code v2.191.0\r\n❯ Try \"fix typecheck errors\"\r\n? for shortcuts";

  it("delivers the slash command only after the CodeBuddy input UI draws across chunks", async () => {
    vi.useFakeTimers();
    mocks.backlogs.set("term-1", "prompt");
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.backlogs.set("term-1", "promptcode\x1b[");
    });
    const result = runCliLogin("term-1", "codebuddy", "/login");
    await vi.advanceTimersByTimeAsync(600);
    mocks.backlogs.set("term-1", mocks.backlogs.get("term-1") + "32mbuddy\r\nCodeBu\x1b[0mddy Code v2.191.0\r\n❯ Try \"fix typecheck errors\"\r\n? for sh");
    await vi.advanceTimersByTimeAsync(500);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
    mocks.backlogs.set("term-1", mocks.backlogs.get("term-1") + "ortcuts");
    await vi.advanceTimersByTimeAsync(500);
    await expect(result).resolves.toBe(true);
    expect(mocks.terminalWrite.mock.calls).toEqual([
      ["term-1", "codebuddy\r", "original"],
      ["term-1", "/login\r", "original"],
    ]);
  });

  it("long_powershell_failure_never_sends_slash_command", async () => {
    vi.useFakeTimers();
    const launch = "& 'C:\\Tools\\pi.ps1'";
    const prompt = "PS C:\\project> ";
    const denial = "File C:\\Tools\\pi.ps1 cannot be loaded because running scripts is disabled on this system.";
    mocks.backlogs.set("term-1", prompt);
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.backlogs.set("term-1", prompt + launch + "\r\n\x1b[31");
    });
    const result = runCliLogin("term-1", launch, "/logout");
    await vi.advanceTimersByTimeAsync(600);
    const output = mocks.backlogs.get("term-1") + "m" + denial +
      "\r\nCategoryInfo : SecurityError: (:) [], PSSecurityException\x1b[0m\r\n" + prompt;
    mocks.backlogs.set("term-1", output);
    await vi.advanceTimersByTimeAsync(16_000);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledExactlyOnceWith("term-1", launch + "\r", "original");
    expect(mocks.backlogs.get("term-1")).toContain(denial);
    expect(mocks.closeTab).not.toHaveBeenCalled();
  });

  it.each([
    ["missing interpreter", "/usr/bin/env: 'node': No such file or directory\r\n" + piScreen],
    ["execution policy", piScreen + "\r\nPSSecurityException: UnauthorizedAccess"],
    ["launch failure", piScreen + "\r\nError: launch failed"],
    ["returned PowerShell", piScreen + "\r\nPS C:\\project> "],
    ["short PowerShell prompt", piScreen + "\r\nPS> "],
    ["returned cmd", piScreen + "\r\nC:\\project>"],
    ["returned shell", piScreen + "\r\nuser@host:/project$ "],
    ["unknown UI", "unrecognized screen ".repeat(100)],
    ["wrong CLI", buddyScreen],
    ["escape payload", "\x1b]0;" + piScreen + "\x07"],
    ["silence", ""],
  ])("rejects %s and ignores the pre-launch screen", async (_name, output) => {
    vi.useFakeTimers();
    const baseline = piScreen + "\r\nshell$ ";
    mocks.backlogs.set("term-1", baseline);
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.backlogs.set("term-1", baseline + "pi\r\n" + output);
    });
    const result = runCliLogin("term-1", "pi", "/logout");
    await vi.advanceTimersByTimeAsync(16_000);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledExactlyOnceWith("term-1", "pi\r", "original");
    expect(mocks.backlogs.get("term-1")).toBe(baseline + "pi\r\n" + output);
  });

  it.each(["", "\r\n", "\r\nshell$ "])("ignores the launch echo after %j even when the quoted path contains UI hints", async (redraw) => {
    vi.useFakeTimers();
    const command = "'/opt/CodeBuddy Code v2.191.0/? for shortcuts/codebuddy'";
    mocks.backlogs.set("term-1", "shell$ ");
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.backlogs.set("term-1", "shell$ " + redraw + command.replace("CodeBuddy", "Code\x1b[32mBuddy") + "\r\n");
    });
    const result = runCliLogin("term-1", command, "/login");
    await vi.advanceTimersByTimeAsync(16_000);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
  });

  it("does not accept a prompt that returns just after a convincing screen", async () => {
    vi.useFakeTimers();
    mocks.backlogs.set("term-1", "shell$ ");
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.backlogs.set("term-1", "shell$ pi\r\n" + piScreen);
    });
    const result = runCliLogin("term-1", "pi", "/logout");
    await vi.advanceTimersByTimeAsync(400);
    mocks.backlogs.set("term-1", mocks.backlogs.get("term-1") + "\r\nshell$ ");
    await vi.advanceTimersByTimeAsync(16_000);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
  });

  it("fails instead of reporting success when the first write rejects", async () => {
    vi.useFakeTimers();
    mocks.backlogs.set("term-1", "prompt");
    mocks.terminalWrite.mockRejectedValueOnce(new Error("PTY closed"));
    const result = runCliLogin("term-1", "codebuddy", "/login");
    await vi.advanceTimersByTimeAsync(400);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
  });

  it("fails instead of reporting success when the login write rejects", async () => {
    vi.useFakeTimers();
    mocks.backlogs.set("term-1", "prompt");
    mocks.terminalWrite
      .mockImplementationOnce(async () => {
        mocks.backlogs.set("term-1", "promptcodebuddy\r\n" + buddyScreen);
      })
      .mockRejectedValueOnce(new Error("PTY closed"));
    const result = runCliLogin("term-1", "codebuddy", "/login");
    await vi.advanceTimersByTimeAsync(800);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledTimes(2);
  });

  it("does not write login after readiness times out", async () => {
    vi.useFakeTimers();
    mocks.backlogs.set("term-1", "prompt");
    const result = runCliLogin("term-1", "codebuddy", "/login");
    await vi.advanceTimersByTimeAsync(16_000);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
  });

  it("does not write login into a replacement shell after the tab closes", async () => {
    vi.useFakeTimers();
    mocks.backlogs.set("term-1", "prompt");
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.sessions.delete("term-1");
    });
    const result = runCliLogin("term-1", "codebuddy", "/login");
    await vi.advanceTimersByTimeAsync(400);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
  });

  it("does not send slash commands to another PTY reopened under the same tab id", async () => {
    vi.useFakeTimers();
    mocks.backlogs.set("term-1", "prompt");
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.instanceId = "replacement";
      mocks.backlogs.set("term-1", "prompt" + piScreen);
    });
    const result = runCliLogin("term-1", "pi", "/logout");
    await vi.advanceTimersByTimeAsync(500);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledTimes(1);
  });
});
