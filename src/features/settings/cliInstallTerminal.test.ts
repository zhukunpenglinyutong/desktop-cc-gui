import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  active: null as null | { workspacePath: string },
  openTerminalSession: vi.fn(),
  getOpenedTerminal: vi.fn(),
  terminalWrite: vi.fn(),
  store: {
    open: false,
    newTab: vi.fn(),
    toggle: vi.fn(),
    closeTab: vi.fn(),
    tabsByWorkspace: { "/project": [] as { id: string }[] },
  },
}));

vi.mock("@/lib/ipc", () => ({ ipc: { terminalWrite: mocks.terminalWrite } }));
vi.mock("@/features/chat/store", () => ({
  useChatStore: { getState: () => ({ active: mocks.active }) },
}));
vi.mock("@/features/terminal/store", () => ({
  useTerminalStore: { getState: () => mocks.store },
}));
vi.mock("@/features/terminal/sessions", () => ({
  openTerminalSession: mocks.openTerminalSession,
  getOpenedTerminal: mocks.getOpenedTerminal,
}));

import { launchCliInstallInTerminal } from "./cliInstallTerminal";

const opened = { instanceId: "pty-1", host: null };
beforeEach(() => {
  vi.resetAllMocks();
  mocks.active = { workspacePath: "/project" };
  mocks.store.open = false;
  mocks.store.tabsByWorkspace["/project"] = [{ id: "install-tab" }];
  mocks.store.newTab.mockReturnValue("install-tab");
  mocks.openTerminalSession.mockResolvedValue(opened);
  mocks.getOpenedTerminal.mockReturnValue(opened);
});

describe("CLI installer PTY reservation", () => {
  it("creates only an installer tab before opening the dock and never types shell input", async () => {
    const launch = await launchCliInstallInTerminal();
    expect(launch).toMatchObject({ ok: true, tab: { id: "install-tab", instanceId: "pty-1" } });
    expect(mocks.store.newTab).toHaveBeenCalledWith("/project", "installer");
    expect(mocks.store.newTab).toHaveBeenCalledBefore(mocks.store.toggle);
    expect(mocks.openTerminalSession).toHaveBeenCalledWith({
      id: "install-tab", purpose: "installer", cwd: "/project", cols: 100, rows: 30,
    });
    expect(mocks.terminalWrite).not.toHaveBeenCalled();
    expect(mocks.store.closeTab).not.toHaveBeenCalled();
  });

  it("leaves a replacement instance or finished output alone", async () => {
    mocks.store.open = true;
    const launch = await launchCliInstallInTerminal();
    if (!launch.ok) throw new Error("reservation failed");
    expect(mocks.store.toggle).not.toHaveBeenCalled();
    mocks.getOpenedTerminal.mockReturnValueOnce({ instanceId: "replacement" }).mockReturnValueOnce(undefined);
    launch.release();
    launch.release();
    expect(mocks.store.closeTab).not.toHaveBeenCalled();
    launch.release();
    expect(mocks.store.closeTab).toHaveBeenCalledWith("/project", "install-tab");
  });

  it("needs an active workspace", async () => {
    mocks.active = null;
    await expect(launchCliInstallInTerminal()).resolves.toEqual({ ok: false, reason: "no-workspace" });
    expect(mocks.store.newTab).not.toHaveBeenCalled();
  });

  it("rejects an unavailable PTY or an interactive shell", async () => {
    for (const result of [null, { instanceId: "other", host: { shellPath: "/bin/sh" } }]) {
      mocks.openTerminalSession.mockResolvedValueOnce(result);
      await expect(launchCliInstallInTerminal()).resolves.toEqual({ ok: false, reason: "terminal-unavailable" });
      expect(mocks.store.closeTab).toHaveBeenCalledWith("/project", "install-tab");
    }
  });

  it("closes its own failed reservation and preserves the spawn error", async () => {
    mocks.openTerminalSession.mockRejectedValueOnce("TERMINAL_SPAWN_FAILED");
    await expect(launchCliInstallInTerminal()).rejects.toBe("TERMINAL_SPAWN_FAILED");
    expect(mocks.store.closeTab).toHaveBeenCalledWith("/project", "install-tab");
  });
});
