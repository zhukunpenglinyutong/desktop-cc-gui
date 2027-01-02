import type { TFunction } from "i18next";
import { create, type StoreApi } from "zustand";
import { safeRandomUUID } from "@/lib/id";
import {
  ipc,
  type WorktreeInfo,
  type WorktreeRemoveResult,
  type WorktreeCreateArgs,
  type WorktreeCreateProgress,
  type WorktreeCreateStage,
  type WorktreeErrorKind,
} from "@/lib/ipc";
import { listen } from "@/lib/transport";
import { randomBranchSuffix, sanitizeDirName } from "./pr-input";

interface CreationOptions {
  parentPath: string;
  openSessionAfter: boolean;
  /** 成功回调等工作区列表刷新后再发，调用方可以立即在新工作区开会话。 */
  onResult?: (result: WorktreeCreateProgress) => void;
}

/** 进行中的创建阶段（后端 validate/fetch/add/register）之外，前端只关心
 *  「还在跑」；failed/canceled 是终态，行保留到用户关闭。 */
export interface PendingCreation extends CreationOptions {
  creationId: string;
  parentWorkspaceId: string;
  branch: string;
  stage: WorktreeCreateStage;
  /** 后端阶段细节（如 pull/1842/head），进度文案的参数。 */
  detail?: string;
  errorKind?: WorktreeErrorKind;
  error?: string;
  /** 重试快照：参数原样重放，仅换新的 creationId。 */
  args: WorktreeCreateArgs;
}

interface WorktreePrefs {
  /** 上次自定义的位置（null = 用默认 <repo>-worktrees 布局）。 */
  location: string | null;
  openSessionAfter: boolean;
}

/** 撞名失败的重试：把末尾三位随机后缀换一个新值（目录还指向旧名字时同步换），
 *  否则「重试」会拿同一个名字再撞一次，永远出不来。只针对 branch_exists /
 *  dir_exists——其它失败原因的参数原样重放。 */
function renameOnConflict(entry: PendingCreation): PendingCreation {
  const kind = entry.errorKind;
  if (kind !== "branch_exists" && kind !== "dir_exists") return entry;
  const base = entry.args.branch.replace(/-\d{3}$/, "");
  let branch = `${base}-${randomBranchSuffix()}`;
  while (branch === entry.args.branch) branch = `${base}-${randomBranchSuffix()}`;
  const oldDir = sanitizeDirName(entry.args.branch);
  const nextPath =
    entry.args.worktreePath && entry.args.worktreePath.endsWith(oldDir)
      ? entry.args.worktreePath.slice(0, entry.args.worktreePath.length - oldDir.length) +
        sanitizeDirName(branch)
      : entry.args.worktreePath;
  // 顶层 branch 是侧栏行显示的名字，必须跟着 args 一起换。
  return { ...entry, branch, args: { ...entry.args, branch, worktreePath: nextPath } };
}

const PREFS_KEY = "ccgui-next.worktreePrefs:v1";
const COLLAPSED_KEY = "ccgui-next.worktreeCollapsedGroups:v1";

function loadCollapsedGroups(): Record<string, true> {
  try {
    const raw = localStorage.getItem(COLLAPSED_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    return Object.fromEntries(Object.keys(parsed).map((k) => [k, true]));
  } catch {
    return {};
  }
}

function loadPrefs(): WorktreePrefs {
  try {
    const raw = localStorage.getItem(PREFS_KEY);
    if (!raw) return { location: null, openSessionAfter: true };
    const parsed = JSON.parse(raw) as Partial<WorktreePrefs>;
    return {
      location: typeof parsed.location === "string" ? parsed.location : null,
      openSessionAfter: parsed.openSessionAfter !== false,
    };
  } catch {
    return { location: null, openSessionAfter: true };
  }
}

interface WorktreeStore {
  pending: PendingCreation[];
  prefs: WorktreePrefs;
  /** 侧栏「WORKTREES · n」分组的折叠集（key = 父工作区 id），持久化。 */
  collapsedGroups: Record<string, true>;
  toggleGroupCollapsed: (parentWorkspaceId: string) => void;
  /** 侧栏与创建窗口共享同一份 Git 清单，按父工作区隔离。 */
  gitByParent: Record<string, { entries: WorktreeInfo[]; error?: string } | undefined>;
  /** 删除在后台执行，期间待添加行不能再登记同一目录。 */
  removingPaths: ReadonlySet<string>;
  /** 后台直接删除：确认框即关，git worktree remove 在后台跑，成功后从
   *  侧栏移除登记；失败走 chat store 的 actionError 横幅。
   *  插件调用时传 silent + onResult：错误与非致命尾巴由调用方自己呈现
   *  （不要同时弹宿主的横幅），并拿到 resolve 结果。 */
  remove: (args: {
    /** null for a Git checkout that was never registered in the sidebar. */
    workspaceId: string | null;
    worktreePath: string;
    repoPath: string;
    branch: string | null;
    deleteBranch: boolean;
    /** Separate opt-in for an unmerged branch in a reviewed checkout. */
    forceDeleteBranch?: boolean;
    reviewedRevision?: string;
    /** Only set by the directory-only confirmation in DeleteWorktreeDialog. */
    force?: boolean;
    silent?: boolean;
    onResult?: (
      outcome: { ok: true; value: WorktreeRemoveResult } | { ok: false; error: unknown },
    ) => void;
  }) => void;
  /** 创建完成后的后续动作（刷新工作区列表/开新会话）。对话框提交即返回，
   *  后续的 git 进度全靠事件驱动。返回本次创建的 creationId：进度事件、
   *  取消与终态都以它为准（插件 bridge 据此等待注册完成）。 */
  start: (args: WorktreeCreateArgs, opts: CreationOptions) => string;
  cancel: (creationId: string) => void;
  retry: (creationId: string) => void;
  dismiss: (creationId: string) => void;
  setPrefs: (patch: Partial<WorktreePrefs>) => void;
  applyProgress: (progress: WorktreeCreateProgress) => void;
}

let eventsReady: Promise<boolean> | null = null;

/** 需要等待终态的调用方可以先等订阅就绪。订阅失败不缓存，下次允许重试。 */
export function ensureWorktreeEvents(): Promise<boolean> {
  return eventsReady ??= listen<WorktreeCreateProgress>("worktree://create-progress", (e) => {
    useWorktreeStore.getState().applyProgress(e.payload);
  }).then(() => true, () => {
    eventsReady = null;
    return false;
  });
}

function newCreationId(): string {
  return safeRandomUUID();
}

type WorktreeActions<Keys extends keyof WorktreeStore> = (
  set: StoreApi<WorktreeStore>["setState"],
  get: StoreApi<WorktreeStore>["getState"],
) => Pick<WorktreeStore, Keys>;

const preferenceActions: WorktreeActions<"toggleGroupCollapsed" | "setPrefs"> = (set, get) => ({
  toggleGroupCollapsed: (parentWorkspaceId) => {
    const next = { ...get().collapsedGroups };
    if (next[parentWorkspaceId]) delete next[parentWorkspaceId];
    else next[parentWorkspaceId] = true;
    set({ collapsedGroups: next });
    try {
      localStorage.setItem(COLLAPSED_KEY, JSON.stringify(next));
    } catch {
      // 写不进去只是折叠状态不持久。
    }
  },

  setPrefs: (patch) => {
    const prefs = { ...get().prefs, ...patch };
    set({ prefs });
    try {
      localStorage.setItem(PREFS_KEY, JSON.stringify(prefs));
    } catch {
      // 隐私模式等写不进去时偏好只是不持久，不影响本次使用。
    }
  },
});

/** The checkout was removed. Report any remaining branch work separately. */
function removalNotice(t: TFunction, result: WorktreeRemoveResult, branch: string | null): string {
  const notes = result.orphanDirectory ? [t("worktree.deleteOrphanNote")] : [];
  if (branch && result.branchConfigError) {
    notes.push(t("worktree.branchConfigError", { branch, message: result.branchConfigError }));
  }
  if (branch && result.branchKeptReason) {
    const detail = result.branchKeptDetail;
    switch (detail?.kind) {
      case "checked_out_elsewhere":
        notes.push(t("worktree.branchKeptInUse", { branch, path: detail.path }));
        break;
      case "unmerged":
        notes.push(t("worktree.branchKeptUnmerged", { branch, base: detail.base }));
        break;
      case "changed":
        notes.push(t("worktree.branchKeptChanged", { branch }));
        break;
      case "git_error":
        notes.push(t("worktree.branchKeptGitError", { branch, message: detail.message }));
        break;
      default:
        notes.push(t(result.branchKeptReason === "checked_out_elsewhere"
          ? "worktree.branchKeptCheckedOut" : "worktree.branchKeptUnknown", { branch }));
    }
  }
  return notes.join(" ");
}

const removeWorktree: WorktreeStore["remove"] = ({
  workspaceId, worktreePath, repoPath, branch, deleteBranch, forceDeleteBranch, reviewedRevision, force = false, silent, onResult,
}) => {
  if (useWorktreeStore.getState().removingPaths.has(worktreePath)) {
    onResult?.({ ok: false, error: "WORKTREE_CHANGED" });
    return;
  }
  useWorktreeStore.setState((s) => ({ removingPaths: new Set(s.removingPaths).add(worktreePath) }));
  void (async () => {
    const [{ useChatStore }, { useTerminalStore }, i18n] = await Promise.all([
      import("@/features/chat/store"),
      import("@/features/terminal/store"),
      import("@/lib/i18n"),
    ]);
    try {
      if (!silent && workspaceId === null) useChatStore.setState({ actionError: null });
      const result = await ipc.gitWorktreeRemove(
        repoPath, worktreePath, branch, deleteBranch,
        {
          reviewedRevision, expectUnregistered: workspaceId === null, force,
          ...(forceDeleteBranch && { forceDeleteBranch: true }),
        },
      );
      useTerminalStore.getState().removeWorkspace(worktreePath);
      if (workspaceId !== null) await useChatStore.getState().removeWorkspace(workspaceId);
      if (!silent) {
        const notice = removalNotice(i18n.default.t.bind(i18n.default), result, branch);
        if (notice) useChatStore.setState({ actionError: notice });
      }
      onResult?.({ ok: true, value: result });
    } catch (error) {
      if (!silent) useChatStore.setState({
        actionError: error === "WORKTREE_CHANGED" ? i18n.default.t("worktree.deleteChanged") : String(error),
      });
      onResult?.({ ok: false, error });
    }
  })().finally(() => {
    useWorktreeStore.setState((s) => {
      const removingPaths = new Set(s.removingPaths);
      removingPaths.delete(worktreePath);
      return { removingPaths };
    });
  });
};

const creationActions: WorktreeActions<"start" | "cancel" | "retry" | "dismiss"> = (set, get) => {
  // Both success and cancellation resolve the IPC with no value. The event is
  // the only way to distinguish them, so subscribe before starting Git.
  const waitingForEvents = new Set<string>();
  const launch = (pending: PendingCreation) => {
    const { creationId, args } = pending;
    waitingForEvents.add(creationId);
    set((s) => ({ pending: [...s.pending, pending] }));
    void ensureWorktreeEvents().then((ready) => {
      if (!waitingForEvents.delete(creationId) || !get().pending.includes(pending)) return;
      const fail = () => get().applyProgress({ creationId, stage: "failed", errorKind: "unknown" });
      if (!ready) return fail();
      // A detailed failure event can arrive before or after the rejection.
      void ipc.gitWorktreeCreate(creationId, args).catch(fail);
    });
  };

  return {
    start: (args, opts) => {
      const creationId = newCreationId();
      launch({
        ...opts,
        creationId,
        parentWorkspaceId: args.parentWorkspaceId,
        branch: args.branch,
        stage: "validate",
        args,
      });
      return creationId;
    },

    cancel: (creationId) => {
      if (waitingForEvents.delete(creationId)) {
        get().applyProgress({ creationId, stage: "canceled" });
        return;
      }
      void ipc.gitWorktreeCreateCancel(creationId).catch(() => undefined);
    },

    retry: (creationId) => {
      const failed = get().pending.find((p) => p.creationId === creationId);
      if (!failed || (failed.stage !== "failed" && failed.stage !== "canceled")) return;
      set((s) => ({ pending: s.pending.filter((p) => p.creationId !== creationId) }));
      const next = renameOnConflict(failed);
      launch({
        ...next,
        creationId: newCreationId(),
        stage: "validate",
        detail: undefined,
        errorKind: undefined,
        error: undefined,
      });
    },

    dismiss: (creationId) => {
      waitingForEvents.delete(creationId);
      set((s) => ({ pending: s.pending.filter((p) => p.creationId !== creationId) }));
    },
  };
};

function completeWorktree(target: PendingCreation, progress: WorktreeCreateProgress) {
  // 注册已在后端落库：重读工作区让侧栏出现子行；按需在该 worktree
  // 里开新会话（先清场再激活，对齐 center-surfaces 契约）。动态引入
  // 避免与 chat store 的模块环。
  void import("@/features/chat/store").then((chat) => {
    const store = chat.useChatStore.getState();
    // 父工作区已归档时侧栏会把子行降级成顶层行（插件自动建的也会）；
    // 在它下面建出新 worktree 视为恢复使用，取消父的归档让子行挂回原处。
    if (store.archivedWorkspaces.includes(target.parentWorkspaceId)) {
      void store.setWorkspaceArchived(target.parentWorkspaceId, false);
    }
    void store.refreshWorkspaces().then(() => {
      target.onResult?.(progress);
      if (!target.openSessionAfter) return;
      void import("@/features/chat/center-surfaces").then((surfaces) => {
        chat.useChatStore
          .getState()
          .startNewChat(target.args.worktreePath, undefined, () => surfaces.dismissCenterSurfaces("keepSplit"));
      });
    });
  });
}

function acceptsProgress(target: PendingCreation, progress: WorktreeCreateProgress): boolean {
  if (target.stage === "canceled") return false;
  if (target.stage !== "failed") return true;
  // An invoke rejection can win the race against the detailed backend error.
  // Enrich that fallback only, without replaying completion or restarting Git.
  return target.errorKind === "unknown" && progress.stage === "failed"
    && (!!progress.error || (progress.errorKind != null && progress.errorKind !== "unknown"));
}

const progressActions: WorktreeActions<"applyProgress"> = (set, get) => ({
  applyProgress: (progress) => {
    const target = get().pending.find((p) => p.creationId === progress.creationId);
    if (!target || !acceptsProgress(target, progress)) return;
    if (progress.stage === "done") {
      set((s) => ({ pending: s.pending.filter((p) => p.creationId !== progress.creationId) }));
      completeWorktree(target, progress);
      return;
    }
    const terminal = progress.stage === "failed" || progress.stage === "canceled";
    set((s) => ({
      pending: s.pending.map((p) =>
        p.creationId === progress.creationId
          ? {
              ...p,
              onResult: terminal ? undefined : p.onResult,
              stage: progress.stage,
              detail: progress.message,
              errorKind: progress.errorKind,
              error: progress.error,
            }
          : p,
      ),
    }));
    if (terminal) target.onResult?.(progress);
  },
});

export const useWorktreeStore = create<WorktreeStore>((set, get) => ({
  pending: [],
  prefs: loadPrefs(),
  collapsedGroups: loadCollapsedGroups(),
  gitByParent: {},
  removingPaths: new Set(),
  remove: removeWorktree,
  ...preferenceActions(set, get),
  ...creationActions(set, get),
  ...progressActions(set, get),
}));
