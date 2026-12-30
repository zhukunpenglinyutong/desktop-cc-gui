import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { terminalHostInfo, getOpenedTerminal, terminalWrite, piFamilyAuthList, newTab, closeTab, backlog } =
  vi.hoisted(() => ({
    terminalHostInfo: vi.fn(async (_id: string, engine: string) => ({
      platform: "macos", shellPath: "/bin/zsh", authExecutable: "/opt/bin/" + engine,
    })),
    getOpenedTerminal: vi.fn(() => ({
      instanceId: "pty-1", host: { platform: "macos", shellPath: "/bin/zsh" },
    })),
    terminalWrite: vi.fn(async () => {}),
    piFamilyAuthList: vi.fn(),
    newTab: vi.fn(),
    closeTab: vi.fn(),
    backlog: vi.fn(() => "prompt"),
  }));

vi.mock("@/lib/ipc", () => ({
  ipc: { terminalHostInfo, terminalWrite, piFamilyAuthList },
}));
vi.mock("@/features/chat/store", () => ({
  useChatStore: { getState: () => ({ active: { workspacePath: "/project" } }) },
}));
vi.mock("@/features/terminal/store", () => ({
  useTerminalStore: {
    getState: () => ({
      open: true,
      newTab,
      closeTab,
      tabsByWorkspace: { "/project": [{ id: "existing" }, { id: "term-1" }] },
      activeByWorkspace: { "/project": "term-1" },
    }),
  },
}));
vi.mock("@/features/terminal/sessions", () => ({
  ensureTerminalOutputListener: vi.fn(),
  hasTerminalSession: () => true,
  getOpenedTerminal,
  terminalBacklog: backlog,
}));

import { confirmPiFamilyLogouts, launchPiFamilyLogout, notePiFamilyLogout } from "./piFamilyLogin";

beforeEach(() => {
  backlog.mockReset();
  terminalHostInfo.mockClear();
  getOpenedTerminal.mockClear();
  terminalWrite.mockClear();
  piFamilyAuthList.mockReset();
  newTab.mockClear();
  closeTab.mockClear();
});

afterEach(() => vi.useRealTimers());

describe("Pi family subscription logout", () => {
  it("runs OMP logout for the selected credential id in a new terminal tab", async () => {
    expect(await launchPiFamilyLogout("omp", "openai-codex")).toBe(true);
    expect(newTab).toHaveBeenCalledWith("/project");
    expect(terminalWrite).toHaveBeenCalledWith(
      "term-1",
      "'/opt/bin/omp' 'auth-broker' 'logout' 'openai-codex'\r", "pty-1",
    );
  });

  it("does not report a launched logout when the terminal write fails", async () => {
    terminalWrite.mockRejectedValueOnce(new Error("terminal closed"));
    await expect(launchPiFamilyLogout("omp", "anthropic")).rejects.toThrow("terminal closed");
    expect(closeTab).toHaveBeenCalledExactlyOnceWith("/project", "term-1");
  });

  it("opens the Pi logout picker without choosing an account", async () => {
    vi.useFakeTimers();
    const result = launchPiFamilyLogout("pi", "openai-codex");
    await vi.advanceTimersByTimeAsync(2500);
    expect(terminalWrite).toHaveBeenCalledExactlyOnceWith("term-1", "'/opt/bin/pi'\r", "pty-1");
    backlog.mockReturnValue("TUI".repeat(80));
    await vi.advanceTimersByTimeAsync(200);
    await expect(result).resolves.toBe(true);
    expect(terminalWrite).toHaveBeenCalledWith("term-1", "/logout\r", "pty-1");
  });

  it("closes only its tab on timeout without typing /logout into the shell", async () => {
    vi.useFakeTimers();
    const result = launchPiFamilyLogout("pi", "anthropic");
    await vi.advanceTimersByTimeAsync(18_000);
    await expect(result).resolves.toBe(false);
    expect(terminalWrite).toHaveBeenCalledTimes(1);
    expect(closeTab).toHaveBeenCalledExactlyOnceWith("/project", "term-1");
  });

  it("waits for delivery of /logout and reports a rejected write", async () => {
    vi.useFakeTimers();
    terminalWrite.mockImplementationOnce(async () => {
      backlog.mockReturnValue("TUI".repeat(80));
    }).mockRejectedValueOnce(new Error("closed"));
    const result = launchPiFamilyLogout("pi", "anthropic");
    await vi.advanceTimersByTimeAsync(500);
    await expect(result).resolves.toBe(false);
    expect(closeTab).toHaveBeenCalledWith("/project", "term-1");
  });

  it("quotes a custom binary for the host Git Bash shell", async () => {
    terminalHostInfo.mockResolvedValueOnce({
      authExecutable: "C:\\Tools\\it's here\\omp.exe",
      platform: "windows", shellPath: "C:\\Program Files\\Git\\bin\\bash.exe",
    });
    expect(await launchPiFamilyLogout("omp", "anthropic")).toBe(true);
    expect(terminalWrite).toHaveBeenCalledWith(
      "term-1",
      "'C:/Tools/it'\\''s here/omp.exe' 'auth-broker' 'logout' 'anthropic'\r", "pty-1",
    );
  });

  it("accepts logout only after every credential id for the row disappears", async () => {
    const ids = ["openai", "openai-codex"];
    notePiFamilyLogout("pi", ids);
    expect(confirmPiFamilyLogouts("pi", ["openai-codex"])).toBe(false);
    expect(confirmPiFamilyLogouts("pi", ["openai"])).toBe(false);
    expect(confirmPiFamilyLogouts("omp", [])).toBe(false);
    expect(confirmPiFamilyLogouts("pi", [])).toBe(true);
    expect(confirmPiFamilyLogouts("pi", [])).toBe(false);
    expect(piFamilyAuthList).not.toHaveBeenCalled();
  });
});
