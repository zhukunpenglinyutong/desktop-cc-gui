import { create } from "zustand";

/**
 * Factory for the composer pickers' per-root caches (@-mention file index,
 * `/` command catalog), both with the same stale-while-revalidate model:
 * - Entries are fetched ONCE per workspace root, then revalidated in the
 *   background after the TTL while stale entries stay visible.
 * - Concurrent ensure() calls share one in-flight fetch.
 * - A failed refresh keeps serving the stale entries; only a failed first
 *   fetch leaves the picker empty.
 * - prune() drops a removed workspace's cache so the per-root map does not
 *   accumulate every root ever opened.
 * Matching stays with each picker — pure JS over the cached entries.
 */

/** One root's cached entries: a stale-while-revalidate snapshot. */
export interface RootCache<T> {
  entries: T[];
  status: "loading" | "ready" | "error";
  fetchedAt: number;
}

interface RootCacheStore<T> {
  byRoot: Record<string, RootCache<T>>;
  /** Fetch entries for a root: once, then again only once it is stale.
   *  Never throws; failures keep the previous entries and mark "error". */
  ensure: (root: string) => void;
}

export function createRootCacheStore<T>({
  fetch,
  ttlMs,
}: {
  fetch: (root: string) => Promise<T[]>;
  ttlMs: number;
}) {
  // An invalidated read may still feed an open picker, but must neither
  // delay a new ensure() nor renew the TTL. Only the current read may settle.
  const inFlight = new Map<string, { stale: boolean }>();

  const useStore = create<RootCacheStore<T>>()((set, get) => ({
    byRoot: {},
    ensure: async (root) => {
      if (!root) return;
      const cur = get().byRoot[root];
      const pending = inFlight.get(root);
      if (pending && !pending.stale) return;
      if (cur?.status === "ready" && cur.fetchedAt && Date.now() - cur.fetchedAt < ttlMs) return;
      const request = { stale: false };
      inFlight.set(root, request);
      if (!cur) {
        set((s) => ({
          byRoot: { ...s.byRoot, [root]: { entries: [], status: "loading", fetchedAt: 0 } },
        }));
      }
      let entries: T[] | undefined;
      try {
        entries = await fetch(root);
      } catch {
        // Keep the last entries visible and allow a retry on the next open.
      }
      if (inFlight.get(root) !== request) return;
      inFlight.delete(root);
      const prev = get().byRoot[root];
      if (!prev) return;
      const next: RootCache<T> = entries
        ? { entries, status: "ready", fetchedAt: request.stale ? 0 : Date.now() }
        : { ...prev, status: "error" };
      set((s) => ({ byRoot: { ...s.byRoot, [root]: next } }));
    },
  }));

  /** Drop one workspace root's cache when its workspace is removed. */
  function prune(root: string) {
    inFlight.delete(root);
    useStore.setState((s) => {
      if (!(root in s.byRoot)) return s;
      const byRoot = { ...s.byRoot };
      delete byRoot[root];
      return { byRoot };
    });
  }

  /** Mark every cached root stale without dropping its rows: the next
   *  `ensure()` refetches immediately (stale entries stay visible meanwhile).
   *  Used when a mutation changed what the picker would list — installing a
   *  skill must not wait out the TTL. */
  function invalidate() {
    for (const request of inFlight.values()) request.stale = true;
    useStore.setState((s) => {
      const roots = Object.keys(s.byRoot);
      if (roots.length === 0) return s;
      const byRoot: Record<string, RootCache<T>> = {};
      for (const root of roots) {
        byRoot[root] = { ...s.byRoot[root], fetchedAt: 0 };
      }
      return { byRoot };
    });
  }

  return { useStore, prune, invalidate };
}
