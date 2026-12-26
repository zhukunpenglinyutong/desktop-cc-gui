import { WorkspaceEngineDialog } from "./WorkspaceEngineDialog";
import { ExportSessionDialog } from "./ExportSessionDialog";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import { Button } from "@/components/base/buttons/button";
import { ConfirmDialog, ConfirmPopover, ModalShell, PromptDialog } from "@/components/dialogs";
import { fileName, useFilesStore } from "@/features/files/store";
import { WorktreeCreateDialog } from "@/features/worktree/WorktreeCreateDialog";
import { DeleteWorktreeDialog } from "@/features/worktree/DeleteWorktreeDialog";
import { useTerminalStore } from "@/features/terminal/store";
import { worktreeMetaOf, type SessionMeta } from "@/lib/ipc";
import { useChatStore } from "./store";

/** Modal dialogs owned by the chat page. */
export type ChatPageDialog =
  | { kind: "rename"; session: SessionMeta }
  | { kind: "exportMarkdown"; session: SessionMeta }
  // anchor: pointer position of the delete click — the confirmation opens
  // next to the cursor (ConfirmPopover) instead of screen center; absent
  // (keyboard/no recent pointer) falls back to the centered ConfirmDialog.
  | { kind: "delete"; session: SessionMeta; anchor?: { x: number; y: number } }
  | { kind: "removeWorkspace"; workspaceId: string }
  | { kind: "workspaceAlias"; workspaceId: string }
  /** 新建 worktree（目标是该 id 对应的父仓库工作区）。 */
  | { kind: "createWorktree"; workspaceId: string }
  /** 删除 worktree 子工作区的分级确认。 */
  | { kind: "deleteWorktree"; workspaceId: string }
  /** 归档带 worktree 子项的父工作区时的级联确认。 */
  | { kind: "archiveWorkspace"; workspaceId: string }
  | { kind: "closeFile"; path: string };

function RenameSessionDialog({ session, onClose }: { session: SessionMeta; onClose: () => void }) {
  const { t } = useTranslation();
  const renameSession = useChatStore((s) => s.renameSession);
  // The local rename IPC only takes a thread ID, which may also exist on
  // the host. A remote thread must never reach it.
  if (session.engine === "codex" && session.remote) {
    return (
      <ModalShell label={t("chat.renameSession")} onClose={onClose}>
        <p className="text-body-medium text-text-primary">{t("chat.renameRemoteCodexSession")}</p>
        <div className="mt-4 flex justify-end">
          <Button autoFocus variant="primary" size="small" onClick={onClose}>{t("common.close")}</Button>
        </div>
      </ModalShell>
    );
  }
  const localClaude = session.engine === "claude" && !session.remote;
  // Codex requires a name. Only a local override can be cleared.
  const canClearOverride = session.engine === "codex" && Boolean(session.customTitle?.trim());
  let hint: string | undefined;
  if (localClaude) hint = t("chat.renameClaudeSessionHint");
  else if (session.engine === "codex") {
    hint = t(canClearOverride ? "chat.renameCodexSessionOverrideHint" : "chat.renameCodexSessionHint");
  }
  return (
    <PromptDialog
      title={t("chat.renameSession")}
      initial={session.customTitle || session.title}
      allowEmpty={localClaude || canClearOverride}
      hint={hint}
      onSubmit={(title) => {
        onClose();
        void renameSession(session.engine, session.sessionId, title);
      }}
      onCancel={onClose}
    />
  );
}

/** Session rename/delete, dirty-file close, and workspace removal
 * confirmations, rendered above the chat page. */
export function ChatPageDialogs({
  onSavingChange,
  dialog,
  onClose,
}: {
  dialog: ChatPageDialog | null;
  onSavingChange?: (saving: boolean) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const { removeWorkspace, setWorkspaceAlias, setWorkspaceArchived } = useChatStore(
    useShallow((s) => ({
      removeWorkspace: s.removeWorkspace,
      setWorkspaceAlias: s.setWorkspaceAlias,
      setWorkspaceArchived: s.setWorkspaceArchived,
    })),
  );
  const unavailable = useChatStore((s) => s.unavailableNewChat);
  const dismissUnavailable = useChatStore((s) => s.dismissUnavailableNewChat);
  const workspaces = useChatStore((s) => s.workspaces);
  const workspaceAliases = useChatStore((s) => s.workspaceAliases);
  const closeFile = useFilesStore((s) => s.closeFile);
  const dirtyFileName = useFilesStore((s) => dialog?.kind === "closeFile" ? s.fileStates[dialog.path]?.name ?? fileName(dialog.path) : "");
  const removeTerminalWorkspace = useTerminalStore((s) => s.removeWorkspace);

  return (
    <>
      {unavailable && <WorkspaceEngineDialog key={unavailable.workspacePath} unavailable={unavailable} onClose={dismissUnavailable} />}
      {dialog?.kind === "rename" && (
        <RenameSessionDialog session={dialog.session} onClose={onClose} />
      )}
      {dialog?.kind === "delete" && (
        <DeleteSessionConfirm dialog={dialog} onClose={onClose} />
      )}
      {dialog?.kind === "exportMarkdown" && (
        <ExportSessionDialog onSavingChange={onSavingChange} session={dialog.session} onClose={onClose} />
      )}
      {dialog?.kind === "closeFile" && (
        <ConfirmDialog
          danger
          message={t("files.confirmCloseDirty", { name: dirtyFileName })}
          onConfirm={() => {
            closeFile(dialog.path);
            onClose();
          }}
          onCancel={onClose}
        />
      )}
      {dialog?.kind === "workspaceAlias" && (
        <PromptDialog
          allowEmpty
          title={t("chat.workspaceAliasTitle")}
          hint={t("chat.workspaceAliasHint")}
          placeholder={t("chat.workspaceAliasPlaceholder")}
          initial={workspaceAliases[dialog.workspaceId] ?? ""}
          onSubmit={(alias) => {
            onClose();
            void setWorkspaceAlias(dialog.workspaceId, alias);
          }}
          onCancel={onClose}
        />
      )}
      {dialog?.kind === "createWorktree" &&
        (() => {
          const parent = workspaces.find((w) => w.id === dialog.workspaceId);
          return parent ? (
            <WorktreeCreateDialog parent={parent} onClose={onClose} />
          ) : null;
        })()}
      {dialog?.kind === "deleteWorktree" &&
        (() => {
          const workspace = workspaces.find((w) => w.id === dialog.workspaceId);
          return workspace ? (
            <DeleteWorktreeDialog workspace={workspace} onClose={onClose} />
          ) : null;
        })()}
      {dialog?.kind === "removeWorkspace" &&
        (() => {
          const parent = workspaces.find((w) => w.id === dialog.workspaceId);
          const children = workspaces.filter((w) => w.parentId === dialog.workspaceId);
          const removeOne = async (id: string) => {
            const target = workspaces.find((w) => w.id === id);
            if (target) removeTerminalWorkspace(target.path);
            await removeWorkspace(id);
          };
          // 级联提示（确认决策）：父行带 worktree 子项时列出受影响分支，
          // 确认后先移除子项登记再移除父行；磁盘目录不动。
          if (parent && children.length > 0) {
            return (
              <ConfirmDialog
                danger
                confirmLabel={t("worktree.cascadeConfirm")}
                message={t("worktree.cascadeMessage", {
                  name: parent.name,
                  count: children.length,
                })}
                onConfirm={() => {
                  onClose();
                  void (async () => {
                    // 顺序执行（非并行）：每次 removeWorkspace 都会整体刷新工作区
                    // 列表，并行的刷新可能乱序返回，把已注销的兄弟行又写回 state。
                    await children.reduce(
                      (chain, child) => chain.then(() => removeOne(child.id)),
                      Promise.resolve(),
                    );
                    await removeOne(parent.id);
                  })();
                }}
                onCancel={onClose}
              >
                <ul className="mt-2 flex flex-col gap-0.5 text-caption-1-regular text-text-secondary">
                  {children.map((child) => (
                    <li key={child.id}>{worktreeMetaOf(child)?.branch ?? child.name}</li>
                  ))}
                </ul>
              </ConfirmDialog>
            );
          }
          return (
            <ConfirmDialog
              message={t("chat.confirmRemoveWorkspace")}
              onConfirm={() => {
                onClose();
                void removeOne(dialog.workspaceId);
              }}
              onCancel={onClose}
            />
          );
        })()}
      {dialog?.kind === "archiveWorkspace" &&
        (() => {
          const parent = workspaces.find((w) => w.id === dialog.workspaceId);
          const children = workspaces.filter((w) => w.parentId === dialog.workspaceId);
          if (!parent || children.length === 0) return null;
          return (
            <ConfirmDialog
              confirmLabel={t("worktree.cascadeArchiveConfirm")}
              message={t("worktree.cascadeArchiveMessage", {
                name: parent.name,
                count: children.length,
              })}
              onConfirm={() => {
                onClose();
                void setWorkspaceArchived([parent.id, ...children.map((child) => child.id)], true);
              }}
              onCancel={onClose}
            />
          );
        })()}
    </>
  );
}
/** Session delete confirmation: pointer-anchored popover when the delete
 *  came from a pointer click (the cursor is already there), centered modal
 *  as the keyboard/no-anchor fallback. */
function DeleteSessionConfirm({
  dialog,
  onClose,
}: {
  dialog: Extract<ChatPageDialog, { kind: "delete" }>;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const deleteSession = useChatStore((s) => s.deleteSession);
  const props = {
    danger: true,
    message: t(dialog.session.engine === "claude" && !dialog.session.remote ? "chat.confirmDeleteClaudeSession" : "chat.confirmDeleteSession"),
    onConfirm: () => {
      onClose();
      void deleteSession(dialog.session.engine, dialog.session.sessionId);
    },
    onCancel: onClose,
  };
  return dialog.anchor ? (
    <ConfirmPopover anchor={dialog.anchor} {...props} />
  ) : (
    <ConfirmDialog {...props} />
  );
}
