import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  active: null as null | { workspacePath: string },
  workspaces: [] as { path: string }[],
  waitForSessionHost: vi.fn(),
  openDedicatedTerminalTab: vi.fn(),
  runCliLogin: vi.fn(),
  terminalHostInfo: vi.fn(),
  terminalWrite: vi.fn(),
  getOpenedTerminal: vi.fn(),
  backlog: "PS C:\\project> ",
  closeTab: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({ ipc: mocks }));
vi.mock("@/features/terminal/sessions", () => ({
  ensureTerminalOutputListener: vi.fn(),
  hasTerminalSession: () => true,
  getOpenedTerminal: mocks.getOpenedTerminal,
  terminalBacklog: () => mocks.backlog,
}));
vi.mock("@/features/chat/store", () => ({
  useChatStore: {
    getState: () => ({ active: mocks.active, workspaces: mocks.workspaces }),
  },
}));
vi.mock("@/features/terminal/store", () => ({
  useTerminalStore: { getState: () => ({ closeTab: mocks.closeTab }) },
}));
vi.mock("./terminalLogin", async (importOriginal) => ({
  ...await importOriginal<typeof import("./terminalLogin")>(),
  openDedicatedTerminalTab: mocks.openDedicatedTerminalTab,
  runCliLogin: mocks.runCliLogin,
  waitForSessionHost: mocks.waitForSessionHost,
}));

import { launchCodeBuddyLogin } from "./codebuddyLogin";

beforeEach(() => {
  mocks.active = { workspacePath: "/project" };
  mocks.workspaces = [];
  mocks.waitForSessionHost
    .mockReset()
    .mockResolvedValue({ platform: "macos", shellPath: "/bin/zsh", instanceId: "pty", authExecutable: "/bin/codebuddy" });
  mocks.openDedicatedTerminalTab.mockReset().mockReturnValue("login-tab");
  mocks.runCliLogin.mockReset().mockResolvedValue(true);
  mocks.terminalHostInfo.mockReset().mockResolvedValue({
    platform: "windows", shellPath: "pwsh.exe", authExecutable: "C:\\Tools\\cb.exe",
  });
  mocks.getOpenedTerminal.mockReset();
  mocks.terminalWrite.mockReset();
  mocks.backlog = "PS C:\\project> ";
  mocks.closeTab.mockReset();
});

afterEach(() => vi.useRealTimers());

describe("CodeBuddy terminal login", () => {
  it.each(["ready", "denied", "replacement"])("keeps the actual CodeBuddy PTY outcome: %s", async (outcome) => {
    const real = await vi.importActual<typeof import("./terminalLogin")>("./terminalLogin");
    mocks.getOpenedTerminal.mockReturnValue({ instanceId: "pty" });
    mocks.waitForSessionHost.mockImplementation(real.waitForSessionHost);
    mocks.runCliLogin.mockImplementation(real.runCliLogin);
    vi.useFakeTimers();
    const result = launchCodeBuddyLogin();
    await vi.advanceTimersByTimeAsync(600);
    expect(mocks.terminalWrite).toHaveBeenCalledExactlyOnceWith("login-tab", "& 'C:\\Tools\\cb.exe'\r", "pty");
    mocks.backlog += "& 'C:\\Tools\\cb.exe'\r\n\x1b[1mCodeBu";
    await vi.advanceTimersByTimeAsync(600);
    expect(mocks.terminalWrite).toHaveBeenCalledOnce();
    if (outcome === "replacement") mocks.getOpenedTerminal.mockReturnValue({ instanceId: "replacement" });
    mocks.backlog += outcome === "denied"
      ? "ddy: Permission denied\r\nPS C:\\project> "
      : "ddy Code\x1b[0m v2.191.0\r\n❯ Try \"fix typecheck errors\"\r\n? for shortcuts";
    await vi.advanceTimersByTimeAsync(16_000);
    if (outcome === "ready") {
      await expect(result).resolves.toEqual({ ok: true });
      expect(mocks.terminalWrite).toHaveBeenCalledTimes(2);
      expect(mocks.terminalWrite).toHaveBeenLastCalledWith("login-tab", "/login\r", "pty");
    } else {
      await expect(result).resolves.toEqual({ ok: false, reason: "terminal-unavailable" });
      expect(mocks.terminalWrite).toHaveBeenCalledOnce();
      if (outcome === "denied") expect(mocks.backlog).toContain("Permission denied");
    }
    expect(mocks.closeTab).not.toHaveBeenCalled();
  });

  it("builds the command for the opened PTY and keeps /login out of argv", async () => {
    mocks.waitForSessionHost.mockResolvedValue({
      platform: "windows", shellPath: "pwsh.exe", instanceId: "pty", authExecutable: "C:\\Dev Tools\\O'Neil\\cb.exe",
    });
    await expect(launchCodeBuddyLogin()).resolves.toEqual({ ok: true });
    expect(mocks.waitForSessionHost).toHaveBeenCalledWith({ id: "login-tab" }, "codebuddy");
    expect(mocks.runCliLogin).toHaveBeenCalledWith(
      "login-tab", "& 'C:\\Dev Tools\\O''Neil\\cb.exe'", "/login", "pty",
    );
  });

  it("does not attempt a launch without a live PTY", async () => {
    mocks.waitForSessionHost.mockResolvedValue(null);
    await expect(launchCodeBuddyLogin()).resolves.toEqual({ ok: false, reason: "terminal-unavailable" });
    expect(mocks.runCliLogin).not.toHaveBeenCalled();
    expect(mocks.closeTab).toHaveBeenCalledWith("/project", "login-tab");
  });

  it("requires an active workspace instead of mounting an inactive workspace dock", async () => {
    mocks.active = null;
    mocks.workspaces = [{ path: "/inactive-project" }];

    await expect(launchCodeBuddyLogin()).resolves.toEqual({
      ok: false,
      reason: "no-workspace",
    });
    expect(mocks.openDedicatedTerminalTab).not.toHaveBeenCalled();
  });

  it("does not resolve success before the two-stage login flow finishes", async () => {
    const delivery = Promise.withResolvers<boolean>();
    mocks.runCliLogin.mockReturnValue(delivery.promise);
    let settled = false;
    const result = launchCodeBuddyLogin().then((outcome) => {
      settled = true;
      return outcome;
    });
    await vi.waitFor(() => expect(mocks.runCliLogin).toHaveBeenCalledOnce());
    expect(settled).toBe(false);

    delivery.resolve(true);
    await expect(result).resolves.toEqual({ ok: true });
    expect(mocks.closeTab).not.toHaveBeenCalled();
  });

  it("returns terminal-unavailable and cleans up only its tab on write or readiness failure", async () => {
    mocks.runCliLogin.mockResolvedValue(false);

    await expect(launchCodeBuddyLogin()).resolves.toEqual({
      ok: false,
      reason: "terminal-unavailable",
    });
    expect(mocks.closeTab).toHaveBeenCalledExactlyOnceWith("/project", "login-tab");
  });

  it("does not close an existing terminal when a dedicated tab could not be created", async () => {
    mocks.openDedicatedTerminalTab.mockReturnValue(null);

    await expect(launchCodeBuddyLogin()).resolves.toEqual({
      ok: false,
      reason: "terminal-unavailable",
    });
    expect(mocks.closeTab).not.toHaveBeenCalled();
    expect(mocks.runCliLogin).not.toHaveBeenCalled();
  });
});
