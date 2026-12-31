import { beforeEach, describe, expect, it, vi } from "vitest";
import type { TerminalOutputPayload } from "@/lib/events";
import { ipc } from "@/lib/ipc";
import {
  clearTerminalSessionState, getOpenedTerminal, hasTerminalSession, openTerminalSession,
  markTerminalClosed, restartTerminalSession, sendTerminalInput, setTerminalWriter, submitTerminalScript, terminalBacklog,
} from "./sessions";

let output: (chunks: TerminalOutputPayload[]) => void;
vi.mock("@/lib/events", () => ({
  listenTerminalOutput: vi.fn(async (handler) => {
    output = handler;
    return () => {};
  }),
}));
vi.mock("@/lib/ipc", () => ({
  ipc: { terminalOpen: vi.fn(), terminalClose: vi.fn(async () => {}), terminalWrite: vi.fn(async () => {}) },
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

  it.each([
    { early: false, split: false }, { early: false, split: true },
    { early: true, split: false }, { early: true, split: true },
  ])("keeps exactly the final text (before reply: $early, separate EOF: $split)", async ({ early, split }) => {
    const writes: string[] = [];
    setTerminalWriter(id, (data) => writes.push(data));
    const finish = () => {
      output([chunk("one", "最后🙂", !split)]);
      if (split) output([chunk("one", "", true)]);
      output([chunk("one", "duplicate", true), chunk("one", "late")]);
    };
    vi.mocked(ipc.terminalOpen).mockImplementationOnce(async () => {
      if (early) finish();
      return opened;
    });
    const result = await openTerminalSession(args);
    if (!early) finish();
    expect(result).toEqual(early ? null : opened);
    expect(getOpenedTerminal(id)).toBeUndefined();
    expect(writes).toEqual(["最后🙂"]);
    vi.mocked(ipc.terminalOpen).mockImplementationOnce(async () => {
      output([chunk("one", "stale", true), chunk("two", "new")]);
      return { ...opened, instanceId: "two" };
    });
    await openTerminalSession(args);
    output([chunk("one", "after replacement", true)]);
    expect(getOpenedTerminal(id)?.instanceId).toBe("two");
    expect(terminalBacklog(id)).toBe("最后🙂new");
    expect(writes).toEqual(["最后🙂", "new"]);
  });

  it("cancels the old drain on EOF even when a missing-session error arrives later", async () => {
    const first = Promise.withResolvers<void>();
    vi.mocked(ipc.terminalWrite).mockReturnValueOnce(first.promise);
    await openTerminalSession(args);
    const drain = sendTerminalInput(id, "one", "a");
    void sendTerminalInput(id, "one", "\r");
    output([chunk("one", "done", true)]);
    first.reject(new Error("Terminal session not found"));
    await drain;
    expect(ipc.terminalOpen).toHaveBeenCalledOnce();
    expect(ipc.terminalWrite).toHaveBeenCalledExactlyOnceWith(id, "a", "one");
    expect(terminalBacklog(id)).toBe("done");
  });

  it("lets natural recovery retry once and keeps the queued Enter behind that retry", async () => {
    const first = Promise.withResolvers<void>();
    const retry = Promise.withResolvers<void>();
    vi.mocked(ipc.terminalWrite).mockReturnValueOnce(first.promise).mockReturnValueOnce(retry.promise);
    await openTerminalSession(args);
    const replacing = Promise.withResolvers<void>();
    vi.mocked(ipc.terminalOpen).mockImplementationOnce(async () => {
      replacing.resolve();
      return { ...opened, instanceId: "two" };
    });
    const drain = sendTerminalInput(id, "one", "x");
    void sendTerminalInput(id, "one", "\r");
    first.reject(new Error("Terminal session not found"));
    await replacing.promise;
    await openTerminalSession(args);
    void sendTerminalInput(id, "two", "y");
    retry.resolve();
    await drain;
    expect(ipc.terminalOpen).toHaveBeenCalledTimes(2);
    expect(vi.mocked(ipc.terminalWrite).mock.calls).toEqual([
      [id, "x", "one"], [id, "x", "two"], [id, "\ry", "two"],
    ]);
  });

  it("retires an in-flight recovery before an intentional restart opens its replacement", async () => {
    await openTerminalSession(args);
    const recovering = Promise.withResolvers<void>();
    const reply = Promise.withResolvers<typeof opened>();
    vi.mocked(ipc.terminalOpen).mockImplementationOnce(() => {
      recovering.resolve();
      return reply.promise;
    }).mockResolvedValueOnce({ ...opened, instanceId: "three" });
    vi.mocked(ipc.terminalWrite).mockRejectedValueOnce(new Error("Terminal session not found"));
    const drain = sendTerminalInput(id, "one", "old");
    void sendTerminalInput(id, "one", "queued");
    await recovering.promise;
    const restart = restartTerminalSession(args, "one");
    await expect(openTerminalSession(args)).resolves.toBeNull();
    await expect(restartTerminalSession(args, "one")).resolves.toBeNull();
    reply.resolve({ ...opened, instanceId: "two" });
    await expect(restart).resolves.toMatchObject({ instanceId: "three" });
    await drain;
    expect(ipc.terminalClose).toHaveBeenCalledOnce();
    expect(ipc.terminalOpen).toHaveBeenCalledTimes(3);
    expect(ipc.terminalWrite).toHaveBeenCalledExactlyOnceWith(id, "old", "one");
  });

  it("does not revive an instance that terminated while its recovery reply was in flight", async () => {
    await openTerminalSession(args);
    vi.mocked(ipc.terminalWrite).mockRejectedValueOnce(new Error("Terminal session not found"));
    vi.mocked(ipc.terminalOpen).mockImplementationOnce(async () => {
      output([chunk("one", "final", true), chunk("one", "too late")]);
      return opened;
    });
    await sendTerminalInput(id, "one", "old");
    expect(ipc.terminalOpen).toHaveBeenCalledTimes(2);
    expect(getOpenedTerminal(id)).toBeUndefined();
    expect(terminalBacklog(id)).toBe("final");
    expect(ipc.terminalWrite).toHaveBeenCalledExactlyOnceWith(id, "old", "one");
  });

  it("rejects a stale script after close failure even if the same PTY remains live", async () => {
    const previous = await openTerminalSession(args);
    vi.mocked(ipc.terminalClose).mockRejectedValueOnce(new Error("close failed"));
    await expect(restartTerminalSession(args, "one")).rejects.toThrow("close failed");
    await submitTerminalScript(id, previous!, "stale\r");
    expect(ipc.terminalWrite).not.toHaveBeenCalled();
    expect(getOpenedTerminal(id)?.instanceId).toBe("one");
    await sendTerminalInput(id, "one", "fresh");
    expect(ipc.terminalWrite).toHaveBeenCalledExactlyOnceWith(id, "fresh", "one");
  });

  it("does not transfer a closing tab's restart or input to a reused ID", async () => {
    await openTerminalSession(args);
    const closing = Promise.withResolvers<void>();
    vi.mocked(ipc.terminalClose).mockReturnValueOnce(closing.promise);
    const restart = restartTerminalSession(args, "one");
    clearTerminalSessionState(id);
    const next = await openTerminalSession(args);
    closing.resolve();
    await expect(restart).resolves.toBeNull();
    expect(getOpenedTerminal(id)).toBe(next);
    expect(ipc.terminalOpen).toHaveBeenCalledTimes(2);
    expect(ipc.terminalWrite).not.toHaveBeenCalled();
  });

  it("filters installer input and never recovers a missing installer", async () => {
    const install = { ...args, purpose: "installer" as const };
    await openTerminalSession(install);
    vi.mocked(ipc.terminalWrite).mockRejectedValueOnce(new Error("Terminal session not found"));
    await sendTerminalInput(id, "one", "paste");
    await sendTerminalInput(id, "one", "x\x03y");
    await expect(openTerminalSession(install)).resolves.toBeNull();
    expect(ipc.terminalWrite).toHaveBeenCalledExactlyOnceWith(id, "\x03", "one");
    expect(ipc.terminalOpen).toHaveBeenCalledOnce();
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
