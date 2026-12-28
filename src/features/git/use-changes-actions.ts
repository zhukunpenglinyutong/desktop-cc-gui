import { useCallback, useMemo, useState } from "react";
import type { GitStatus } from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { useGitStore } from "./store";

interface RepositoryFeedback {
  commitMsg: string;
  actionError: string | null;
  pending: Record<string, true>;
}

const idle: RepositoryFeedback = { commitMsg: "", actionError: null, pending: {} };

/** One workspace can contain several repositories. Keep unsent text and
 * in-flight feedback with the originating repository for this panel's lifetime.
 * A late completion must update that path even if another one is displayed. */
export function useRepositoryFeedback(path: string) {
  const [byPath, setByPath] = useState(() => new Map<string, RepositoryFeedback>());
  const current = byPath.get(path) ?? idle;
  const update = useCallback((apply: (value: RepositoryFeedback) => RepositoryFeedback) => {
    setByPath((previous) => {
      const next = apply(previous.get(path) ?? idle);
      const result = new Map(previous);
      if (!next.commitMsg && next.actionError === null && Object.keys(next.pending).length === 0) {
        result.delete(path);
      } else {
        result.set(path, next);
      }
      return result;
    });
  }, [path]);

  const setCommitMsg = useCallback((commitMsg: string) => {
    update((value) => ({ ...value, commitMsg }));
  }, [update]);

  const clearCommittedMessage = useCallback((message: string) => {
    update((value) => value.commitMsg === message ? { ...value, commitMsg: "" } : value);
  }, [update]);

  const clearActionError = useCallback(() => {
    update((value) => ({ ...value, actionError: null }));
  }, [update]);

  const run = useCallback((key: string, action: () => Promise<unknown>) => {
    update((value) => ({
      ...value,
      actionError: null,
      pending: { ...value.pending, [key]: true },
    }));
    void action()
      .catch((err: unknown) => {
        const actionError = errorText(err);
        update((value) => ({ ...value, actionError }));
      })
      .finally(() => {
        update((value) => {
          const pending = { ...value.pending };
          delete pending[key];
          return { ...value, pending };
        });
      });
  }, [update]);

  return { ...current, setCommitMsg, clearCommittedMessage, clearActionError, run };
}

type Feedback = ReturnType<typeof useRepositoryFeedback>;

/** Which files the commit footer's checkbox selection holds. Staged files
 *  start selected; a status refresh drops vanished paths and adopts files that
 *  became staged outside the panel (CLI, another window). The refresh adjust
 *  happens during render so a stale selection never reaches a committed frame. */
function useChangesSelection(status: GitStatus | undefined) {
  const stagedPaths = useMemo(() => status?.staged.map((f) => f.path) ?? [], [status]);
  const [selectedFiles, setSelectedFiles] = useState<Set<string>>(() => new Set(stagedPaths));
  const [previousStaged, setPreviousStaged] = useState<string[]>(stagedPaths);

  if (previousStaged !== stagedPaths) {
    setPreviousStaged(stagedPaths);
    setSelectedFiles((prev) => {
      const allCurrentPaths = new Set([
        ...stagedPaths,
        ...(status?.unstaged ?? []).map((f) => f.path),
        ...(status?.untracked ?? []).map((f) => f.path),
      ]);
      const next = new Set<string>();
      for (const path of prev) {
        if (allCurrentPaths.has(path)) next.add(path);
      }
      const previousStagedSet = new Set(previousStaged);
      for (const path of stagedPaths) {
        if (!previousStagedSet.has(path)) next.add(path);
      }
      return next;
    });
  }

  const toggleSelectFile = useCallback((path: string) => {
    setSelectedFiles((prev) => {
      const next = new Set(prev);
      if (next.has(path)) {
        next.delete(path);
      } else {
        next.add(path);
      }
      return next;
    });
  }, []);

  const toggleSelectDir = useCallback((paths: string[]) => {
    setSelectedFiles((prev) => {
      const next = new Set(prev);
      const allSelected = paths.every((p) => next.has(p));
      if (allSelected) {
        for (const p of paths) next.delete(p);
      } else {
        for (const p of paths) next.add(p);
      }
      return next;
    });
  }, []);

  const toggleSelectGroup = useCallback((paths: string[]) => {
    setSelectedFiles((prev) => {
      const next = new Set(prev);
      const allSelected = paths.length > 0 && paths.every((p) => next.has(p));
      if (allSelected) {
        for (const p of paths) next.delete(p);
      } else {
        for (const p of paths) next.add(p);
      }
      return next;
    });
  }, []);

  return { selectedFiles, setSelectedFiles, toggleSelectFile, toggleSelectDir, toggleSelectGroup };
}

function useIndexActions(
  gitWorkspacePath: string,
  run: Feedback["run"],
  setSelectedFiles: ReturnType<typeof useChangesSelection>["setSelectedFiles"],
) {
  const stage = useCallback(
    (files: string[]) => {
      setSelectedFiles((prev) => {
        const next = new Set(prev);
        for (const f of files) next.add(f);
        return next;
      });
      run("stage", () => useGitStore.getState().stage(gitWorkspacePath, files));
    },
    [run, gitWorkspacePath, setSelectedFiles],
  );

  const unstage = useCallback(
    (files: string[]) => {
      setSelectedFiles((prev) => {
        const next = new Set(prev);
        for (const f of files) next.delete(f);
        return next;
      });
      run("unstage", () => useGitStore.getState().unstage(gitWorkspacePath, files));
    },
    [run, gitWorkspacePath, setSelectedFiles],
  );

  const stageOne = useCallback((file: string) => stage([file]), [stage]);
  const unstageOne = useCallback((file: string) => unstage([file]), [unstage]);

  return { stage, unstage, stageOne, unstageOne };
}

function useDiscard(gitWorkspacePath: string, run: Feedback["run"]) {
  /** Paths awaiting discard confirmation (one row or a whole group). */
  const [discardTarget, setDiscardTarget] = useState<string[] | null>(null);
  const discardRow = useCallback((file: string) => setDiscardTarget([file]), []);
  const confirmDiscard = useCallback(() => {
    if (discardTarget === null) return;
    run("discard", () => useGitStore.getState().discard(gitWorkspacePath, discardTarget));
    setDiscardTarget(null);
  }, [run, gitWorkspacePath, discardTarget]);

  return { discardTarget, setDiscardTarget, discardRow, confirmDiscard };
}

interface CommitPlan {
  /** Compare the original draft on completion. Only trim the message sent to Git. */
  message: string;
  toStage: string[];
  toUnstage: string[];
}

function planCommit(message: string, status: GitStatus, selectedFiles: Set<string>): CommitPlan {
  const stagedSet = new Set(status.staged.map((f) => f.path));
  // A checked file commits in full: anything still sitting in the
  // worktree (unstaged or untracked) gets staged too, so a partially
  // staged file never commits only its indexed half.
  const worktreePaths = new Set([
    ...status.unstaged.map((f) => f.path),
    ...status.untracked.map((f) => f.path),
  ]);
  const toStage: string[] = [];
  const toUnstage: string[] = [];
  for (const path of selectedFiles) {
    if (worktreePaths.has(path)) {
      toStage.push(path);
    }
  }
  for (const path of stagedSet) {
    if (!selectedFiles.has(path)) {
      toUnstage.push(path);
    }
  }

  return { message, toStage, toUnstage };
}

function useCommit(
  gitWorkspacePath: string,
  status: GitStatus | undefined,
  selectedFiles: Set<string>,
  { run, commitMsg, clearCommittedMessage }: Feedback,
) {
  /** Commit waiting on confirmation because it would unstage files the user
   *  staged but left unchecked — that reshuffles the index (e.g. hunks
   *  placed with `git add -p`), so it never happens silently. */
  const [pendingCommitPlan, setPendingCommitPlan] = useState<CommitPlan | null>(null);

  const runCommitPlan = useCallback(
    (plan: CommitPlan) => {
      run("commit", async () => {
        if (plan.toUnstage.length > 0) {
          await useGitStore.getState().unstage(gitWorkspacePath, plan.toUnstage);
        }
        if (plan.toStage.length > 0) {
          await useGitStore.getState().stage(gitWorkspacePath, plan.toStage);
        }
        await useGitStore.getState().commit(gitWorkspacePath, plan.message.trim());
        clearCommittedMessage(plan.message);
      });
    },
    [run, gitWorkspacePath, clearCommittedMessage],
  );

  const confirmCommitPlan = useCallback(() => {
    if (pendingCommitPlan === null) return;
    const plan = pendingCommitPlan;
    setPendingCommitPlan(null);
    runCommitPlan(plan);
  }, [pendingCommitPlan, runCommitPlan]);

  const handleCommitSelected = useCallback(async () => {
    if (!commitMsg.trim() || selectedFiles.size === 0 || !status) return;

    const plan = planCommit(commitMsg, status, selectedFiles);
    if (plan.toUnstage.length > 0) {
      setPendingCommitPlan(plan);
      return;
    }
    runCommitPlan(plan);
  }, [commitMsg, selectedFiles, status, runCommitPlan]);

  return { pendingCommitPlan, setPendingCommitPlan, confirmCommitPlan, handleCommitSelected };
}

export function useChangesActions(
  gitWorkspacePath: string,
  status: GitStatus | undefined,
  feedback: Feedback,
) {
  const { run, clearActionError } = feedback;
  const selection = useChangesSelection(status);
  const index = useIndexActions(gitWorkspacePath, run, selection.setSelectedFiles);
  const discard = useDiscard(gitWorkspacePath, run);
  const commit = useCommit(gitWorkspacePath, status, selection.selectedFiles, feedback);

  /** Dismiss the header error. A failed refresh clears the status, so its
   *  reason lives in the body (StatusErrorState) until a re-read succeeds;
   *  the store error is cleared here only when the header shows it, i.e.
   *  next to a status. */
  const dismissError = useCallback(() => {
    clearActionError();
    if (status) useGitStore.getState().clearError(gitWorkspacePath);
  }, [gitWorkspacePath, status, clearActionError]);

  const openStagedDiff = useCallback(
    (file: string) => useGitStore.getState().openDiff(gitWorkspacePath, { file, staged: true }),
    [gitWorkspacePath],
  );
  const openUnstagedDiff = useCallback(
    (file: string) => useGitStore.getState().openDiff(gitWorkspacePath, { file, staged: false }),
    [gitWorkspacePath],
  );

  return {
    ...selection,
    ...index,
    ...discard,
    ...commit,
    dismissError,
    openStagedDiff,
    openUnstagedDiff,
  };
}

export type ChangesActions = ReturnType<typeof useChangesActions>;
