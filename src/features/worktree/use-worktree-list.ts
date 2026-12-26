import { useEffect } from "react";
import { errorText } from "@/lib/errors";
import { ipc } from "@/lib/ipc";
import { useWorktreeStore } from "./store";

/** Git for Windows uses forward slashes even for a backslash workspace path.
 *  Keep POSIX case and the original paths passed to IPC intact. */
export function worktreePathKey(path: string): string {
  if (/^(?:[a-z]:[\\/]|\\\\|\/\/)/i.test(path)) {
    return path.replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
  }
  return path.replace(/\/+$/, "") || "/";
}

// The sidebar and dialog can open and close independently. Only the newest
// request can publish, and only while at least one reader is mounted.
const readers = new Map<string, { count: number; request?: Promise<unknown> }>();

export function useWorktreeList(parentId?: string, path?: string, refreshKey: string | null = "") {
  const list = useWorktreeStore((s) => parentId ? s.gitByParent[parentId] : undefined);
  useEffect(() => {
    if (!parentId || !path) return;
    const entry = readers.get(parentId) ?? { count: 0 };
    entry.count++;
    readers.set(parentId, entry);
    return () => {
      if (--entry.count) return;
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
  }, [parentId, path, refreshKey]);
  return list;
}
