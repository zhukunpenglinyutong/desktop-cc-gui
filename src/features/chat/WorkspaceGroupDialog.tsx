import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/base/buttons/button";
import { Checkbox } from "@/components/base/checkbox/checkbox";
import { ConfirmDialog, ModalShell, PromptDialog } from "@/components/dialogs";
import { useChatStore } from "./store";
import { reportWorkspaceError } from "./use-new-chat-actions";

export type GroupDialog = {
  kind: "workspaceGroup";
  groupId: string;
  action: "rename" | "delete" | "move";
};

export function WorkspaceGroupDialog({ dialog, onClose }: { dialog: GroupDialog; onClose: () => void }) {
  const { t } = useTranslation();
  const groups = useChatStore(s => s.workspaceGroups);
  const group = groups.find(g => g.id === dialog.groupId);
  const [hint, setHint] = useState("");
  if (!group) return null;
  if (dialog.action === "delete") {
    return (
      <ConfirmDialog
        danger
        initialFocus="none"
        message={t("settings.deleteGroupConfirm", { name: group.name })}
        confirmLabel={t("chat.deleteGroup")}
        onCancel={onClose}
        onConfirm={() => {
          onClose();
          void useChatStore.getState().deleteWorkspaceGroup(group.id).catch(reportWorkspaceError);
        }}
      />
    );
  }
  if (dialog.action === "rename") {
    return (
      <PromptDialog
        title={t("settings.renameGroup")}
        initial={group.name}
        hint={hint}
        onCancel={onClose}
        onSubmit={name => {
          if (groups.some(g => g.id !== group.id && g.name === name)) {
            setHint(t("settings.groupNameDuplicate"));
            return;
          }
          onClose();
          if (name !== group.name) void useChatStore.getState().renameWorkspaceGroup(group.id, name).catch(reportWorkspaceError);
        }}
      />
    );
  }
  return <MoveWorkspaces groupId={group.id} name={group.name} onClose={onClose} />;
}

function MoveWorkspaces({ groupId, name, onClose }: { groupId: string; name: string; onClose: () => void }) {
  const { t } = useTranslation();
  const workspaces = useChatStore(s => s.workspaces);
  const aliases = useChatStore(s => s.workspaceAliases);
  const archived = useChatStore(s => s.archivedWorkspaces);
  const [selected, setSelected] = useState<string[]>([]);
  const candidates = workspaces.filter(w => !w.parentId && w.kind !== "worktree" &&
    w.groupId !== groupId && !archived.includes(w.id));
  const targets = candidates.filter(w => selected.includes(w.id));
  return (
    <ModalShell label={t("chat.moveIntoGroup")} onClose={onClose} className="w-96 max-w-[95vw]">
      <h2 className="text-body-medium text-text-primary">{t("chat.moveIntoGroup")}</h2>
      <p className="my-3 text-body-2-regular break-all text-text-secondary">{t("chat.moveIntoGroupHint", { name })}</p>
      <div className="flex max-h-[45dvh] flex-col gap-3 overflow-auto p-1">
        {candidates.map(w => (
          <Checkbox key={w.id} isSelected={selected.includes(w.id)} hint={<span className="break-all">{w.path}</span>}
            onChange={checked => setSelected(ids => checked ? [...ids, w.id] : ids.filter(id => id !== w.id))}>
            <span className="break-all">{aliases[w.id]?.trim() || w.name}</span>
          </Checkbox>
        ))}
        {!candidates.length && <p className="text-body-2-regular text-text-tertiary">{t("chat.noWorkspaceMatch")}</p>}
      </div>
      <div className="mt-4 flex justify-end gap-2">
        <Button variant="secondary" size="small" onClick={onClose}>{t("common.cancel")}</Button>
        <Button variant="primary" size="small" disabled={!targets.length} onClick={() => {
          onClose();
          const { assignWorkspaceGroup } = useChatStore.getState();
          void Promise.all(targets.map(w => assignWorkspaceGroup(w.id, groupId))).catch(reportWorkspaceError);
        }}>{t("chat.moveGroupSubmit")}</Button>
      </div>
    </ModalShell>
  );
}
