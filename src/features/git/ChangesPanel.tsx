import {
  memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState,
  useSyncExternalStore, type RefObject,
} from "react";
import { useTranslation } from "react-i18next";
import { ConfirmDialog } from "@/components/dialogs";
import type { GitStatus } from "@/lib/ipc";
import { cx } from "@/utils/cx";
import { useFilesStore } from "@/features/files/store";
import { resolveWorkspaceRepository } from "@/features/files/repositorySelection";
import { useGitStore } from "./store";
import { ChangesPanelHeader } from "./ChangesPanelHeader";
import { CommitFooter } from "./CommitFooter";
import {
  ChangesFileContextMenu,
  useChangesFileMenu,
  type ChangesFileMenuOpener,
} from "./ChangesFileContextMenu";
import { NotRepoState } from "./NotRepoState";
import { StatusErrorState } from "./StatusErrorState";
import { GroupSection } from "./ChangesGroup";
import { useChangesActions, useRepositoryFeedback, type ChangesActions } from "./use-changes-actions";

function useVisibleGitValue<Value>(
  visible: boolean,
  select: (state: ReturnType<typeof useGitStore.getState>) => Value,
) {
  const previous = useRef<Value>();
  const subscribe = useCallback(
    (notify: () => void) => (visible ? useGitStore.subscribe(notify) : () => {}),
    [visible],
  );
  const value = useSyncExternalStore(
    subscribe,
    () => (visible ? select(useGitStore.getState()) : previous.current),
  );
  useLayoutEffect(() => {
    previous.current = value;
  }, [value]);
  return value;
}

const VIEW_MODE_KEY = "ccgui-next.git.viewMode";

/** Persisted flat/tree preference. The read lives in the lazy initializer, so
 *  a disabled localStorage only costs one fallback on first mount. */
function useGitViewMode() {
  const [viewMode, setViewMode] = useState<"flat" | "tree">(() => {
    try {
      return (localStorage.getItem(VIEW_MODE_KEY) as "flat" | "tree") || "tree";
    } catch {
      return "tree";
    }
  });

  const toggleViewMode = useCallback(() => {
    const next = viewMode === "tree" ? "flat" : "tree";
    setViewMode(next);
    try {
      localStorage.setItem(VIEW_MODE_KEY, next);
    } catch {
      // Private mode / quota: the session keeps the choice.
    }
  }, [viewMode]);

  return { viewMode, toggleViewMode };
}

/** Normalize a path for equality checks: unify separators, drop trailing
 *  slashes, and fold case for Windows drive-letter and UNC paths. */
function comparablePath(path: string, windows: boolean): string {
  const unified = path.replace(/\\/g, "/").replace(/\/+$/, "");
  return windows ? unified.toLowerCase() : unified;
}

export function ChangesPanel({
  workspacePath,
  repoPath,
  className,
  visible = true,
}: {
  workspacePath: string;
  /** Pin the panel to this repository instead of following the file tree's
   *  selection — for callers that render the panel outside the files
   *  context, where a global selectedPath would silently steer it. */
  repoPath?: string;
  className?: string;
  visible?: boolean;
}) {
  const selectedPath = useFilesStore((s) => s.selectedPath);
  const repositories = useFilesStore((s) => s.repositories);
  const requested = useGitStore((s) => s.changesTarget?.workspacePath === workspacePath ? s.changesTarget : null);
  const gitWorkspacePath = useMemo(
    () =>
      repoPath ??
      resolveWorkspaceRepository({
        selectedPath: requested?.path ?? selectedPath,
        repositoryRoots: Object.keys(repositories),
        workspacePath,
      }),
    [repositories, selectedPath, workspacePath, repoPath, requested],
  );
  useEffect(() => {
    if (!visible || !requested) return;
    let current = true;
    const git = useGitStore.getState();
    void git.refresh(gitWorkspacePath, true).then(() => {
      if (!current || useGitStore.getState().changesTarget !== requested) return;
      const status = useGitStore.getState().statusByWorkspace[gitWorkspacePath];
      const unifiedRoot = gitWorkspacePath.replace(/\\/g, "/");
      const windows = /^[a-z]:/i.test(unifiedRoot) || unifiedRoot.startsWith("//");
      const root = comparablePath(gitWorkspacePath, windows);
      const requestedPath = comparablePath(requested.path, windows);
      const relativePath = requestedPath.startsWith(`${root}/`)
        ? requestedPath.slice(root.length + 1)
        : requestedPath;
      const matches = (file: { path: string }) =>
        comparablePath(file.path, windows) === relativePath
        || comparablePath(`${root}/${file.path}`, windows) === requestedPath;
      const unstaged = status?.unstaged.find(matches) ?? status?.untracked.find(matches);
      const staged = status?.staged.find(matches);
      if (unstaged || staged) git.openDiff(gitWorkspacePath, { file: (unstaged ?? staged)!.path, staged: !unstaged });
      useGitStore.setState({ changesTarget: null });
    });
    return () => { current = false; };
  }, [visible, gitWorkspacePath, requested]);
  const feedback = useRepositoryFeedback(gitWorkspacePath);

  // A repository change invalidates paths, selected files, branch forms and
  // unconfirmed destructive actions. Hiding this same repository does not.
  return (
    <RepositoryChanges
      key={gitWorkspacePath}
      gitWorkspacePath={gitWorkspacePath}
      followedRepoPath={repoPath === undefined && gitWorkspacePath !== workspacePath
        ? gitWorkspacePath
        : undefined}
      feedback={feedback}
      className={className}
      visible={visible}
    />
  );
}

type Feedback = ReturnType<typeof useRepositoryFeedback>;

interface RepositoryProps {
  gitWorkspacePath: string;
  followedRepoPath?: string;
  className?: string;
  feedback: Feedback;
  visible: boolean;
}

function useRepositoryStatus(gitWorkspacePath: string, visible: boolean) {
  const status = useVisibleGitValue(visible, (s) => s.statusByWorkspace[gitWorkspacePath]);
  const notRepo = useVisibleGitValue(visible, (s) => s.notRepoByWorkspace[gitWorkspacePath]);
  const refreshError = useVisibleGitValue(visible, (s) => s.errorByWorkspace[gitWorkspacePath]);
  // A failed refresh clears the status, so its reason is the whole body
  // rather than a header line over an endless "loading".
  const statusError = status ? null : (refreshError ?? null);
  const branches = useVisibleGitValue(visible, (s) => s.branchesByWorkspace[gitWorkspacePath]);
  useEffect(() => {
    if (!visible) return;
    void useGitStore.getState().refresh(gitWorkspacePath);
    void useGitStore.getState().loadBranches(gitWorkspacePath);
  }, [gitWorkspacePath, visible]);

  return { status, notRepo, refreshError, statusError, branches };
}

function useChangesScroll(visible: boolean) {
  const [scrollElement, setScrollElement] = useState<HTMLDivElement | null>(null);
  const scrollOffset = useRef(0);

  useLayoutEffect(() => {
    if (visible && scrollElement) scrollElement.scrollTop = scrollOffset.current;
  }, [visible, scrollElement]);

  return { scrollElement, setScrollElement, scrollOffset };
}

function RepositoryChanges({
  gitWorkspacePath, followedRepoPath, className, feedback, visible,
}: RepositoryProps) {
  const { status, notRepo, refreshError, statusError, branches } =
    useRepositoryStatus(gitWorkspacePath, visible);
  const { viewMode, toggleViewMode } = useGitViewMode();
  const actions = useChangesActions(gitWorkspacePath, status, feedback);
  const { pending, run, actionError } = feedback;
  const fileMenu = useChangesFileMenu(gitWorkspacePath, visible);
  const scroll = useChangesScroll(visible);

  const header = visible ? (
    <ChangesPanelHeader
      workspacePath={gitWorkspacePath}
      // Name the repository when the panel followed the file tree's
      // selection into a nested repo — otherwise a commit there looks
      // identical to one against the workspace root.
      followedRepoPath={followedRepoPath}
      notRepo={notRepo ?? false}
      branch={status?.branch}
      ahead={status?.ahead}
      behind={status?.behind}
      branches={branches}
      pending={pending}
      error={actionError ?? (statusError ? null : refreshError) ?? null}
      run={run}
      onDismissError={actions.dismissError}
      viewMode={viewMode}
      onToggleViewMode={toggleViewMode}
    />
  ) : null;

  if (notRepo) {
    return (
      <aside
        style={{ display: visible ? undefined : "none" }}
        className={cx("flex h-full flex-col bg-background-primary-default", className)}
      >
        {header}
        <NotRepoState
          busy={pending.init === true}
          onInit={() => run("init", () => useGitStore.getState().init(gitWorkspacePath))}
        />
      </aside>
    );
  }

  return (
    <aside
      style={{ display: visible ? undefined : "none" }}
      className={cx("flex h-full min-h-0 flex-col bg-background-primary-default", className)}
    >
      {header}
      {/* Only the list and the commit box give way to a status-read failure;
          open confirmations and the row menu stay put instead of vanishing
          and resurfacing with stale paths once the status is back. */}
      {statusError ? (
        <StatusErrorState
          message={statusError}
          busy={pending.retryStatus === true}
          onRetry={() =>
            run("retryStatus", () => useGitStore.getState().refresh(gitWorkspacePath, true))
          }
        />
      ) : (
        <ChangesList
          workspacePath={gitWorkspacePath}
          visible={visible}
          scroll={scroll}
          status={status}
          actions={actions}
          feedback={feedback}
          viewMode={viewMode}
          onRowContextMenu={fileMenu.openMenu}
        />
      )}
      <ChangesConfirmDialogs
        visible={visible}
        discardTarget={actions.discardTarget}
        pendingCommitPlan={actions.pendingCommitPlan}
        onConfirmDiscard={actions.confirmDiscard}
        onCancelDiscard={() => actions.setDiscardTarget(null)}
        onConfirmPlan={actions.confirmCommitPlan}
        onCancelPlan={() => actions.setPendingCommitPlan(null)}
      />
      {visible && fileMenu.menu && (
        <ChangesFileContextMenu menu={fileMenu.menu} run={run} onClose={fileMenu.closeMenu} />
      )}
    </aside>
  );
}

interface ChangesListProps {
  workspacePath: string;
  visible: boolean;
  scroll: ReturnType<typeof useChangesScroll>;
  status: GitStatus | undefined;
  actions: ChangesActions;
  feedback: Feedback;
  viewMode: "flat" | "tree";
  onRowContextMenu: ChangesFileMenuOpener;
}

function ChangesList({
  workspacePath, visible, scroll, status, actions, feedback, viewMode, onRowContextMenu,
}: ChangesListProps) {
  const { pending, commitMsg, setCommitMsg, run } = feedback;
  const { selectedFiles, handleCommitSelected } = actions;
  const { scrollElement, setScrollElement, scrollOffset } = scroll;

  return (
    <>
      <div
        ref={setScrollElement}
        className="min-h-0 flex-1 overflow-y-auto overscroll-contain"
        onScroll={(event) => {
          if (visible) scrollOffset.current = event.currentTarget.scrollTop;
        }}
      >
        <ChangesBody
          status={status}
          visible={visible}
          scrollElement={scrollElement}
          scrollOffset={scrollOffset}
          pending={pending}
          viewMode={viewMode}
          actions={actions}
          onRowContextMenu={onRowContextMenu}
        />
      </div>
      {visible && (
        <CommitFooter
          workspacePath={workspacePath}
          stagedCount={status?.staged.length ?? 0}
          selectedCount={selectedFiles.size}
          onCommitSelected={handleCommitSelected}
          busy={pending.commit === true}
          commitMsg={commitMsg}
          onCommitMsgChange={setCommitMsg}
          run={run}
        />
      )}
    </>
  );
}

/** Discard and commit-plan confirmations: conditions stay together so the
 *  panel body's JSX does not grow another two conditional blocks. */
function ChangesConfirmDialogs({
  visible,
  discardTarget,
  pendingCommitPlan,
  onConfirmDiscard,
  onCancelDiscard,
  onConfirmPlan,
  onCancelPlan,
}: {
  visible: boolean;
  discardTarget: string[] | null;
  pendingCommitPlan: ChangesActions["pendingCommitPlan"];
  onConfirmDiscard: () => void;
  onCancelDiscard: () => void;
  onConfirmPlan: () => void;
  onCancelPlan: () => void;
}) {
  const { t } = useTranslation();
  if (!visible) return null;
  return (
    <>
      {discardTarget !== null && (
        <ConfirmDialog
          danger
          message={
            discardTarget.length === 1
              ? t("git.discardConfirm", { path: discardTarget[0] })
              : t("git.discardAllConfirm", { count: discardTarget.length })
          }
          onConfirm={onConfirmDiscard}
          onCancel={onCancelDiscard}
        />
      )}
      {pendingCommitPlan !== null && (
        <ConfirmDialog
          message={t("git.commitUnstageConfirm", {
            count: pendingCommitPlan.toUnstage.length,
          })}
          onConfirm={onConfirmPlan}
          onCancel={onCancelPlan}
        />
      )}
    </>
  );
}

/* -------------------------------------------------------------------------- */
interface ChangesBodyProps {
  status: GitStatus | undefined;
  visible: boolean;
  scrollElement: HTMLDivElement | null;
  scrollOffset: RefObject<number>;
  pending: Record<string, true>;
  viewMode: "flat" | "tree";
  actions: ChangesActions;
  onRowContextMenu: ChangesFileMenuOpener;
}

function ChangesBody({
  status, visible, scrollElement, scrollOffset, pending, viewMode, actions, onRowContextMenu,
}: ChangesBodyProps) {
  const { t } = useTranslation();
  if (!status) return <ChangesPlaceholder text={t("common.loading")} />;
  const total = status.staged.length + status.unstaged.length + status.untracked.length;
  if (total === 0) return <ChangesPlaceholder text={t("git.noChanges")} />;

  const shared = {
    visible,
    scrollElement,
    scrollOffset,
    viewMode,
    selectedFiles: actions.selectedFiles,
    onToggleSelectFile: actions.toggleSelectFile,
    onToggleSelectDir: actions.toggleSelectDir,
    onToggleSelectGroup: actions.toggleSelectGroup,
    onRowContextMenu,
  };
  const worktree = {
    ...shared,
    groupActionLabel: t("git.stageAll"),
    onGroupAction: actions.stage,
    rowActionLabel: t("git.stage"),
    rowActionKind: "stage" as const,
    onRowAction: actions.stageOne,
    rowDiscardLabel: t("git.discard"),
    onRowDiscard: actions.discardRow,
    groupDiscardLabel: t("git.discardAll"),
    onGroupDiscard: actions.setDiscardTarget,
    onOpen: actions.openUnstagedDiff,
    actionBusy: pending.stage === true,
  };
  return (
    <>
      <ChangesSummary status={status} selectedCount={actions.selectedFiles.size} />
      <GroupSection
        {...shared}
        title={t("git.staged")}
        entries={status.staged}
        groupActionLabel={t("git.unstageAll")}
        onGroupAction={actions.unstage}
        rowActionLabel={t("git.unstage")}
        rowActionKind="unstage"
        onRowAction={actions.unstageOne}
        onOpen={actions.openStagedDiff}
        actionBusy={pending.unstage === true}
      />
      <GroupSection {...worktree} title={t("git.unstaged")} entries={status.unstaged} />
      <GroupSection {...worktree} title={t("git.untracked")} entries={status.untracked} isNew />
    </>
  );
}

/** Centered loading / no-changes placeholder. */
function ChangesPlaceholder({ text }: { text: string }) {
  return (
    <div className="flex h-full items-center justify-center p-4">
      <p className="text-body-medium text-text-tertiary">{text}</p>
    </div>
  );
}

const ChangesSummary = memo(function ChangesSummary({
  status,
  selectedCount,
}: {
  status: GitStatus;
  selectedCount: number;
}) {
  const { t } = useTranslation();
  const all = [...status.staged, ...status.unstaged, ...status.untracked];
  const adds = all.reduce((n, f) => n + (f.additions ?? 0), 0);
  const dels = all.reduce((n, f) => n + (f.deletions ?? 0), 0);
  return (
    <div className="sticky top-0 z-20 flex items-center justify-between border-b border-separator-border bg-background-primary-default px-3 py-2">
      <div className="flex items-center gap-1.5">
        <span className="text-body-medium text-text-primary">
          {all.length} {t("git.uncommittedChanges")}
        </span>
        <span className="text-xs text-state-success-text">+{adds}</span>
        <span className="text-xs text-text-error-primary">−{dels}</span>
      </div>
      {selectedCount > 0 && (
        <span className="text-xs font-medium text-text-secondary">
          {t("git.selectedCount", { count: selectedCount })}
        </span>
      )}
    </div>
  );
});
