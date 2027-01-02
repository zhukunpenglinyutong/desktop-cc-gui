import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import Loader2 from "lucide-react/dist/esm/icons/loader-2";
import TriangleAlert from "lucide-react/dist/esm/icons/triangle-alert";
import { ModalShell } from "@/components/dialogs";
import { Button } from "@/components/base/buttons/button";
import { Checkbox } from "@/components/base/checkbox/checkbox";
import { sessionKey, useChatStore } from "@/features/chat/store";
import { useTerminalStore } from "@/features/terminal/store";
import { ipc, worktreeMetaOf, type Workspace, type WorktreeBranchMerge, type WorktreeInfo } from "@/lib/ipc";
import { dirNameOf } from "./pr-input";
import { useWorktreeStore } from "./store";
import { checkoutPaths, refreshWorktreeList, worktreePathKey } from "./use-worktree-list";

/** 预检结果：null = 还在加载。 */
interface Preflight {
  revision?: string;
  /** undefined = 状态无法核实，null = 分离 HEAD。 */
  branch: string | null | undefined;
  headSaved: boolean;
  newlyRegistered: boolean;
  uncommitted: number;
  /** 前两个有变更的文件名（行内示例）。 */
  samples: string[];
  unpushed?: number;
  branchMerge?: WorktreeBranchMerge;
  checkedOutAt?: string;
  /** git lock 原因（"" = locked 但无理由）；null = 未锁定。 */
  locked: string | null;
}

/** Preloads git status / merged state / lock state for the worktree. */
function useDeletePreflight(
  workspacePath: string,
  repoPath: string | undefined,
  expectedHead?: string,
): Preflight | null {
  const [preflight, setPreflight] = useState<Preflight | null>(null);

  useEffect(() => {
    if (!repoPath) return;
    let cancelled = false;
    void (async () => {
      const [statusRes, listRes] = await Promise.allSettled([
        ipc.gitWorktreeRemovalStatus(repoPath, workspacePath),
        ipc.gitWorktreeList(repoPath),
      ]);
      if (cancelled) return;
      const review = statusRes.status === "fulfilled" ? statusRes.value : null;
      const status = review?.branch !== undefined ? review : null;
      const files = status ? [...status.staged, ...status.unstaged, ...status.untracked] : [];
      const entries = listRes.status === "fulfilled" ? listRes.value : undefined;
      const key = worktreePathKey(workspacePath);
      const entry = entries?.find((w) => checkoutPaths(w).includes(key));
      const verified = status?.revision && entry?.head && !entry.isMain && !entry.prunable &&
        status.head === entry.head && status.branch === (entry.branch ?? "HEAD") &&
        (expectedHead === undefined || expectedHead === entry.head);
      setPreflight({
        revision: review?.revision,
        branch: verified ? entry.branch : undefined,
        headSaved: status?.headSaved === true,
        newlyRegistered: expectedHead !== undefined && !!entry?.registeredPaths?.length,
        uncommitted: files.length,
        samples: files.slice(0, 2).map((f) => f.path),
        unpushed: status?.ahead,
        branchMerge: status?.branchMerge,
        checkedOutAt: entry?.branch ? entries?.find((w) => w !== entry && w.branch === entry.branch)?.path : undefined,
        locked: entry?.locked ? (entry.lockReason ?? "") : null,
      });
    })();
    return () => {
      cancelled = true;
    };
  }, [workspacePath, repoPath, expectedHead]);

  return preflight;
}

/** Localized 「会丢什么」 warning lines for the confirmation body. */
function buildWarnings(
  t: TFunction,
  preflight: Preflight | null,
  branch: string | null,
): string[] {
  const warnings: string[] = [];
  if (preflight) {
    if (preflight.uncommitted > 0) {
      warnings.push(
        t("worktree.deleteUncommitted", {
          count: preflight.uncommitted,
          samples: preflight.samples.join("、"),
        }),
      );
    }
    if (preflight.locked !== null) {
      warnings.push(preflight.locked
        ? t("worktree.deleteLockedReason", { reason: preflight.locked })
        : t("worktree.deleteLocked"));
    }
    if (preflight.branch === undefined) {
      warnings.push(t("worktree.deleteUnknown"));
    } else if (preflight.branch === null) {
      warnings.push(t(preflight.headSaved ? "worktree.deleteDetachedSaved" : "worktree.deleteDetached"));
    } else if (preflight.branch !== branch) {
      warnings.push(t("worktree.deleteSwitched", { branch: preflight.branch }));
    } else {
      if (preflight.unpushed == null) {
        warnings.push(t("worktree.deleteNoUpstream"));
      } else if (preflight.unpushed > 0) {
        warnings.push(t("worktree.deleteUnpushed", { count: preflight.unpushed }));
      }
      if (preflight.checkedOutAt) {
        warnings.push(t("worktree.deleteCheckedOutElsewhere", { branch, path: preflight.checkedOutAt }));
      }
      if (!preflight.branchMerge && preflight.locked === null) {
        warnings.push(t("worktree.deleteMergeUnknown"));
      } else if (preflight.branchMerge?.merged === false) {
        warnings.push(t("worktree.deleteUnmerged", { branch, base: preflight.branchMerge.base }));
      }
    }
  }
  return warnings;
}

/** Removal needs a reviewed target, even if we cannot read the Git index. */
function DeleteStatusPanel({
  preflight,
  warnings,
  busy,
}: {
  preflight: Preflight | null;
  warnings: string[];
  busy: boolean;
}) {
  const { t } = useTranslation();
  if (preflight == null) {
    return (
      <div className="flex items-center gap-1.5 text-caption-1-regular text-text-tertiary">
        <Loader2 aria-hidden className="size-3.5 animate-spin motion-reduce:animate-none" />
        {t("common.loading")}
      </div>
    );
  }
  if (!preflight.revision || preflight.newlyRegistered) {
    return (
      <div role="alert" className="flex items-start gap-2 rounded-lg bg-background-secondary-default p-2.5 text-body-medium text-text-error-primary">
        <TriangleAlert aria-hidden className="mt-0.5 size-4 shrink-0" />
        {t(preflight.newlyRegistered ? "worktree.checkoutChanged" : "worktree.deleteChanged")}
      </div>
    );
  }
  return (
    <>
      {warnings.length > 0 ? (
        <div role="alert" className="flex items-start gap-2 rounded-lg bg-background-secondary-default p-2.5">
          <TriangleAlert aria-hidden className="mt-0.5 size-4 shrink-0 text-text-warning-primary" />
          <ul className="flex min-w-0 flex-col gap-0.5 text-body-medium text-text-secondary">
            {warnings.map((w) => (
              <li className="break-words" key={w}>{w}</li>
            ))}
          </ul>
        </div>
      ) : (
        <div className="text-body-medium text-text-secondary">{t("worktree.deleteClean")}</div>
      )}
      {busy && (
        <div className="flex items-start gap-2 rounded-lg bg-background-secondary-default p-2.5 text-body-medium text-text-secondary">
          <TriangleAlert aria-hidden className="mt-0.5 size-4 shrink-0 text-text-warning-primary" />
          {t("worktree.deleteBusyWarning")}
        </div>
      )}
    </>
  );
}

interface BranchOption extends WorktreeBranchMerge {
  branch: string;
}

/** The hint line is part of the checkbox's click target. */
function DeleteBranchOption({
  option: { branch, base, merged },
  deleteBranch,
  onDeleteBranchChange,
  disabled,
}: {
  option: BranchOption;
  deleteBranch: boolean;
  onDeleteBranchChange: (value: boolean) => void;
  disabled: boolean;
}) {
  const { t } = useTranslation();
  return (
    <Checkbox
      size="sm"
      className="break-words"
      isSelected={deleteBranch}
      onChange={onDeleteBranchChange}
      isDisabled={disabled}
      hint={merged ? t("worktree.deleteBranchHint", { base }) : t("worktree.forceDeleteBranchHint")}
    >
      {t(merged ? "worktree.deleteBranchOption" : "worktree.forceDeleteBranchOption", { branch })}
    </Checkbox>
  );
}

/** Confirm label: unregister-only / delete-with-branch / plain delete. */
function submitLabel(
  t: TFunction,
  hasRepo: boolean,
  selected: BranchOption | null,
): string {
  if (!hasRepo) return t("worktree.deleteUnregisterSubmit");
  if (!selected) return t("worktree.deleteSubmit");
  return t(selected.merged ? "worktree.deleteSubmitWithBranch" : "worktree.deleteSubmitWithForcedBranch");
}

/** Footer: error line, cancel, and the danger confirm button. */
function DeleteDialogFooter({
  label,
  canSubmit,
  submitError,
  onCancel,
  onSubmit,
}: {
  label: string;
  canSubmit: boolean;
  submitError: string | null;
  onCancel: () => void;
  onSubmit: () => void;
}) {
  const { t } = useTranslation();
  return (
    <>
      {submitError && (
        <div role="alert" className="text-caption-1-regular text-text-error-primary">
          {submitError}
        </div>
      )}
      <div className="mt-1 flex flex-wrap justify-end gap-2 border-t border-separator-border pt-3">
        <Button variant="secondary" size="small" onClick={onCancel}>
          {t("common.cancel")}
        </Button>
        <Button
          variant="danger"
          size="small"
          disabled={!canSubmit}
          onClick={onSubmit}
        >
          {label}
        </Button>
      </div>
    </>
  );
}

/** 删除 worktree 的分级确认：预加载 git status / 合入状态 / 锁定状态，
 *  把「会丢什么」说清楚；默认保守（不删分支）。确认后对话框即关，删除
 *  走 store.remove 后台执行。 */
type DeleteWorktreeDialogProps = { onClose: () => void } & (
  | { workspace: Workspace }
  | { external: WorktreeInfo; parentId: string }
);

export function DeleteWorktreeDialog(props: DeleteWorktreeDialogProps) {
  // Remount the preflight when the target changes so a previous approval
  // can never apply to the next dialog, even for a single render.
  const parentId = "external" in props ? props.parentId : props.workspace.parentId;
  const repoPath = useChatStore((s) => s.workspaces.find((w) => w.id === parentId)?.path);
  if ("external" in props) {
    if (!repoPath) return null;
    const { path, branch, head } = props.external;
    return <RemovalDialog
      key={JSON.stringify([props.parentId, repoPath, path, branch, head])}
      target={{ id: null, path, name: branch ?? dirNameOf(path), branch, head }}
      repoPath={repoPath}
      onRemoved={() => refreshWorktreeList(props.parentId, repoPath, path)}
      onClose={props.onClose}
    />;
  }
  const { id, path, name } = props.workspace;
  const meta = worktreeMetaOf(props.workspace);
  return <RemovalDialog
    key={JSON.stringify([id, path, repoPath, meta])}
    target={{ id, path, name, branch: meta?.branch ?? null }}
    repoPath={repoPath}
    onClose={props.onClose}
  />;
}

interface RemovalDialogProps {
  target: {
    id: string | null;
    path: string;
    name: string;
    branch: string | null;
    head?: string;
  };
  repoPath?: string;
  onRemoved?: () => void;
  onClose: () => void;
}

function useWorktreeBusy(workspacePath: string) {
  // 进行中保护：该 worktree 有流式会话或活着的终端页签时额外提示。
  const hasStreaming = useChatStore((s) =>
    s.openTabs.some(
      (tab) =>
        tab.workspacePath === workspacePath &&
        s.streamingByKey[sessionKey(tab.engine, tab.sessionId, tab.workspacePath)],
    ),
  );
  const hasTerminals = useTerminalStore(
    (s) => (s.tabsByWorkspace[workspacePath] ?? []).length > 0,
  );
  return hasStreaming || hasTerminals;
}

async function unregisterOnly(workspaceId: string) {
  const { useChatStore } = await import("@/features/chat/store");
  await useChatStore.getState().removeWorkspace(workspaceId);
}

function useRemoval({ target, repoPath, onRemoved, onClose }: RemovalDialogProps) {
  const { t } = useTranslation();
  const { branch: expectedBranch } = target;

  const preflight = useDeletePreflight(target.path, repoPath, target.head);
  // A changed or unreadable checkout still supports directory removal. Never
  // use a stale branch name to remove a ref, even if the user had selected it.
  const force = !!preflight && (
    preflight.branch !== expectedBranch || !preflight.headSaved || preflight.locked !== null
  );
  const branchOption = expectedBranch && preflight?.branchMerge &&
    !force && !preflight.checkedOutAt && !preflight.newlyRegistered
    ? { ...preflight.branchMerge, branch: expectedBranch }
    : null;
  const [deleteBranch, setDeleteBranch] = useState(false);
  const selected = deleteBranch ? branchOption : null;
  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);

  const canSubmit = !submitting && (repoPath ? !!preflight?.revision && !preflight.newlyRegistered : target.id !== null);
  const warnings = buildWarnings(t, preflight, expectedBranch);

  const submit = (onlyRegistration = false) => {
    if (submitting || (!onlyRegistration && !canSubmit)) return;
    if (!repoPath || onlyRegistration) {
      if (target.id === null) return;
      setSubmitting(true);
      setSubmitError(null);
      void unregisterOnly(target.id).then(onClose).catch((error: unknown) => {
        setSubmitting(false);
        setSubmitError(String(error));
      });
      return;
    }
    setSubmitting(true);
    useWorktreeStore.getState().remove({
      workspaceId: target.id,
      worktreePath: target.path,
      repoPath,
      branch: branchOption?.branch ?? null,
      deleteBranch: !!selected,
      ...(selected?.merged === false && { forceDeleteBranch: true }),
      force,
      reviewedRevision: preflight?.revision,
      onResult: (result) => { if (result.ok) onRemoved?.(); },
    });
    onClose();
  };

  return {
    preflight, branchOption, force, warnings, selected,
    setDeleteBranch, submitting, canSubmit, submit, submitError,
  };
}

function RemovalDialog(props: RemovalDialogProps) {
  const { t } = useTranslation();
  const { target, repoPath, onClose } = props;
  const busy = useWorktreeBusy(target.path);
  const {
    preflight, branchOption, force, warnings, selected,
    setDeleteBranch, submitting, canSubmit, submit, submitError,
  } = useRemoval(props);
  const title = t("worktree.deleteTitle", { branch: branchOption?.branch ?? target.name });
  return (
    <ModalShell
      label={title}
      onClose={onClose}
      className="max-h-[90vh] w-[26rem] overflow-y-auto"
    >
      <div className="flex flex-col gap-3">
        <div>
          <h3 className="break-all text-title-3-semibold text-text-primary">
            {title}
          </h3>
          <div className="mt-0.5 break-all text-caption-1-regular text-text-tertiary" title={target.path}>
            {target.path}
          </div>
        </div>

        {!repoPath && (
          <div className="flex items-start gap-2 rounded-lg bg-background-secondary-default p-2.5 text-body-medium text-text-secondary">
            <TriangleAlert aria-hidden className="mt-0.5 size-4 shrink-0 text-text-warning-primary" />
            {t("worktree.deleteParentMissing")}
          </div>
        )}

        {repoPath && (
          <DeleteStatusPanel
            preflight={preflight}
            warnings={warnings}
            busy={busy}
          />
        )}
        {target.id !== null && repoPath && force && (
          <>
            <p className="text-caption-1-regular text-text-secondary">{t("worktree.deleteUnregisterHint")}</p>
            <Button variant="secondary" size="small" disabled={submitting} onClick={() => submit(true)}>
              {t("worktree.deleteUnregisterOnly")}
            </Button>
          </>
        )}

        {repoPath && branchOption && (
          <DeleteBranchOption
            option={branchOption}
            deleteBranch={!!selected}
            onDeleteBranchChange={setDeleteBranch}
            disabled={submitting}
          />
        )}

        {canSubmit && (target.id === null || force) && (
          <div className="text-caption-1-regular text-text-secondary">{t("worktree.deleteExternalHint")}</div>
        )}
        {target.id !== null && (
          <div className="text-caption-1-regular text-text-tertiary">{t("worktree.deleteSessionsKept")}</div>
        )}

        <DeleteDialogFooter
          label={submitLabel(t, repoPath != null, selected)}
          canSubmit={canSubmit}
          submitError={submitError}
          onCancel={onClose}
          onSubmit={() => submit()}
        />
      </div>
    </ModalShell>
  );
}
