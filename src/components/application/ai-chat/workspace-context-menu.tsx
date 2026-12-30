import { WorkspaceEngineDialog } from "@/features/chat/WorkspaceEngineDialog";
import { ModalShell } from "@/components/dialogs";
import { Button } from "@/components/base/buttons/button";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import Archive from "lucide-react/dist/esm/icons/archive";
import ArchiveRestore from "lucide-react/dist/esm/icons/archive-restore";
import FolderOpen from "lucide-react/dist/esm/icons/folder-open";
import FolderPlus from "lucide-react/dist/esm/icons/folder-plus";
import GitBranchPlus from "lucide-react/dist/esm/icons/git-branch-plus";
import Link2 from "lucide-react/dist/esm/icons/link-2";
import Cpu from "lucide-react/dist/esm/icons/cpu";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import Pin from "lucide-react/dist/esm/icons/pin";
import PinOff from "lucide-react/dist/esm/icons/pin-off";
import Trash2 from "lucide-react/dist/esm/icons/trash-2";
import Puzzle from "lucide-react/dist/esm/icons/puzzle";
import ShieldCheck from "lucide-react/dist/esm/icons/shield-check";
import { ContextMenu, type ContextMenuEntry } from "@/components/context-menu";
import { useChatStore } from "@/features/chat/store";
import { useWorktreeStore } from "@/features/worktree/store";
import { worktreePathKey } from "@/features/worktree/use-worktree-list";
import { useWorkspaceExtensionSetting } from "@/features/settings/useWorkspaceExtensionSetting";
import { isWeb } from "@/lib/platform";
import { ipc, worktreeMetaOf, type PiTrustTarget, type Workspace } from "@/lib/ipc";
import { copyText } from "@/lib/clipboard";
import { errorText } from "@/lib/errors";
import {
  compareByOrder,
  pluginIdFromRegistryKey,
  useRegistry,
  workspaceMenuRegistry,
  type WorkspaceMenuItemDef,
  type WorkspaceMenuLabelValue,
  type WorkspaceMenuStatusTone,
} from "@ccgui/plugin-sdk";
import { PluginBoundary } from "@/features/plugins/boundary/PluginBoundary";

export interface WorkspaceMenuState {
  x: number;
  y: number;
  workspaceId: string;
  /** Row lives in the 已归档 section: the archive entry flips to 取消归档. */
  archived: boolean;
}

export interface BlankMenuState {
  x: number;
  y: number;
}

/** Platform-appropriate label for the worktree's "reveal in file manager" row. */
function revealLabel(t: TFunction): string {
  const platform = navigator.platform;
  if (platform.includes("Mac")) return t("files.revealInFinder");
  if (platform.includes("Win")) return t("files.revealInExplorer");
  return t("files.revealInFileManager");
}

/** Discovered worktrees have a path but no workspace ID for workspace actions. */
export function workspacePathEntries(
  t: TFunction,
  path: string,
  worktree?: { lockReason?: string; onDelete?: () => void },
): (ContextMenuEntry | "separator")[] {
  const entries: (ContextMenuEntry | "separator")[] = [{
    id: "copy-path",
    label: t("files.copyPath"),
    icon: <Link2 className="size-4" aria-hidden />,
    onSelect: () => void copyText(path),
  }];
  if (!worktree) return entries;
  entries.push({
    id: "reveal-worktree",
    label: revealLabel(t),
    icon: <FolderOpen className="size-4" aria-hidden />,
    onSelect: () => void ipc.revealInFileManager(path).catch((error: unknown) => {
      useChatStore.setState({ actionError: errorText(error) });
    }),
  });
  const { lockReason, onDelete } = worktree;
  if (onDelete) {
    entries.push("separator", {
      id: "delete-worktree",
      label: t("worktree.deleteWorktree"),
      icon: <Trash2 className="size-4" aria-hidden />,
      danger: true,
      disabled: lockReason !== undefined,
      title: lockReason === undefined ? undefined : lockReason || t("worktree.lockedDeleteDisabled"),
      onSelect: onDelete,
    });
  }
  return entries;
}

interface WorkspaceMenuEntriesOptions {
  menu: WorkspaceMenuState;
  workspace: Workspace | undefined;
  isWorktree: boolean;
  /** git-level lock reason; `undefined` = deletable, `""` = locked, no reason. */
  lockReason: string | undefined;
  t: TFunction;
  onSetAlias?: (workspaceId: string) => void;
  onSetArchived?: (workspaceId: string, archived: boolean) => void;
  onSetPinned?: (workspaceId: string, pinned: boolean) => void;
  onNewWorktree?: (workspaceId: string) => void;
  onDeleteWorktree?: (workspaceId: string) => void;
}

/** Builds the row menu: worktree rows get reveal/delete, plain rows get the
 *  archive toggle; copy-path shows for every known workspace; alias and
 *  new-worktree entries show whenever enabled. */
function buildWorkspaceMenuEntries({
  menu,
  workspace,
  isWorktree,
  lockReason,
  t,
  onSetAlias,
  onSetArchived,
  onSetPinned,
  onNewWorktree,
  onDeleteWorktree,
}: WorkspaceMenuEntriesOptions): (ContextMenuEntry | "separator")[] {
  const entries: (ContextMenuEntry | "separator")[] = [];
  if (onNewWorktree && workspace) {
    entries.push({
      id: "new-worktree",
      label: t("worktree.newWorktree"),
      icon: <GitBranchPlus className="size-4" aria-hidden />,
      onSelect: () => onNewWorktree(menu.workspaceId),
    });
  }
  if (onSetAlias) {
    entries.push({
      id: "set-alias",
      label: t("chat.setWorkspaceAlias"),
      icon: <Pencil className="size-4" aria-hidden />,
      onSelect: () => onSetAlias(menu.workspaceId),
    });
  }
  if (onSetPinned && workspace && !isWorktree && !menu.archived) {
    entries.push({
      id: "toggle-pin",
      label: t(workspace.pinned ? "chat.unpinWorkspace" : "chat.pinWorkspace"),
      icon: workspace.pinned ? <PinOff className="size-4" aria-hidden /> : <Pin className="size-4" aria-hidden />,
      onSelect: () => onSetPinned(menu.workspaceId, !workspace.pinned),
    });
  }
  if (workspace) {
    entries.push(...workspacePathEntries(t, workspace.path, isWorktree ? {
      lockReason,
      onDelete: onDeleteWorktree && (() => onDeleteWorktree(menu.workspaceId)),
    } : undefined));
  }
  if (onSetArchived && !isWorktree) {
    entries.push({
      id: "toggle-archive",
      label: menu.archived ? t("chat.unarchiveWorkspace") : t("chat.archiveWorkspace"),
      icon: menu.archived ? (
        <ArchiveRestore className="size-4" aria-hidden />
      ) : (
        <Archive className="size-4" aria-hidden />
      ),
      onSelect: () => onSetArchived(menu.workspaceId, !menu.archived),
    });
  }
  return entries;
}

/** Status parenthetical tones (SDK `WorkspaceMenuLabel.status`): semantic
 *  tokens only — a plugin picks a tone, never a color. */
const workspaceMenuStatusClassNames: Record<WorkspaceMenuStatusTone, string> = {
  success: "text-notification-success-foreground",
  muted: "text-text-tertiary",
};

function renderWorkspaceMenuLabel(label: WorkspaceMenuLabelValue): ContextMenuEntry["label"] {
  if (typeof label === "string") return label;
  if (!label.status) return label.text;
  return (
    <>
      {label.text}{" "}
      <span
        className={workspaceMenuStatusClassNames[label.status.tone]}
        data-workspace-menu-status
      >
        ({label.status.text})
      </span>
    </>
  );
}

/** Registered extension entries (`ctx.ui.registerWorkspaceMenuItem`), resolved
 *  against the row the user right-clicked — never the active workspace.
 *  Extension callbacks are foreign code: a throwing `label`/`visible` drops
 *  that one entry instead of taking the sidebar down, and a failing `onSelect`
 *  (sync throw or rejected promise) is reported and swallowed. */
function buildExtensionEntries(
  defs: readonly WorkspaceMenuItemDef[],
  target: { workspaceId: string; archived: boolean },
): ContextMenuEntry[] {
  const entries: ContextMenuEntry[] = [];
  // compareByOrder: undefined order sorts last, ties break by id.
  for (const def of [...defs].sort(compareByOrder)) {
    const Icon = def.icon ?? Puzzle;
    try {
      if (def.visible?.(target) === false) continue;
      entries.push({
        id: def.id,
        label: renderWorkspaceMenuLabel(def.label(target)),
        icon: def.icon ? (
          <PluginBoundary
            pluginId={pluginIdFromRegistryKey(def.id)}
            fallback={<Puzzle className="size-4" aria-hidden />}
          >
            <Icon className="size-4" aria-hidden />
          </PluginBoundary>
        ) : (
          <Icon className="size-4" aria-hidden />
        ),
        onSelect: () => {
          try {
            void Promise.resolve(def.onSelect(target)).catch((error: unknown) =>
              console.error(`[plugins] workspace menu ${def.id} onSelect failed`, error),
            );
          } catch (error) {
            console.error(`[plugins] workspace menu ${def.id} onSelect failed`, error);
          }
        },
      });
    } catch (error) {
      console.error(`[plugins] workspace menu ${def.id} failed to resolve`, error);
    }
  }
  return entries;
}

interface WorkspaceContextMenuProps {
  menu: WorkspaceMenuState;
  onClose: () => void;
  onSetAlias?: (workspaceId: string) => void;
  onSetArchived?: (workspaceId: string, archived: boolean) => void;
  onSetPinned?: (workspaceId: string, pinned: boolean) => void;
  onNewWorktree?: (workspaceId: string) => void;
  onDeleteWorktree?: (workspaceId: string) => void;
}

function useWorkspaceMenuTarget(menu: WorkspaceMenuState) {
  // Worktree 子行与普通行共用此菜单：worktree 行多出「在访达中显示」
  // 与「删除 Worktree…」，隐藏归档（子行不支持归档/分组/拖拽）。
  const workspace = useChatStore((s) => s.workspaces.find((w) => w.id === menu.workspaceId));
  const isWorktree = workspace != null && (worktreeMetaOf(workspace) != null || workspace.parentId != null);
  // git 层面 locked 的 worktree 禁删（原因进 title，不谎报可点）。
  const lockReason = useWorktreeStore((s) => {
    if (!workspace?.parentId) return undefined;
    const path = worktreePathKey(workspace.path);
    const entry = s.gitByParent[workspace.parentId]?.entries.find((w) => worktreePathKey(w.path) === path);
    return entry?.locked ? entry.lockReason ?? "" : undefined;
  });
  return { workspace, isWorktree, lockReason };
}

function useWorkspaceTrust(piWorkspace: Workspace | undefined, t: TFunction) {
  const path = piWorkspace?.path;
  // Also recognize WSL shares opened directly, without plugin metadata.
  const isWsl = (piWorkspace?.meta && "wsl" in piWorkspace.meta) ||
    (path && /^[\\/]{2}(?:\?[\\/]unc[\\/])?wsl(?:\$|\.localhost)(?:[\\/]|$)/i.test(path));
  const id = isWsl ? undefined : piWorkspace?.id;
  const piTarget = useMemo(() => id && path ? { id, path } : null, [id, path]);
  const [confirmation, setConfirmation] = useState<{
    target: NonNullable<typeof piTarget>;
    snapshot?: PiTrustTarget | null;
  } | null>(null);
  useEffect(() => setConfirmation(null), [id]);
  const prepareConfirmation = () => {
    if (!piTarget) return;
    const pending = { target: piTarget };
    setConfirmation(pending);
    void ipc.preparePiWorkspaceTrust(piTarget.id, piTarget.path).catch(() => null).then((snapshot) => {
      setConfirmation((current) => current === pending ? { ...pending, snapshot } : current);
    });
  };
  const trust = useWorkspaceExtensionSetting(piTarget);
  const trustError = trust.value === null
    ? t("chat.piWorkspaceTrustUnknown")
    : trust.failed ? t("chat.piWorkspaceTrustSaveFailed") : null;
  return { piTarget, isWsl, confirmation, setConfirmation, prepareConfirmation, trust, trustError };
}

type WorkspaceTrust = ReturnType<typeof useWorkspaceTrust>;

function insertTrustEntry(
  builtins: (ContextMenuEntry | "separator")[],
  { piTarget, isWsl, trust, trustError, prepareConfirmation }: WorkspaceTrust,
  t: TFunction,
) {
  const copyPathIndex = builtins.findIndex((entry) => entry !== "separator" && entry.id === "copy-path");
  let label: string;
  if (isWsl) label = t("chat.piWorkspaceTrustWsl");
  else if (trust.value === undefined) label = t("chat.piWorkspaceTrustLoading");
  else if (trust.value === null) label = t("chat.piWorkspaceTrustUnknown");
  else {
    const action = t(trust.value ? "chat.piWorkspaceTrustRevoke" : "chat.piWorkspaceTrustEnable");
    label = trustError ? `${trustError} · ${action}` : action;
  }
  builtins.splice(copyPathIndex + 1, 0, {
    id: "pi-workspace-trust",
    label: <span className="whitespace-normal">{label}</span>,
    icon: <ShieldCheck className="size-4" aria-hidden />,
    title: trust.value == null ? label : t("chat.piWorkspaceTrustConfirmBody"),
    disabled: !piTarget || trust.value == null || trust.saving,
    onSelect: () => {
      if (trust.value) void trust.save(false);
      else prepareConfirmation();
    },
    keepOpen: true,
  });
}

function WorkspaceTrustConfirmation({
  confirmation,
  trustState,
  t,
}: {
  confirmation: NonNullable<WorkspaceTrust["confirmation"]>;
  trustState: WorkspaceTrust;
  t: TFunction;
}) {
  const { trust, trustError, piTarget, setConfirmation } = trustState;
  const { target, snapshot } = confirmation;
  const changed = target !== piTarget || (snapshot && trust.changedTarget === snapshot);
  const error = changed ? t("chat.piWorkspaceTrustChanged")
    : snapshot === null ? t("chat.piWorkspaceTrustUnknown") : trustError;
  const confirm = async () => {
    if (snapshot && !changed && await trust.save(true, snapshot)) {
      setConfirmation((current) => current === confirmation ? null : current);
    }
  };
  return (
    <ModalShell
      label={t("chat.piWorkspaceTrustConfirmTitle")}
      onClose={() => { if (!trust.saving) setConfirmation(null); }}
    >
      <div className="flex flex-col gap-3 text-body-medium">
        <p className="font-semibold">{t("chat.piWorkspaceTrustConfirmTitle")}</p>
        <p className="break-all">{target.path}</p>
        {snapshot === undefined && <p role="status">{t("chat.piWorkspaceTrustLoading")}</p>}
        {snapshot && snapshot.root !== target.path && <p className="break-all">→ {snapshot.root}</p>}
        <p>{t("chat.piWorkspaceTrustConfirmBody")}</p>
        {error && <p role="alert" className="text-text-error-primary">{error}</p>}
      </div>
      <div className="mt-4 flex justify-end gap-2">
        <Button variant="secondary" size="small" disabled={trust.saving} onClick={() => setConfirmation(null)}>
          {t("common.cancel")}
        </Button>
        <Button
          size="small"
          disabled={trust.saving || !snapshot || changed || trust.value !== false}
          onClick={() => void confirm()}
        >
          {t("common.confirm")}
        </Button>
      </div>
    </ModalShell>
  );
}

/**
 * Right-click menu for sidebar workspace rows. Chrome (portal anchoring,
 * viewport clamping, Escape/outside dismissal) comes from the shared
 * ContextMenu; this component only owns the workspace action entries.
 */
export function WorkspaceContextMenu({
  menu,
  onClose,
  onSetAlias,
  onSetArchived,
  onSetPinned,
  onNewWorktree,
  onDeleteWorktree,
}: WorkspaceContextMenuProps) {
  const { t } = useTranslation();
  const { workspace, isWorktree, lockReason } = useWorkspaceMenuTarget(menu);
  // Read in render so a language flip or an owner's state change re-labels an
  // open menu.
  const extensionDefs = useRegistry(workspaceMenuRegistry);
  const target = { workspaceId: menu.workspaceId, archived: menu.archived };

  const builtins = buildWorkspaceMenuEntries({
    menu,
    workspace,
    isWorktree,
    lockReason,
    t,
    onSetAlias,
    onSetArchived,
    onSetPinned,
    onNewWorktree,
    onDeleteWorktree,
  });
  const [choosingEngine, setChoosingEngine] = useState(false);
  const piWorkspace = !isWeb && !menu.archived ? workspace : undefined;
  const trustState = useWorkspaceTrust(piWorkspace, t);
  const { confirmation, piTarget } = trustState;
  if (piWorkspace) insertTrustEntry(builtins, trustState, t);
  if (workspace && !menu.archived) {
    const destructiveIndex = builtins.findIndex((entry) =>
      entry === "separator" || entry.id === "toggle-archive",
    );
    builtins.splice(destructiveIndex < 0 ? builtins.length : destructiveIndex, 0, {
      id: "workspace-default-engine",
      label: t("chat.workspaceDefaultEngine"),
      icon: <Cpu className="size-4" aria-hidden />,
      onSelect: () => setChoosingEngine(true),
      keepOpen: true,
    });
  }
  const extensions = buildExtensionEntries(extensionDefs, target);
  const entries: (ContextMenuEntry | "separator")[] =
    builtins.length > 0 && extensions.length > 0
      ? [...builtins, "separator", ...extensions]
      : [...builtins, ...extensions];
  // An extension-only menu whose last owner unloads while it is open has
  // nothing left to show: close instead of leaving an empty popover.
  useEffect(() => {
    if (entries.length === 0) onClose();
  }, [entries.length, onClose]);
  if (entries.length === 0) return null;

  if (choosingEngine && workspace) {
    return <WorkspaceEngineDialog workspace={workspace} onClose={onClose} />;
  }
  if (confirmation && confirmation.target.id === piTarget?.id) {
    return <WorkspaceTrustConfirmation confirmation={confirmation} trustState={trustState} t={t} />;
  }
  return (
    <ContextMenu
      x={menu.x}
      y={menu.y}
      ariaLabel={menu.workspaceId}
      entries={entries}
      onClose={onClose}
    />
  );
}

/**
 * Right-click menu for the workspace section's blank area: create a group
 * without a trip to Settings → 工作区. Selecting the entry opens the
 * sidebar's inline name composer (owned by the sidebar component).
 */
export function WorkspaceBlankContextMenu({
  menu,
  onClose,
  onCreateGroup,
}: {
  menu: BlankMenuState;
  onClose: () => void;
  onCreateGroup?: () => void;
}) {
  const { t } = useTranslation();

  const entries: ContextMenuEntry[] = [];
  if (onCreateGroup) {
    entries.push({
      id: "create-group",
      label: t("chat.newGroup"),
      icon: <FolderPlus className="size-4" aria-hidden />,
      onSelect: onCreateGroup,
    });
  }

  return (
    <ContextMenu
      x={menu.x}
      y={menu.y}
      ariaLabel={t("chat.workspaces")}
      entries={entries}
      onClose={onClose}
    />
  );
}
