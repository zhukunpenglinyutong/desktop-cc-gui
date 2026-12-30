import { useEffect } from "react";
import { errorText } from "@/lib/errors";
import { ipc, type WorktreeInfo } from "@/lib/ipc";
import { useWorktreeStore } from "./store";

/** Git for Windows uses forward slashes even for a backslash workspace path.
 *  Keep POSIX case and the original paths passed to IPC intact. */
export function worktreePathKey(path: string): string {
  if (/^(?:[a-z]:[\\/]|\\\\|\/\/)/i.test(path)) {
    return path.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  }
  return path.replace(/\/+$/, "") || "/";
}

export function checkoutPaths(entry: WorktreeInfo) {
  return [entry.path, ...(entry.registeredPaths ?? [])].map(worktreePathKey);
}

// The sidebar and dialog can open and close independently. Only the newest
// request can publish, and only while at least one reader is mounted.
const readers = new Map<string, { path: string; count: number; request?: Promise<unknown> }>();

// An unregistered checkout has no workspace-list update to trigger a refresh.
// Retire its Add button immediately after Git succeeds, even on a slow re-read.
export function refreshWorktreeList(parentId: string, path: string, removedPath?: string) {
  const entry = readers.get(parentId);
  if (!entry || entry.path !== path) return;
  if (removedPath) {
    const key = worktreePathKey(removedPath);
    const { gitByParent } = useWorktreeStore.getState();
    const current = gitByParent[parentId];
    if (current) {
      const entries = current.entries.filter((w) => worktreePathKey(w.path) !== key);
      useWorktreeStore.setState({ gitByParent: { ...gitByParent, [parentId]: { ...current, entries } } });
    }
  }
  const request = ipc.gitWorktreeList(path);
  entry.request = request;
  void request.then(
    (entries) => ({ entries }),
    (error: unknown) => ({ entries: [], error: errorText(error) }),
  ).then((snapshot) => {
    if (readers.get(parentId)?.request !== request) return;
    useWorktreeStore.setState((state) => ({
      gitByParent: { ...state.gitByParent, [parentId]: snapshot },
    }));
  });
}

export function useWorktreeList(parentId?: string, path?: string, refreshKey: string | null = "") {
  const list = useWorktreeStore((s) => parentId ? s.gitByParent[parentId] : undefined);
  useEffect(() => {
    if (!parentId || !path) return;
    const current = readers.get(parentId);
    const entry = current?.path === path ? current : { path, count: 0 };
    entry.count++;
    readers.set(parentId, entry);
    return () => {
      if (--entry.count || readers.get(parentId) !== entry) return;
      readers.delete(parentId);
      useWorktreeStore.setState((state) => {
        const gitByParent = { ...state.gitByParent };
        delete gitByParent[parentId];
        return { gitByParent };
      });
    };
  }, [parentId, path]);

  useEffect(() => {
    if (!parentId || !path) return;
    const entry = readers.get(parentId)!;
    // A group restored collapsed still needs a count, but closing it is not a refresh.
    if (refreshKey === null && entry.request) return;
    refreshWorktreeList(parentId, path);
  }, [parentId, path, refreshKey]);
  return list;
}
