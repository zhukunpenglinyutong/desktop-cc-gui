import { create, type StoreApi } from "zustand";
import { ipc, type BranchInfo, type GitStatus } from "@/lib/ipc";
import { errorText } from "@/lib/errors";

const TTL_MS = 30_000;

/** A file whose diff is shown: staged (index vs HEAD) or unstaged/untracked. */
export interface DiffTarget {
  file: string;
  staged: boolean;
}

function isNotARepo(err: unknown): boolean {
  return errorText(err).includes("NOT_A_REPO");
}

/** Partial state marking a workspace as a non-repo after a NOT_A_REPO error. */
function notRepoPatch(workspacePath: string) {
  return (s: GitStore) => ({
    notRepoByWorkspace: { ...s.notRepoByWorkspace, [workspacePath]: true },
    statusByWorkspace: { ...s.statusByWorkspace, [workspacePath]: undefined },
  });
}

interface GitStore {
  statusByWorkspace: Record<string, GitStatus | undefined>;
  notRepoByWorkspace: Record<string, boolean>;
  errorByWorkspace: Record<string, string | null>;
  branchesByWorkspace: Record<string, BranchInfo[] | undefined>;
  /** epoch ms of last successful/failed fetch per workspace (TTL bookkeeping) */
  fetchedAtByWorkspace: Record<string, number>;
  /** Diff open in the center area; null = center shows chat/files. */
  diffView: { workspacePath: string; target: DiffTarget } | null;
  openDiff: (workspacePath: string, target: DiffTarget) => void;
  closeDiff: () => void;
  /** Dismiss the surfaced refresh error for one workspace. */
  clearError: (workspacePath: string) => void;

  /** Refreshes status; skipped when fetched < 30s ago unless `force`. */
  refresh: (workspacePath: string, force?: boolean) => Promise<void>;
  loadBranches: (workspacePath: string) => Promise<void>;

  // Mutating actions — each force-refreshes status afterwards. Errors are
  // re-thrown so callers can surface them inline.
  stage: (workspacePath: string, files: string[]) => Promise<void>;
  unstage: (workspacePath: string, files: string[]) => Promise<void>;
  discard: (workspacePath: string, files: string[]) => Promise<void>;
  commit: (workspacePath: string, message: string) => Promise<string>;
  push: (workspacePath: string) => Promise<void>;
  pull: (workspacePath: string) => Promise<void>;
  checkout: (workspacePath: string, branch: string) => Promise<void>;
  createBranch: (workspacePath: string, name: string) => Promise<void>;
  /** `git init`; resolves once status has refreshed out of the non-repo state. */
  init: (workspacePath: string) => Promise<void>;
}

/** In-flight refresh dedup per workspace. */
const inflight = new Map<string, Promise<void>>();

type SetGitStore = StoreApi<GitStore>["setState"];
type GetGitStore = StoreApi<GitStore>["getState"];

function createReaders(
  set: SetGitStore,
  get: GetGitStore,
): Pick<GitStore, "refresh" | "loadBranches"> {
  return {
    refresh: (workspacePath, force = false) => {
      const last = get().fetchedAtByWorkspace[workspacePath];
      if (!force && last && Date.now() - last < TTL_MS) return Promise.resolve();
      const pending = inflight.get(workspacePath);
      if (pending) return pending;

      const task = ipc
        .gitStatus(workspacePath)
        .then((status) => {
          set((s) => ({
            statusByWorkspace: { ...s.statusByWorkspace, [workspacePath]: status },
            notRepoByWorkspace: { ...s.notRepoByWorkspace, [workspacePath]: false },
            errorByWorkspace: { ...s.errorByWorkspace, [workspacePath]: null },
            fetchedAtByWorkspace: {
              ...s.fetchedAtByWorkspace,
              [workspacePath]: Date.now(),
            },
          }));
        })
        .catch((err: unknown) => {
          set((s) => ({
            statusByWorkspace: { ...s.statusByWorkspace, [workspacePath]: undefined },
            notRepoByWorkspace: {
              ...s.notRepoByWorkspace,
              [workspacePath]: isNotARepo(err),
            },
            errorByWorkspace: {
              ...s.errorByWorkspace,
              [workspacePath]: isNotARepo(err) ? null : errorText(err),
            },
            fetchedAtByWorkspace: {
              ...s.fetchedAtByWorkspace,
              [workspacePath]: Date.now(),
            },
          }));
        })
        .finally(() => {
          inflight.delete(workspacePath);
        });
      inflight.set(workspacePath, task);
      return task;
    },

    loadBranches: async (workspacePath) => {
      if (get().notRepoByWorkspace[workspacePath]) return;
      try {
        const branches = await ipc.gitBranches(workspacePath);
        set((s) => ({
          branchesByWorkspace: { ...s.branchesByWorkspace, [workspacePath]: branches },
        }));
      } catch (err) {
        if (isNotARepo(err)) {
          set(notRepoPatch(workspacePath));
        }
      }
    },
  };
}

function createWriters(
  set: SetGitStore,
  get: GetGitStore,
): Pick<GitStore, "stage" | "unstage" | "discard" | "commit" | "push" |
  "pull" | "checkout" | "createBranch" | "init"> {
  const runMutation = async <Result>(
    workspacePath: string,
    action: () => Promise<Result>,
  ) => {
    try {
      return await action();
    } catch (err) {
      if (isNotARepo(err)) {
        set(notRepoPatch(workspacePath));
      }
      throw err;
    } finally {
      // Status changed (or may have): drop the TTL and refetch.
      set((s) => ({
        fetchedAtByWorkspace: { ...s.fetchedAtByWorkspace, [workspacePath]: 0 },
      }));
      // A read still in flight was sent before this mutation landed, so its
      // answer is the old status. Ask again once it settles instead of
      // joining it, or the panel keeps the old status until the TTL lapses.
      const stale = inflight.get(workspacePath);
      const reread = () => get().refresh(workspacePath, true);
      (stale ? stale.then(reread) : reread()).catch(() => undefined);
      // The file tree's git badges/colors are stale after any mutation
      // (commit/stage/checkout); refreshTree re-walks every loaded level.
      // 动态引入避免与 files/store 的模块环：文件抢到中心时也要关差异页签。
      void import("@/features/files/store")
        .then((m) => m.useFilesStore.getState().refreshTree())
        .catch(() => undefined);
    }
  };

  return {
    stage: (workspacePath, files) =>
      runMutation(workspacePath, () => ipc.gitStage(workspacePath, files)),
    unstage: (workspacePath, files) =>
      runMutation(workspacePath, () => ipc.gitUnstage(workspacePath, files)),
    discard: (workspacePath, files) =>
      runMutation(workspacePath, () => ipc.gitDiscard(workspacePath, files)),
    commit: (workspacePath, message) =>
      runMutation(workspacePath, () => ipc.gitCommit(workspacePath, message)),
    push: (workspacePath) =>
      runMutation(workspacePath, () => ipc.gitPush(workspacePath)),
    pull: (workspacePath) =>
      runMutation(workspacePath, () => ipc.gitPull(workspacePath)),
    checkout: async (workspacePath, branch) => {
      await runMutation(workspacePath, () => ipc.gitCheckout(workspacePath, branch));
      await get().loadBranches(workspacePath);
    },
    createBranch: async (workspacePath, name) => {
      await runMutation(workspacePath, () => ipc.gitCreateBranch(workspacePath, name));
      await get().loadBranches(workspacePath);
    },
    init: async (workspacePath) => {
      await runMutation(workspacePath, () => ipc.gitInit(workspacePath));
      // runMutation's refresh is fire-and-forget; join it (the in-flight map
      // dedups) so the caller stays busy until the panel leaves NOT_A_REPO.
      await get().refresh(workspacePath, true);
      // The dedup can hand back a request sent before the repository existed
      // (focus / turn-end refresh); its NOT_A_REPO is stale, so ask once more.
      if (get().notRepoByWorkspace[workspacePath]) {
        await get().refresh(workspacePath, true);
      }
    },
  };
}

export const useGitStore = create<GitStore>((set, get) => ({
  statusByWorkspace: {},
  notRepoByWorkspace: {},
  errorByWorkspace: {},
  branchesByWorkspace: {},
  fetchedAtByWorkspace: {},
  diffView: null,

  openDiff: (workspacePath, target) => set({ diffView: { workspacePath, target } }),
  closeDiff: () => {
    if (get().diffView === null) return;
    set({ diffView: null });
  },
  clearError: (workspacePath) =>
    set((s) => ({
      errorByWorkspace: { ...s.errorByWorkspace, [workspacePath]: null },
    })),

  ...createReaders(set, get),
  ...createWriters(set, get),
}));
