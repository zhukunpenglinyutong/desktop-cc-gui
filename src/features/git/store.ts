import { create, type StoreApi } from "zustand";
import { ipc, type BranchInfo, type GitCommitExpectation, type GitStatus } from "@/lib/ipc";
import { errorText } from "@/lib/errors";

const TTL_MS = 30_000;
const STATUS_TIMEOUT_MS = 60_000;

interface CommitPlan extends GitCommitExpectation {
  toStage: string[];
  toUnstage: string[];
}

export const OPEN_CHANGES_PANEL_EVENT = "ccgui:open-changes-panel";

export function requestOpenChangesPanel(target?: { workspacePath: string; path: string }): void {
  useGitStore.setState({ changesTarget: target ?? null });
  window.dispatchEvent(new Event(OPEN_CHANGES_PANEL_EVENT));
}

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
  changesTarget: { workspacePath: string; path: string } | null;
  openDiff: (workspacePath: string, target: DiffTarget) => void;
  closeDiff: () => void;
  /** Dismiss the surfaced refresh error for one workspace. */
  clearError: (workspacePath: string) => void;

  /** Force bypasses the TTL. Replace also retires a read from before a write or commit check. */
  refresh: (workspacePath: string, force?: boolean | "replace") => Promise<void>;
  loadBranches: (workspacePath: string) => Promise<void>;

  // Mutating actions — each force-refreshes status afterwards. Errors are
  // re-thrown so callers can surface them inline.
  stage: (workspacePath: string, files: string[]) => Promise<void>;
  unstage: (workspacePath: string, files: string[]) => Promise<void>;
  discard: (workspacePath: string, files: string[]) => Promise<void>;
  commit: (workspacePath: string, message: string, plan?: CommitPlan) => Promise<string>;
  push: (workspacePath: string) => Promise<void>;
  pull: (workspacePath: string) => Promise<void>;
  checkout: (workspacePath: string, branch: string) => Promise<void>;
  createBranch: (workspacePath: string, name: string) => Promise<void>;
  /** `git init`; resolves once status has refreshed out of the non-repo state. */
  init: (workspacePath: string) => Promise<void>;
}

/** In-flight refresh dedup per workspace. */
const inflight = new Map<string, {
  task: Promise<void>;
  retire: (replacement: Promise<void>) => void;
}>();
const branchReads = new Map<string, { allowNotRepo: boolean }>();
const writes = new Map<string, { count: number; committing: boolean }>();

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
      if (pending && force !== "replace") return pending.task;

      // Native reads cannot be cancelled. Only the current read may publish.
      // Manual refresh and init waiters follow its replacement instead of
      // reporting success while the replacement is still pending.
      let replacement: Promise<void> | undefined;
      const read = Promise.withResolvers<GitStatus | undefined>();
      const timer = setTimeout(() => read.reject("GIT_STATUS_TIMEOUT"), STATUS_TIMEOUT_MS);
      const task: Promise<void> = read.promise.then(
        (status) => {
          if (!status || inflight.get(workspacePath)?.task !== task) return;
          set((s) => ({
            statusByWorkspace: { ...s.statusByWorkspace, [workspacePath]: status },
            notRepoByWorkspace: { ...s.notRepoByWorkspace, [workspacePath]: false },
            errorByWorkspace: { ...s.errorByWorkspace, [workspacePath]: null },
            fetchedAtByWorkspace: { ...s.fetchedAtByWorkspace, [workspacePath]: Date.now() },
          }));
        },
        (err: unknown) => {
          if (inflight.get(workspacePath)?.task !== task) return;
          const notRepo = isNotARepo(err);
          set((s) => ({
            statusByWorkspace: { ...s.statusByWorkspace, [workspacePath]: undefined },
            notRepoByWorkspace: { ...s.notRepoByWorkspace, [workspacePath]: notRepo },
            errorByWorkspace: { ...s.errorByWorkspace, [workspacePath]: notRepo ? null : errorText(err) },
            fetchedAtByWorkspace: { ...s.fetchedAtByWorkspace, [workspacePath]: Date.now() },
          }));
        },
      ).finally(() => {
        clearTimeout(timer);
        if (inflight.get(workspacePath)?.task === task) inflight.delete(workspacePath);
      }).then(() => replacement);
      inflight.set(workspacePath, {
        task,
        retire: (next) => {
          replacement = next;
          read.resolve(undefined);
        },
      });
      pending?.retire(task);
      ipc.gitStatus(workspacePath).then(read.resolve, read.reject);
      return task;
    },

    loadBranches: async (workspacePath) => {
      if (get().notRepoByWorkspace[workspacePath]) return;
      const token = { allowNotRepo: true };
      branchReads.set(workspacePath, token);
      try {
        const branches = await ipc.gitBranches(workspacePath);
        if (branchReads.get(workspacePath) !== token) return;
        set((s) => ({
          branchesByWorkspace: { ...s.branchesByWorkspace, [workspacePath]: branches },
        }));
      } catch (err) {
        if (token.allowNotRepo && branchReads.get(workspacePath) === token && isNotARepo(err)) {
          set(notRepoPatch(workspacePath));
        }
      } finally {
        if (branchReads.get(workspacePath) === token) branchReads.delete(workspacePath);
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
    committing = false,
  ) => {
    // Keep the selected commit exclusive within this window. Its index
    // changes and final validation run together under the native repo gate.
    const active = writes.get(workspacePath);
    if (active?.committing || (committing && (active || inflight.has(workspacePath)))) {
      throw new Error("GIT_WRITE_BUSY");
    }
    const writer = active ?? { count: 0, committing };
    writer.count++;
    writes.set(workspacePath, writer);
    try {
      return await action();
    } catch (err) {
      if (isNotARepo(err)) {
        set(notRepoPatch(workspacePath));
      }
      throw err;
    } finally {
      if (--writer.count === 0) writes.delete(workspacePath);
      // A pending branch list is still useful after a stage, but an old
      // NOT_A_REPO must not clear the newly initialized repository's status.
      const branchRead = branchReads.get(workspacePath);
      if (branchRead) branchRead.allowNotRepo = false;
      set((s) => ({
        fetchedAtByWorkspace: { ...s.fetchedAtByWorkspace, [workspacePath]: 0 },
      }));
      void get().refresh(workspacePath, "replace");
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
    commit: (workspacePath, message, plan) =>
      runMutation(workspacePath, () => ipc.gitCommit(workspacePath, message, plan), true),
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
      // Join the post-init read, never a probe from before the repository existed.
      await get().refresh(workspacePath, true);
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
    changesTarget: null,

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
