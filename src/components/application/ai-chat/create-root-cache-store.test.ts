import { describe, expect, it, vi } from "vitest";
import { createRootCacheStore } from "./create-root-cache-store";

async function flush() {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}

describe("createRootCacheStore", () => {
  it("serves a fresh root without refetching, then refetches after invalidate", async () => {
    const fetch = vi.fn(async (_root: string) => ["a"]);
    const { useStore, invalidate } = createRootCacheStore<string>({
      fetch,
      ttlMs: 60_000,
    });

    useStore.getState().ensure("/ws");
    await flush();
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(useStore.getState().byRoot["/ws"].entries).toEqual(["a"]);

    // Fresh within TTL: no second fetch.
    useStore.getState().ensure("/ws");
    await flush();
    expect(fetch).toHaveBeenCalledTimes(1);

    // Invalidate keeps stale rows visible until the refetch lands.
    fetch.mockResolvedValue(["b"]);
    invalidate();
    expect(useStore.getState().byRoot["/ws"].entries).toEqual(["a"]);
    useStore.getState().ensure("/ws");
    await flush();
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(useStore.getState().byRoot["/ws"].entries).toEqual(["b"]);
  });

  it("invalidate on an empty cache is a no-op", () => {
    const { useStore, invalidate } = createRootCacheStore<string>({
      fetch: async () => [],
      ttlMs: 60_000,
    });
    invalidate();
    expect(useStore.getState().byRoot).toEqual({});
  });

  // Claude can finish advertising commands while the catalog opened during
  // SessionStart is still loading. A removed workspace can also reopen at
  // the same path before its original index read settles.
  describe.each(["invalidate", "prune"] as const)("%s during a read", (action) => {
    it.each([
      ["before", "success"],
      ["before", "failure"],
      ["after", "success"],
      ["after", "failure"],
    ])("ignores the old read settling %s its replacement (%s)", async (order, outcome) => {
      const old = Promise.withResolvers<string[]>();
      const next = Promise.withResolvers<string[]>();
      const fetch = vi.fn().mockReturnValueOnce(old.promise).mockReturnValue(next.promise);
      const { useStore, prune, invalidate } = createRootCacheStore<string>({ fetch, ttlMs: 60_000 });
      const { ensure } = useStore.getState();
      ensure("/ws");
      if (action === "prune") prune("/ws");
      else invalidate();
      ensure("/ws");
      expect(fetch).toHaveBeenCalledTimes(2);

      if (order === "after") {
        next.resolve(["current"]);
        await flush();
      }
      const snapshot = useStore.getState();
      if (outcome === "success") old.resolve(["obsolete"]);
      else old.reject(new Error("obsolete"));
      await flush();
      expect(useStore.getState()).toBe(snapshot);
      ensure("/ws");
      expect(fetch).toHaveBeenCalledTimes(2);
      if (order === "before") {
        next.resolve(["current"]);
        await flush();
      }
      expect(useStore.getState().byRoot["/ws"]).toMatchObject({ entries: ["current"], status: "ready" });
    });
  });

  it("finishes an already open menu without renewing its TTL after invalidation", async () => {
    const first = Promise.withResolvers<string[]>();
    const fetch = vi.fn().mockReturnValueOnce(first.promise)
      .mockRejectedValueOnce(new Error("refresh failed")).mockResolvedValueOnce(["new"]);
    const { useStore, invalidate } = createRootCacheStore<string>({ fetch, ttlMs: 60_000 });
    const { ensure } = useStore.getState();
    ensure("/ws");
    invalidate();
    invalidate();
    first.resolve(["old"]);
    await flush();
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(useStore.getState().byRoot["/ws"]).toMatchObject({ entries: ["old"], status: "ready" });
    ensure("/ws");
    await flush();
    expect(useStore.getState().byRoot["/ws"]).toMatchObject({ entries: ["old"], status: "error" });
    ensure("/ws");
    await flush();
    expect(useStore.getState().byRoot["/ws"]).toMatchObject({ entries: ["new"], status: "ready" });
  });

  it("pruning a root leaves another root's shared read intact", async () => {
    const fetch = vi.fn(async (root: string) => [root]);
    const { useStore, prune } = createRootCacheStore({ fetch, ttlMs: 60_000 });
    const { ensure } = useStore.getState();
    ensure("/a");
    ensure("/b");
    prune("/a");
    ensure("/b");
    await flush();
    expect(fetch).toHaveBeenCalledTimes(2);
    expect(useStore.getState().byRoot["/a"]).toBeUndefined();
    expect(useStore.getState().byRoot["/b"].entries).toEqual(["/b"]);
  });
});
