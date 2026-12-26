import { beforeEach, describe, expect, it, vi } from "vitest";
import type { TerminalOutputPayload } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import {
  clearTerminalSessionState, getOpenedTerminal, hasTerminalSession, openTerminalSession,
  markTerminalClosed, setTerminalWriter, terminalBacklog,
} from "./sessions";

let output: (chunks: TerminalOutputPayload[]) => void;
vi.mock("@/lib/events", () => ({
  listenTerminalOutput: vi.fn(async (handler) => {
    output = handler;
    return () => {};
  }),
}));
vi.mock("@/lib/ipc", () => ({
  ipc: { terminalOpen: vi.fn(), terminalClose: vi.fn(async () => {}) },
}));

const id = "tab";
const args = { id, cwd: "/project", cols: 80, rows: 24 };
const opened = { instanceId: "one", host: { platform: "windows", shellPath: "C:\\Windows\\System32\\cmd.exe" } };
const chunk = (instanceId: string, data: string, terminated = false) => ({ id, instanceId, data, terminated });

describe("instance-scoped terminal output", () => {
  beforeEach(() => {
    clearTerminalSessionState(id);
    vi.clearAllMocks();
    vi.mocked(ipc.terminalOpen).mockResolvedValue(opened);
  });

  it("replays early output and termination in order even before the open reply", async () => {
    const writes: string[] = [];
    setTerminalWriter(id, (data) => writes.push(data));
    vi.mocked(ipc.terminalOpen).mockImplementationOnce(async () => {
      output([chunk("old", "wrong", true), chunk("one", "中文"), chunk("one", "🌍", true)]);
      return opened;
    });
    await expect(openTerminalSession(args)).resolves.toBeNull();
    expect(writes.join("")).toBe("中文🌍");
    expect(terminalBacklog(id)).toBe("中文🌍");
    expect(hasTerminalSession(id)).toBe(false);
  });

  it("ignores stale, duplicate and post-close events without losing final output", async () => {
    await openTerminalSession(args);
    expect(getOpenedTerminal(id)?.host).toEqual(opened.host);
    output([chunk("one", "last", true), chunk("one", "late", true)]);
    vi.mocked(ipc.terminalOpen).mockResolvedValueOnce({ ...opened, instanceId: "two" });
    await openTerminalSession(args);
    output([chunk("one", "stale", true), chunk("two", "new")]);
    expect(terminalBacklog(id)).toBe("lastnew");
    expect(getOpenedTerminal(id)?.instanceId).toBe("two");
    clearTerminalSessionState(id);
    output([chunk("two", "late", true)]);
    expect(terminalBacklog(id)).toBe("");
  });

  it("shares an opening PTY and never reserves another installer after EOF", async () => {
    const install = { ...args, purpose: "installer" as const };
    await Promise.all([openTerminalSession(install), openTerminalSession(install)]);
    output([chunk("one", "done", true)]);
    await expect(openTerminalSession(install)).resolves.toBeNull();
    expect(ipc.terminalOpen).toHaveBeenCalledTimes(1);
    expect(terminalBacklog(id)).toBe("done");
  });

  it("rejects a conflicting purpose both during open and after it resolves", async () => {
    const pending = openTerminalSession(args);
    const installer = { ...args, purpose: "installer" as const };
    await expect(openTerminalSession(installer)).rejects.toThrow("CLI_TERMINAL_EXITED");
    await pending;
    await expect(openTerminalSession(installer)).rejects.toThrow("CLI_TERMINAL_EXITED");
    expect(ipc.terminalOpen).toHaveBeenCalledTimes(1);
    expect(getOpenedTerminal(id)).toEqual(opened);
  });

  it("discards a failed open's buffered bytes and allows an explicit retry", async () => {
    vi.mocked(ipc.terminalOpen).mockImplementationOnce(async () => {
      output([chunk("one", "failed")]);
      throw new Error("TERMINAL_SPAWN_FAILED");
    });
    await expect(openTerminalSession(args)).rejects.toThrow("TERMINAL_SPAWN_FAILED");
    expect(hasTerminalSession(id)).toBe(false);
    await openTerminalSession(args);
    markTerminalClosed(id, "previous");
    output([chunk("one", "ready")]);
    expect(terminalBacklog(id)).toBe("ready");
    expect(getOpenedTerminal(id)).toEqual(opened);
  });

  it("closes a late backend open when the tab has already been removed", async () => {
    vi.mocked(ipc.terminalOpen).mockImplementationOnce(async () => {
      clearTerminalSessionState(id);
      return opened;
    });
    await expect(openTerminalSession(args)).resolves.toBeNull();
    expect(ipc.terminalClose).toHaveBeenCalledWith(id);
    expect(hasTerminalSession(id)).toBe(false);
  });

  it("keeps valid Unicode at the scrollback boundary", async () => {
    await openTerminalSession(args);
    output([chunk("one", "😀" + "中".repeat(199_999))]);
    expect(terminalBacklog(id)).toBe("中".repeat(199_999));
  });
});
