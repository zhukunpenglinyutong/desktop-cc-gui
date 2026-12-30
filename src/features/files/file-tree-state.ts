import { ipc, type DirEntry } from "@/lib/ipc";
import type { FileActions, FilesStore } from "./file-store-types";
import { errorText } from "@/lib/errors";
import { IS_MAC } from "@/lib/platform";
import { readStoredJson, writeStored } from "@/lib/storage";
import { nextChainDir } from "./tree-chain";
import { useFileTreePreferencesStore } from "./tree-preferences";

export const FILES_ROOT_KEY = "ccgui-next.filesRoot";
export const fileTreeWorkspaceKey = (root: string) =>
  `ccgui-next.fileTreeWorkspace:${encodeURIComponent(root)}`;
let treeGeneration = 0;

/** `root` and every folder from it down to `path`, or null when `path` is
 *  outside the tree. Tree paths are built with joinPath, so below the root
 *  each segment is "/"-separated, under a drive root (`C:\`) too. */
export function treeLineage(root: string, path: string): string[] | null {
  if (!root) return null;
  if (path === root) return [root];
  const prefix = joinPath(root, "");
  if (!path.startsWith(prefix)) return null;
  const lineage = [root];
  for (const name of path.slice(prefix.length).split("/")) {
    if (!name) return null;
    lineage.push(joinPath(lineage[lineage.length - 1], name));
  }
  return lineage;
}

/** `expanded` without `dir` and every folder beneath it. */
function withoutSubtree(expanded: Record<string, true>, dir: string): Record<string, true> {
  const prefix = joinPath(dir, "");
  return Object.fromEntries(
    Object.entries(expanded).filter(([key]) => key !== dir && !key.startsWith(prefix)),
  );
}

/** The listing entry for a tree path, from its parent's loaded level. */
function treeEntry(
  state: { root: string; children: Record<string, DirEntry[]> },
  path: string,
): DirEntry | undefined {
  const lineage = treeLineage(state.root, path);
  const parent = lineage?.[lineage.length - 2];
  if (parent === undefined) return undefined;
  // Sliced, not fileName(): on macOS/Linux a name may contain "\".
  const name = path.slice(joinPath(parent, "").length);
  return state.children[parent]?.find((entry) => entry.name === name);
}

/** Expanded paths whose every folder from the root down is expanded too. */
function reachableExpanded(root: string, expanded: Record<string, true>): Record<string, true> {
  const reachable: Record<string, true> = {};
  for (const path of Object.keys(expanded)) {
    if (treeLineage(root, path)?.every((dir) => expanded[dir])) reachable[path] = true;
  }
  return reachable;
}

export function readWorkspaceExpanded(root: string): Record<string, true> {
  const saved = root ? readStoredJson(fileTreeWorkspaceKey(root), (value) => {
    if (!value || typeof value !== "object" || !Array.isArray((value as { expanded?: unknown }).expanded)) return null;
    const paths = (value as { expanded: unknown[] }).expanded;
    if (!paths.every((path) => typeof path === "string")) return null;
    return reachableExpanded(root, Object.fromEntries(paths.map((path) => [path, true])));
  }) : null;
  return saved ?? (root ? { [root]: true } : {});
}

/** Newest listing request per directory. list_dir runs off the main thread,
 *  so two listings of one directory (a refresh and a post-rename
 *  invalidate) can resolve out of order; only the newest may write.
 *  Identity also matters when a path disappears and is recreated. */
const listings = new Map<string, symbol>();
// A refresh can finish before the initial read. Its retry then owns the
// spinner, even if the superseded read finishes while that retry is pending.
const initialLoads = new Map<string, symbol>();

function retireListings(path: string) {
  for (const owners of [listings, initialLoads]) {
    for (const dir of owners.keys()) {
      if (dir === path || dir.startsWith(path + "/")) owners.delete(dir);
    }
  }
}

/** List `path` for the tree, with Git ignore flags bounded by the tree root.
 *  Resolves null (errors included) once a newer listing of the same
 *  directory has started. */
async function listTreeDir(path: string, root: string): Promise<DirEntry[] | null> {
  const owner = Symbol();
  listings.set(path, owner);
  const latest = () => listings.get(path) === owner;
  try {
    const entries = await ipc.listDir(path, { gitIgnoreRoot: root });
    return latest() ? entries : null;
  } catch (error) {
    if (!latest()) return null;
    throw error;
  } finally {
    if (latest()) listings.delete(path);
  }
}

/** Join a directory path and a child name. Backend paths are POSIX-style on
 * macOS/Linux; Rust's fs APIs also accept "/" separators on Windows. */
export function joinPath(dir: string, name: string): string {
  if (dir.endsWith("/") || dir.endsWith("\\")) return dir + name;
  return dir + "/" + name;
}

export function fileName(path: string): string {
  const idx = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return idx >= 0 ? path.slice(idx + 1) : path;
}
export function parentPath(path: string): string {
  const idx = Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"));
  return idx >= 0 ? path.slice(0, idx) : path;
}

/** Levels a refresh re-reads: the root, every loaded level reachable through
 *  entries the tree shows (collapsed ones too, so they never reopen with an
 *  old listing; Git actions rely on this), and open folders that have not
 *  loaded or failed to (the retry path). Folders hidden by the Git-ignore
 *  switch, and everything under them, are skipped. */
function refreshTargets(
  s: Pick<FilesStore, "root" | "children" | "expanded">,
  hideIgnored: boolean,
): Set<string> {
  const dirs = new Set([s.root]);
  const visit = (dir: string, open: boolean) => {
    for (const entry of s.children[dir] ?? []) {
      if (!entry.isDir || (hideIgnored && entry.ignored)) continue;
      const path = joinPath(dir, entry.name);
      const isOpen = open && !!s.expanded[path];
      if (s.children[path]) {
        dirs.add(path);
        visit(path, isOpen);
      } else if (isOpen) {
        dirs.add(path);
      }
    }
  };
  visit(s.root, !!s.expanded[s.root]);
  return dirs;
}

export const treeLoadingActions: FileActions<"setRoot" | "ensureDir"> = (set, get) => ({
  setRoot: (path) => {
    const root = path.trim();
    if (root === get().root) return;
    treeGeneration += 1;
    listings.clear();
    initialLoads.clear();
    if (root) {
      writeStored(FILES_ROOT_KEY, root);
    } else {
      localStorage.removeItem(FILES_ROOT_KEY);
    }
    // Open file tabs survive root (workspace) switches — they are absolute
    // paths and stay editable regardless of which tree is shown.
    set({
      root,
      refreshing: false,
      children: {},
      loadingDirs: {},
      dirErrors: {},
      expanded: readWorkspaceExpanded(root),
      repositories: {},
      fileColors: {},
      selectedPath: null,
      selectedIsDir: false,
      // A workspace switch invalidates the search scope (it belonged to the
      // previous tree).
      searchRoot: null,
    });
    if (root) void get().ensureDir(root);
  },

  ensureDir: async (path) => {
    const s = get();
    if (s.children[path] || s.loadingDirs[path]) return;
    const generation = treeGeneration;
    const owner = Symbol();
    initialLoads.set(path, owner);
    set((s) => ({ loadingDirs: { ...s.loadingDirs, [path]: true } }));
    try {
      const entries = await listTreeDir(path, s.root);
      if (generation !== treeGeneration || initialLoads.get(path) !== owner) return;
      initialLoads.delete(path);
      set((s) => {
        const loadingDirs = { ...s.loadingDirs };
        delete loadingDirs[path];
        // Superseded: a newer listing (a refresh) already wrote this level.
        if (!entries) return { loadingDirs };
        const dirErrors = { ...s.dirErrors };
        delete dirErrors[path];
        return {
          children: { ...s.children, [path]: entries },
          loadingDirs,
          dirErrors,
        };
      });
      if (entries) await get().loadGitStatus({ [path]: entries });
    } catch (e) {
      if (generation !== treeGeneration || initialLoads.get(path) !== owner) return;
      initialLoads.delete(path);
      set((s) => {
        const loadingDirs = { ...s.loadingDirs };
        delete loadingDirs[path];
        return {
          loadingDirs,
          dirErrors: { ...s.dirErrors, [path]: errorText(e) },
        };
      });
    }
  },
});

export const treeGitActions: FileActions<"loadGitStatus"> = (set) => ({
  loadGitStatus: async (levels) => {
    const generation = treeGeneration;
    const requests = Object.entries(levels).map(([path, entries]) => ({
      path,
      files: entries.filter((entry) => !entry.name.startsWith(".")).map((entry) => entry.name),
      directories: entries.filter((entry) => entry.isDir).map((entry) => entry.name),
    }));
    if (requests.length === 0) return;
    try {
      const result = await ipc.gitTreeStatus(requests);
      if (generation !== treeGeneration) return;
      set((state) => {
        const repositories = { ...state.repositories };
        const fileColors = { ...state.fileColors };
        for (const request of requests) {
          delete repositories[request.path];
          for (const name of request.directories) delete repositories[joinPath(request.path, name)];
          fileColors[request.path] = result.fileColors[request.path] ?? {};
        }
        for (const summary of result.repositories) repositories[summary.path] = summary;
        return { repositories, fileColors };
      });
    } catch {
      return;
    }
  },
});

export const treeExpansionActions: FileActions<
  "toggleDir" | "toggleCompactDir" | "revealDir" | "expandLoadedDirs" | "collapseAllDirs"
> = (set, get) => ({
  toggleDir: async (path) => {
    const s = get();
    if (s.expanded[path]) {
      set({ expanded: withoutSubtree(s.expanded, path) });
      return;
    }
    set((s) => ({ expanded: { ...s.expanded, [path]: true } }));
    await get().ensureDir(path);
  },

  toggleCompactDir: async (paths) => {
    if (paths.length === 0) return;
    const generation = treeGeneration;
    if (paths.every((path) => get().expanded[path])) {
      set((s) => ({ expanded: withoutSubtree(s.expanded, paths[0]) }));
      return;
    }
    let path = paths[paths.length - 1];
    // Every folder of one chain shares a Git-ignore state (nextChainDir).
    const ignored = !!treeEntry(get(), path)?.ignored;
    set((s) => ({ expanded: { ...s.expanded, ...Object.fromEntries(paths.map((part) => [part, true])) } }));
    while (true) {
      await get().ensureDir(path);
      if (generation !== treeGeneration || !get().expanded[path]) return;
      // A refresh that started meanwhile superseded this first listing and
      // may land later; list once more so the chain does not stop here.
      if (!get().children[path] && !get().dirErrors[path]) await get().ensureDir(path);
      if (generation !== treeGeneration) return;
      const state = get();
      // The synthetic root row is never merged, so it opens one level only.
      if (!state.expanded[path] || path === state.root) return;
      const next = nextChainDir(path, ignored, {
        children: state.children,
        loadingDirs: state.loadingDirs,
        dirErrors: state.dirErrors,
        repositories: state.repositories,
        hideIgnored: useFileTreePreferencesStore.getState().hideIgnored,
      });
      if (!next) return;
      path = joinPath(path, next.name);
      set((s) => ({ expanded: { ...s.expanded, [path]: true } }));
    }
  },

  revealDir: async (path) => {
    const lineage = treeLineage(get().root, path);
    if (!lineage) return;
    set((s) => ({ expanded: { ...s.expanded, ...Object.fromEntries(lineage.map((dir) => [dir, true])) } }));
    await get().ensureDir(path);
  },

  expandLoadedDirs: () => {
    const { root, children, expanded: current } = get();
    if (!root) return;
    const hideIgnored = useFileTreePreferencesStore.getState().hideIgnored;
    // Folders already open stay open, ones still loading included.
    const expanded: Record<string, true> = { ...current, [root]: true };
    const visit = (dir: string) => {
      for (const entry of children[dir] ?? []) {
        if (!entry.isDir || (hideIgnored && entry.ignored)) continue;
        const path = joinPath(dir, entry.name);
        if (!children[path]) continue;
        expanded[path] = true;
        visit(path);
      }
    };
    visit(root);
    set({ expanded });
  },

  collapseAllDirs: () => {
    const root = get().root;
    set({ expanded: root ? { [root]: true } : {} });
  },
});

export const treeRefreshActions: FileActions<"invalidateDir" | "refreshTree"> = (set, get) => ({
  invalidateDir: async (path) => {
    if (!get().children[path]) return;
    const generation = treeGeneration;
    try {
      const entries = await listTreeDir(path, get().root);
      if (generation !== treeGeneration || !entries) return;
      set((s) => ({ children: { ...s.children, [path]: entries } }));
      await get().loadGitStatus({ [path]: entries });
    } catch {
      // Keep stale listing on refresh failure; the user can retry by toggling.
    }
  },
  refreshTree: async () => {
    const s = get();
    if (!s.root || s.refreshing) return;
    const generation = treeGeneration;
    set({ refreshing: true });
    try {
      const hideIgnored = useFileTreePreferencesStore.getState().hideIgnored;
      const dirs = refreshTargets(s, hideIgnored);
      const levels: Record<string, DirEntry[]> = {};
      await Promise.all(
        [...dirs].map(async (dir) => {
          try {
            const entries = await listTreeDir(dir, s.root);
            // Superseded listings leave this level (and its Git pass) to
            // the newer one.
            if (generation !== treeGeneration || !entries) return;
            levels[dir] = entries;
            initialLoads.delete(dir);
            set((state) => {
              const loadingDirs = { ...state.loadingDirs };
              delete loadingDirs[dir];
              const dirErrors = { ...state.dirErrors };
              delete dirErrors[dir];
              return { children: { ...state.children, [dir]: entries }, dirErrors, loadingDirs };
            });
          } catch (error) {
            if (generation !== treeGeneration) return;
            const cached = get().children[dir];
            if (cached) {
              levels[dir] = cached;
            } else {
              // Refresh superseded the first load, so only this request can
              // leave an error for the row's retry action.
              initialLoads.delete(dir);
              set((state) => {
                const loadingDirs = { ...state.loadingDirs };
                delete loadingDirs[dir];
                return { loadingDirs, dirErrors: { ...state.dirErrors, [dir]: errorText(error) } };
              });
            }
          }
        }),
      );
      if (generation !== treeGeneration) return;
      // Judged on the fresh listings: levels the tree can no longer show
      // (hidden by the Git-ignore switch, or no longer listed by their
      // parent, e.g. deleted by a checkout) are dropped and load fresh when
      // shown again, instead of reappearing with an old listing.
      const live = refreshTargets(get(), hideIgnored);
      const dropped = Object.keys(get().children).filter((dir) => !live.has(dir));
      if (dropped.length > 0) {
        set((state) => {
          const children = { ...state.children };
          const fileColors = { ...state.fileColors };
          for (const dir of dropped) {
            delete children[dir];
            delete fileColors[dir];
          }
          return { children, fileColors };
        });
      }
      const liveLevels = Object.fromEntries(Object.entries(levels).filter(([dir]) => live.has(dir)));
      await get().loadGitStatus(liveLevels);
    } finally {
      if (generation === treeGeneration) set({ refreshing: false });
    }
  },
});

// A deleted file can still own a dirty tab. A native no-replace rename
// alone cannot protect that draft or a tab opened during the IPC call.
const renameTargets = new Map<string, Promise<void>>();

function targetKey(path: string) {
  if (/^(?:[a-z]:[\\/]|\\\\)/i.test(path)) return path.replace(/\\/g, "/").toLowerCase();
  return IS_MAC ? path.normalize().toLowerCase() : path;
}

function atOrUnder(path: string, parent: string) {
  return path === parent || path.startsWith(parent + "/");
}

export function renameTargetOpen(paths: string[], from: string, to: string) {
  const target = targetKey(to);
  return paths.some((path) => !atOrUnder(path, from) && atOrUnder(targetKey(path), target));
}

export function pendingRename(path: string) {
  for (const [target, done] of renameTargets) {
    if (atOrUnder(targetKey(path), target)) return done;
  }
}

export const treeEditActions: FileActions<
  "selectPath" | "setClipboard" | "removeTreePath" | "renameTreeItem" | "remapTreePath" | "openSearch" | "closeSearch"
> = (set, get) => ({
  selectPath: (path, isDir = false) => set({ selectedPath: path, selectedIsDir: isDir }),

  setClipboard: (item) => set({ clipboard: item }),

  removeTreePath: (path) => {
    retireListings(path);
    const prune = <T,>(map: Record<string, T>) => {
      const next: Record<string, T> = {};
      for (const [k, v] of Object.entries(map)) {
        if (k !== path && !k.startsWith(path + "/")) next[k] = v;
      }
      return next;
    };
    set((s) => ({
      children: prune(s.children),
      expanded: prune(s.expanded),
      loadingDirs: prune(s.loadingDirs),
      dirErrors: prune(s.dirErrors),
      repositories: prune(s.repositories),
      fileColors: prune(s.fileColors),
      selectedPath:
        s.selectedPath && (s.selectedPath === path || s.selectedPath.startsWith(path + "/"))
          ? null
          : s.selectedPath,
      clipboard:
        s.clipboard && (s.clipboard.path === path || s.clipboard.path.startsWith(path + "/"))
          ? null
          : s.clipboard,
    }));
    get().closeFilesUnder(path);
  },

  renameTreeItem: async (from, to) => {
    if (from === to) return;
    if (renameTargetOpen(get().openFiles, from, to) || pendingRename(to)) throw new Error("RENAME_TARGET_EXISTS");
    const { promise, resolve } = Promise.withResolvers<void>();
    const key = targetKey(to);
    renameTargets.set(key, promise);
    try {
      await ipc.renameItem(from, to);
      get().remapTreePath(from, to);
    } finally {
      renameTargets.delete(key);
      resolve();
    }
  },

  remapTreePath: (from, to) => {
    if (from === to || renameTargetOpen(get().openFiles, from, to)) return;
    retireListings(from);
    const mapPath = (p: string) =>
      p === from ? to : p.startsWith(from + "/") ? to + p.slice(from.length) : p;
    const remap = <T,>(map: Record<string, T>) => {
      const next: Record<string, T> = {};
      for (const [k, v] of Object.entries(map)) next[mapPath(k)] = v;
      return next;
    };
    const loadingDirs = { ...get().loadingDirs };
    const moved = Object.keys(loadingDirs).filter((path) => mapPath(path) !== path);
    for (const path of moved) delete loadingDirs[path];
    set((s) => ({
      children: remap(s.children),
      expanded: remap(s.expanded),
      loadingDirs,
      dirErrors: remap(s.dirErrors),
      selectedPath: s.selectedPath ? mapPath(s.selectedPath) : s.selectedPath,
      // Keep the object unless its own path moved: a Copy whose OS write is
      // still in flight records its generation onto that same object.
      clipboard:
        s.clipboard && mapPath(s.clipboard.path) !== s.clipboard.path
          ? { ...s.clipboard, path: mapPath(s.clipboard.path) }
          : s.clipboard,
      repositories: remap(s.repositories),
      fileColors: remap(s.fileColors),
    }));
    get().remapOpenFiles(from, to);
    for (const path of moved) void get().ensureDir(mapPath(path));
  },

  openSearch: (searchRoot) => set({ searchRoot }),

  closeSearch: () => set({ searchRoot: null }),
});

export function persistTreeExpansion(state: FilesStore, previous: FilesStore) {
  if (!state.root || state.expanded === previous.expanded) return;
  writeStored(fileTreeWorkspaceKey(state.root), JSON.stringify({
    expanded: Object.keys(reachableExpanded(state.root, state.expanded)),
  }));
}
