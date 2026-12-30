import { describe, expect, it, vi } from "vitest";
import { createInputQueue } from "./input-queue";

const isSessionGone = (error: unknown) => String(error).includes("Terminal session not found");

describe("createInputQueue", () => {
  it("writes the first chunk immediately and coalesces the rest in order", async () => {
    const gate = Promise.withResolvers<void>();
    const write = vi.fn(() => gate.promise);
    const queue = createInputQueue({ write, reopen: vi.fn(async () => {}), isSessionGone });

    const done = queue.send("a");
    void queue.send("bc");
    void queue.send("d");
    expect(write.mock.calls).toEqual([["a"]]);

    gate.resolve();
    await done;
    expect(write.mock.calls).toEqual([["a"], ["bcd"]]);
  });

  it("never starts a write while the previous one is in flight", async () => {
    const first = Promise.withResolvers<void>();
    const second = Promise.withResolvers<void>();
    const inFlight: string[] = [];
    const write = vi.fn((data: string) => {
      inFlight.push(data);
      return inFlight.length === 1 ? first.promise : second.promise;
    });
    const queue = createInputQueue({ write, reopen: vi.fn(async () => {}), isSessionGone });

    const done = queue.send("a");
    void queue.send("b");
    expect(inFlight).toEqual(["a"]);

    first.resolve();
    await first.promise;
    expect(inFlight).toEqual(["a", "b"]);
    second.resolve();
    await done;
  });

  it("reopens the session and resends the same chunk when the shell is gone", async () => {
    const write = vi
      .fn<(data: string) => Promise<void>>()
      .mockRejectedValueOnce(new Error("Terminal session not found"))
      .mockResolvedValue(undefined);
    const reopen = vi.fn(async () => {});
    const queue = createInputQueue({
      write: write as unknown as (data: string) => Promise<void>,
      reopen,
      isSessionGone,
    });

    await queue.send("x");

    expect(reopen).toHaveBeenCalledOnce();
    expect(write.mock.calls).toEqual([["x"], ["x"]]);
  });

  it("drops a chunk on an unrelated write failure and keeps accepting input", async () => {
    const write = vi
      .fn<(data: string) => Promise<void>>()
      .mockRejectedValueOnce(new Error("boom"))
      .mockResolvedValue(undefined);
    const reopen = vi.fn(async () => {});
    const queue = createInputQueue({
      write: write as unknown as (data: string) => Promise<void>,
      reopen,
      isSessionGone,
    });

    await queue.send("a");
    await queue.send("b");

    expect(reopen).not.toHaveBeenCalled();
    expect(write.mock.calls).toEqual([["a"], ["b"]]);
  });

  it.each(["write", "reopen"] as const)("cancels during %s without retry or later input", async (phase) => {
    const first = Promise.withResolvers<void>();
    const opening = Promise.withResolvers<void>();
    const write = vi.fn(() => first.promise);
    const reopen = vi.fn(() => opening.promise);
    const onError = vi.fn();
    const queue = createInputQueue({ write, reopen, isSessionGone, onError });
    const drain = queue.send("old");
    void queue.send("\r");
    if (phase === "write") queue.cancel();
    first.reject(new Error("Terminal session not found"));
    await Promise.resolve();
    expect(reopen).toHaveBeenCalledTimes(phase === "reopen" ? 1 : 0);
    queue.cancel();
    opening.resolve();
    await drain;
    await queue.send("late");
    expect(write).toHaveBeenCalledExactlyOnceWith("old");
    expect(onError).not.toHaveBeenCalled();
  });

  it("bounds recovery after a second missing-session error even with queued bytes", async () => {
    const gone = new Error("Terminal session not found");
    const write = vi.fn().mockRejectedValue(gone);
    const reopen = vi.fn(async () => {});
    const onError = vi.fn();
    const queue = createInputQueue({ write, reopen, isSessionGone, onError });
    const drain = queue.send("x");
    void queue.send("\r");
    await drain;
    expect(reopen).toHaveBeenCalledOnce();
    expect(write.mock.calls).toEqual([["x"], ["x"]]);
    expect(onError).toHaveBeenCalledExactlyOnceWith(gone);
  });

  it("keeps the script between earlier and later input during a blocked write", async () => {
    const first = Promise.withResolvers<void>();
    const calls: string[] = [];
    const write = vi.fn(async (data: string) => {
      calls.push(data);
      if (data === "first") await first.promise;
    });
    const queue = createInputQueue({ write, reopen: vi.fn(), isSessionGone });
    const drain = queue.send("first");
    void queue.send("before");
    const script = queue.submit(async () => { calls.push("script\r"); });
    const last = queue.send("after");
    void queue.send("\r");
    expect(calls).toEqual(["first"]);
    first.resolve();
    await Promise.all([drain, script, last]);
    expect(calls).toEqual(["first", "before", "script\r", "after\r"]);
  });

  it("drops a queued script and typing on cancellation", async () => {
    const first = Promise.withResolvers<void>();
    const write = vi.fn(() => first.promise);
    const script = vi.fn(async () => {});
    const queue = createInputQueue({ write, reopen: vi.fn(), isSessionGone });
    const drain = queue.send("first");
    const submitted = queue.submit(script);
    void queue.send("after");
    queue.cancel();
    first.resolve();
    await Promise.all([drain, submitted]);
    expect(write).toHaveBeenCalledExactlyOnceWith("first");
    expect(script).not.toHaveBeenCalled();
  });

  it("orders typing after a single startup command and propagates its failure without retry", async () => {
    const script = Promise.withResolvers<void>();
    const write = vi.fn(async () => {});
    const reopen = vi.fn(async () => {});
    const queue = createInputQueue({ write, reopen, isSessionGone });
    const sent = queue.submit(() => script.promise);
    const typed = queue.send("x");
    expect(write).not.toHaveBeenCalled();
    script.reject(new Error("Terminal session not found"));
    await expect(sent).rejects.toThrow("Terminal session not found");
    await typed;
    expect(reopen).not.toHaveBeenCalled();
    expect(write).toHaveBeenCalledExactlyOnceWith("x");
  });
});
