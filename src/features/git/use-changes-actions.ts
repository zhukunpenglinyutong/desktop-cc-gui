import { useCallback, useLayoutEffect, useRef, useState } from "react";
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

/** Select staged paths by default, but keep explicit choices until
 * a successful read shows the file is gone. Errors are not empty snapshots. */
function useChangesSelection(status: GitStatus | undefined, committing: boolean) {
  const [selection, setSelection] = useState(() => ({
    status,
    checked: new Set(status?.staged.map((f) => f.path)),
    excluded: new Set<string>(),
  }));
  const revision = useRef(0);
  if (status && status !== selection.status) {
    const present = new Set([...status.staged, ...status.unstaged, ...status.untracked].map(f => f.path));
    const checked = new Set([...selection.checked].filter(path => present.has(path)));
    const excluded = new Set([...selection.excluded].filter(path => present.has(path)));
    for (const { path } of status.staged) {
      // A commit check may reveal files staged elsewhere. Keep the exact
      // selection the user is about to confirm, even if they cancel.
      if (committing && !checked.has(path)) excluded.add(path);
      if (!excluded.has(path)) checked.add(path);
    }
    setSelection({ status, checked, excluded });
  }

  const select = useCallback((paths: string[], value?: boolean) => {
    revision.current++;
    setSelection((prev) => {
      const checked = new Set(prev.checked);
      const excluded = new Set(prev.excluded);
      const on = value ?? !paths.every(path => checked.has(path));
      for (const path of paths) {
        if (on) {
          checked.add(path);
          excluded.delete(path);
        } else {
          checked.delete(path);
          excluded.add(path);
        }
      }
      return { ...prev, checked, excluded };
    });
  }, []);
  const toggleSelectFile = useCallback((path: string) => select([path]), [select]);

  return {
    selectedFiles: selection.checked, select, revision,
    toggleSelectFile, toggleSelectDir: select, toggleSelectGroup: select,
  };
}

function useIndexActions(
  gitWorkspacePath: string,
  run: Feedback["run"],
  select: ReturnType<typeof useChangesSelection>["select"],
) {
  const stage = useCallback((files: string[]) => {
    select(files, true);
    run("stage", () => useGitStore.getState().stage(gitWorkspacePath, files));
  }, [run, gitWorkspacePath, select]);

  const unstage = useCallback((files: string[]) => {
    select(files, false);
    run("unstage", () => useGitStore.getState().unstage(gitWorkspacePath, files));
  }, [run, gitWorkspacePath, select]);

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

interface CommitRequest {
  message: string;
  branch: string;
  selected: Set<string>;
  deleted: Set<string>;
  revision: number;
}

interface PendingCommit extends CommitRequest {
  toUnstage: string[];
}

function commitDeletions(status: GitStatus) {
  return new Set([...status.staged, ...status.unstaged].filter(f => f.status === "deleted").map(f => f.path));
}

function planCommit(status: GitStatus, request: CommitRequest) {
  const { selected, branch } = request;
  const staged = new Set(status.staged.map(f => f.path));
  const deleted = commitDeletions(status);
  const worktree = new Set(status.unstaged.map(f => f.path));
  // git rm --cached leaves an untracked copy. Preserve the staged deletion
  // unless the user explicitly stages the copy.
  for (const { path } of status.untracked) {
    if (!staged.has(path)) worktree.add(path);
  }
  const files = [...selected];
  if (branch !== status.branch || files.some(path =>
    (!staged.has(path) && !worktree.has(path)) || request.deleted.has(path) !== deleted.has(path)
  )) {
    throw new Error("GIT_COMMIT_CHANGED");
  }
  // A checked file commits in full, including edits after a partial stage.
  const toStage = files.filter(path => worktree.has(path));
  const toUnstage = [...staged].filter(path => !selected.has(path));
  return { files, branch, toStage, toUnstage, deletions: files.filter(path => deleted.has(path)) };
}

function useCommit(
  path: string,
  status: GitStatus | undefined,
  { selectedFiles, revision }: ReturnType<typeof useChangesSelection>,
  { run, commitMsg, clearCommittedMessage }: Feedback,
) {
  const [pendingCommitPlan, setPendingCommitPlan] = useState<PendingCommit | null>(null);
  // A late preflight must never start writing after the originating panel
  // has been replaced, or after a new checkbox choice.
  useLayoutEffect(() => () => { revision.current++; }, [revision]);

  const checkAndCommit = (request: CommitRequest, confirmed?: string[]) => {
    run("commit", async () => {
      await useGitStore.getState().refresh(path, "replace");
      const git = useGitStore.getState();
      const current = git.statusByWorkspace[path];
      if (!current || revision.current !== request.revision) return;
      const plan = planCommit(current, request);
      if (confirmed) {
        // The number alone is insufficient. A different path may now be staged.
        const approved = new Set(confirmed);
        if (approved.size !== plan.toUnstage.length || plan.toUnstage.some(p => !approved.has(p))) {
          throw new Error("GIT_COMMIT_CHANGED");
        }
      } else if (plan.toUnstage.length) {
        setPendingCommitPlan({ ...request, toUnstage: plan.toUnstage });
        return;
      }
      await git.commit(path, request.message.trim(), plan);
      clearCommittedMessage(request.message);
    });
  };

  const confirmCommitPlan = () => {
    if (!pendingCommitPlan) return;
    setPendingCommitPlan(null);
    checkAndCommit(pendingCommitPlan, pendingCommitPlan.toUnstage);
  };

  const handleCommitSelected = async () => {
    if (!commitMsg.trim() || !selectedFiles.size || !status) return;
    checkAndCommit({
      message: commitMsg, branch: status.branch, selected: selectedFiles,
      deleted: commitDeletions(status), revision: revision.current,
    });
  };

  return { pendingCommitPlan, setPendingCommitPlan, confirmCommitPlan, handleCommitSelected };
}

export function useChangesActions(
  gitWorkspacePath: string,
  status: GitStatus | undefined,
  feedback: Feedback,
) {
  const { run, clearActionError } = feedback;
  const selection = useChangesSelection(status, feedback.pending.commit === true);
  const index = useIndexActions(gitWorkspacePath, run, selection.select);
  const discard = useDiscard(gitWorkspacePath, run);
  const commit = useCommit(gitWorkspacePath, status, selection, feedback);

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
