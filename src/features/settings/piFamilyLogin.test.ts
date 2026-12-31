import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  terminalHostInfo: vi.fn(),
  getOpenedTerminal: vi.fn(),
  terminalWrite: vi.fn(),
  closeTab: vi.fn(),
  hasTerminalSession: vi.fn(),
  backlog: "prompt",
}));

vi.mock("@/lib/ipc", () => ({ ipc: mocks }));
vi.mock("@/features/chat/store", () => ({
  useChatStore: { getState: () => ({ active: { workspacePath: "/project" } }) },
}));
vi.mock("@/features/terminal/store", () => ({
  useTerminalStore: {
    getState: () => ({
      open: true,
      newTab: vi.fn(),
      closeTab: mocks.closeTab,
      activeByWorkspace: { "/project": "term-1" },
    }),
  },
}));
vi.mock("@/features/terminal/sessions", () => ({
  ensureTerminalOutputListener: vi.fn(),
  hasTerminalSession: mocks.hasTerminalSession,
  getOpenedTerminal: mocks.getOpenedTerminal,
  terminalBacklog: () => mocks.backlog,
}));

import { launchPiFamilyLogin } from "./piFamilyLogin";

beforeEach(() => {
  vi.useFakeTimers();
  mocks.terminalHostInfo.mockReset().mockResolvedValue({
    platform: "windows", shellPath: "pwsh.exe", authExecutable: "C:\\Tools\\pi.cmd",
  });
  mocks.getOpenedTerminal.mockReset().mockReturnValue({
    instanceId: "pty-1", host: { platform: "windows", shellPath: "pwsh.exe" },
  });
  mocks.terminalWrite.mockReset().mockResolvedValue(undefined);
  mocks.closeTab.mockReset();
  mocks.hasTerminalSession.mockReset().mockReturnValue(true);
  mocks.backlog = "prompt";
});

afterEach(() => vi.useRealTimers());

describe("Pi family login", () => {
  it("waits for the PTY, then sends Pi /login separately when the TUI draws", async () => {
    mocks.hasTerminalSession.mockReturnValue(false);
    const result = launchPiFamilyLogin("pi", "openai-codex");
    await vi.advanceTimersByTimeAsync(300);
    expect(mocks.getOpenedTerminal).not.toHaveBeenCalled();
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
    mocks.hasTerminalSession.mockReturnValue(true);
    await vi.advanceTimersByTimeAsync(2000);
    expect(mocks.getOpenedTerminal).toHaveBeenCalledWith("term-1");
    expect(mocks.terminalHostInfo).toHaveBeenCalledWith("term-1", "pi", "pty-1");
    expect(mocks.terminalWrite).toHaveBeenCalledExactlyOnceWith("term-1", "& 'C:\\Tools\\pi.cmd'\r", "pty-1");
    mocks.backlog += "& 'C:\\Tools\\pi.cmd'\r\n\x1b[1mpi\x1b[0m v0.65.0\r\nesc interrupt · ctrl+c/ctrl+d clear/exit · /\x1b[";
    await vi.advanceTimersByTimeAsync(400);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
    mocks.backlog += "0m commands · ! bash";
    await vi.advanceTimersByTimeAsync(500);
    await expect(result).resolves.toBe(true);
    expect(mocks.terminalWrite).toHaveBeenLastCalledWith("term-1", "/login openai-codex\r", "pty-1");
    expect(mocks.closeTab).not.toHaveBeenCalled();
  });

  it("keeps the failed interpreter output on the original tab", async () => {
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.backlog += "\r\n'node' is not recognized as an internal or external command.\r\nPS C:\\project> ";
    });
    const result = launchPiFamilyLogin("pi", "anthropic");
    await vi.advanceTimersByTimeAsync(16_000);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
    expect(mocks.closeTab).not.toHaveBeenCalled();
    expect(mocks.backlog).toContain("'node' is not recognized");
  });

  it("quotes a custom OMP executable and provider independently", async () => {
    mocks.terminalHostInfo.mockResolvedValue({
      platform: "windows", shellPath: "pwsh.exe", authExecutable: "C:\\Program Files\\O'Neil\\omp.exe",
    });
    await expect(launchPiFamilyLogin("omp", "a'b; $x")).resolves.toBe(true);
    expect(mocks.terminalWrite).toHaveBeenCalledExactlyOnceWith(
      "term-1", "& 'C:\\Program Files\\O''Neil\\omp.exe' 'auth-broker' 'login' 'a''b; $x'\r",
      "pty-1",
    );
  });

  it.each(["pi", "omp"] as const)("does not submit injected controls to %s", async (engine) => {
    await expect(launchPiFamilyLogin(engine, "arg\rnext")).resolves.toBe(false);
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
    expect(mocks.closeTab).toHaveBeenCalledWith("/project", "term-1");
  });

  it("does not substitute a PATH binary when the configured executable cannot be read", async () => {
    mocks.terminalHostInfo.mockRejectedValue(new Error("unavailable"));
    await expect(launchPiFamilyLogin("omp", "anthropic")).resolves.toBe(false);
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
    expect(mocks.closeTab).toHaveBeenCalledWith("/project", "term-1");
  });

  it("never types a bare command or switches PTY while resolving an auth executable", async () => {
    mocks.terminalHostInfo.mockResolvedValueOnce({ platform: "windows", shellPath: "cmd.exe" });
    await expect(launchPiFamilyLogin("omp", "anthropic")).resolves.toBe(false);
    mocks.getOpenedTerminal.mockReturnValueOnce({ instanceId: "old" });
    await expect(launchPiFamilyLogin("omp", "anthropic")).resolves.toBe(false);
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
  });

  it("rejects bare names even when returned by the host", async () => {
    mocks.terminalHostInfo.mockResolvedValueOnce({ platform: "windows", shellPath: "cmd.exe", authExecutable: "omp" });
    await expect(launchPiFamilyLogin("omp", "anthropic")).resolves.toBe(false);
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
  });

  it("does not close the replacement PTY on a late login failure", async () => {
    mocks.terminalWrite.mockImplementationOnce(async () => {
      mocks.getOpenedTerminal.mockReturnValue({ instanceId: "replacement" });
    });
    const result = launchPiFamilyLogin("pi", "anthropic");
    await vi.advanceTimersByTimeAsync(500);
    await expect(result).resolves.toBe(false);
    expect(mocks.terminalWrite).toHaveBeenCalledTimes(1);
    expect(mocks.closeTab).not.toHaveBeenCalled();
  });
});
