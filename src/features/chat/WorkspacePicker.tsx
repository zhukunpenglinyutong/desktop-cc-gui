import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import Folder from "lucide-react/dist/esm/icons/folder";
import FolderPlus from "lucide-react/dist/esm/icons/folder-plus";
import Folders from "lucide-react/dist/esm/icons/folders";
import GitBranch from "lucide-react/dist/esm/icons/git-branch";
import Layers from "lucide-react/dist/esm/icons/layers";
import MessageSquarePlus from "lucide-react/dist/esm/icons/message-square-plus";
import MousePointerClick from "lucide-react/dist/esm/icons/mouse-pointer-click";
import Search from "lucide-react/dist/esm/icons/search";
import X from "lucide-react/dist/esm/icons/x";
import { Input } from "@/components/base/input/input";
import { IconButton } from "@/components/base/buttons/icon-button";
import type { AiChatRepo, AiChatRepoSection, WorkspaceGroupHandler } from "@/components/application/ai-chat/sidebar-types";
import { useBrowserOcclusion } from "@/features/browser/occlusion";
import { isWeb } from "@/lib/platform";

interface Props {
  repos: AiChatRepo[];
  sections?: AiChatRepoSection[];
  groupId: string | null;
  createdGroupId?: string;
  onSelect: (id: string) => void;
  onGroupAction: WorkspaceGroupHandler;
  onClose: () => void;
}

const rowClass = "flex w-full min-w-0 cursor-pointer items-center gap-3 px-3.5 py-2.5 text-left transition-colors duration-150 hover:bg-background-primary-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring motion-reduce:transition-none";
const tileClass = "flex size-9 shrink-0 items-center justify-center rounded-2lg bg-pill-tab-blue-selected-background text-button-ghost-foreground";

/** Reuse the sidebar's sections, including visible worktrees, pinned order,
 * aliases and plugin labels. Session filters never hide a destination. */
export function WorkspacePicker({ repos, sections, groupId, createdGroupId, onSelect, onGroupAction, onClose }: Props) {
  const { t } = useTranslation();
  useBrowserOcclusion(true);
  const [query, setQuery] = useState("");
  const created = useRef<HTMLDivElement>(null);
  useEffect(() => {
    created.current?.scrollIntoView?.({ block: "nearest" });
  }, [createdGroupId]);
  const search = query.trim().toLowerCase();
  const source = sections ?? [{ id: null, name: "", repos }];
  const matches = source.flatMap(section => {
    if (groupId !== null && groupId !== section.id) return [];
    const name = section.id === null ? t("settings.ungrouped") : section.name;
    const all = section.repos.flatMap(repo => [repo, ...(repo.worktrees ?? [])]);
    const rows = name.toLowerCase().includes(search) ? all : all.filter(repo =>
      [repo.label, repo.originalLabel, repo.labelSuffix, repo.path].some(s => s?.toLowerCase().includes(search)),
    );
    // A search miss is not an empty group.
    if (!rows.length && (all.length || !section.id || !name.toLowerCase().includes(search))) return [];
    return [{ id: section.id, name, rows }];
  });

  return (
    <section
      aria-label={t("chat.chooseWorkspace")}
      className="flex min-h-0 min-w-0 flex-1 flex-col bg-background-primary-default"
      onKeyDownCapture={e => {
        if (e.key === "Escape" && !e.nativeEvent.isComposing && e.nativeEvent.keyCode !== 229) {
          e.preventDefault();
          e.stopPropagation();
          onClose();
        }
      }}
    >
      <div className="flex shrink-0 items-center gap-2 px-5 py-3 text-body-2-medium text-text-tertiary">
        <MessageSquarePlus className="size-4" aria-hidden />
        {t("chat.newSession")}
        <IconButton className="ml-auto border-transparent shadow-none" size="small" icon={X}
          title={t("common.close")} aria-label={t("common.close")} onClick={onClose} />
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-5 pb-8">
        <div className="mx-auto flex w-full max-w-[530px] flex-col gap-5 pt-2">
          <div>
            <h2 className="text-2xl font-semibold text-text-primary">{t("chat.chooseWorkspace")}</h2>
            <p className="mt-1.5 text-body-regular text-text-secondary">{t("chat.chooseWorkspaceHint")}</p>
          </div>
          <Input autoFocus aria-label={t("chat.searchWorkspace")} leadingIcon={Search} value={query} onChange={setQuery}
            placeholder={t("chat.searchWorkspace")}
            onKeyDown={e => {
              if (e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return;
              // React Aria stops unhandled keys, including the close-tab shortcut.
              if (e.key !== "Enter") return e.continuePropagation();
              const first = matches[0];
              if (!search || !first) return;
              e.preventDefault();
              if (first.rows[0]?.id) onSelect(first.rows[0].id);
              else if (!isWeb && first.id) onGroupAction(first.id, "newSession");
            }} />
          <div className="flex flex-col gap-5">
            {matches.map(({ id, name, rows }) => {
              const GroupIcon = id ? Layers : Folders;
              return (
                <div key={id ?? ""} ref={id === createdGroupId ? created : undefined}>
                  <h3 className="mb-2 flex items-center gap-1.5 text-caption-1-medium break-all text-text-secondary">
                    <GroupIcon className="size-3.5 shrink-0" aria-hidden />{name}
                  </h3>
                  <div className="divide-y divide-border-button-default overflow-hidden rounded-xl border border-border-button-default">
                    {rows.map(repo => {
                      const Icon = repo.worktree ? GitBranch : Folder;
                      return (
                        <button key={repo.id} type="button" title={repo.path} className={rowClass} onClick={() => onSelect(repo.id!)}>
                          <span className={tileClass}><Icon className="size-4.5" aria-hidden /></span>
                          <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                            <span className="truncate text-body-medium text-text-primary">{repo.label} {repo.labelSuffix}</span>
                            <span className="text-caption-1-regular break-all text-text-secondary">{repo.path}</span>
                          </span>
                          <ChevronRight className="size-4 shrink-0 text-foreground-icon-tertiary" aria-hidden />
                        </button>
                      );
                    })}
                    {!rows.length && (isWeb
                      ? <p className="p-3 text-body-2-regular text-text-tertiary">{t("chat.emptyGroup")}</p>
                      : <button type="button" className={rowClass} onClick={() => onGroupAction(id!, "newSession")}>
                          <span className={tileClass}><FolderPlus className="size-4.5" aria-hidden /></span>
                          <span className="flex-1 text-body-regular text-text-secondary">{t("chat.emptyGroup")}</span>
                          <span className="text-body-2-medium text-button-ghost-foreground">{t("chat.addAndStart")}</span>
                          <ChevronRight className="size-4 shrink-0 text-foreground-icon-tertiary" aria-hidden />
                        </button>)}
                  </div>
                </div>
              );
            })}
            {!matches.length && <p role="status" className="py-5 text-center text-body-regular text-text-tertiary">
              {t(search ? "chat.noWorkspaceMatch" : "chat.workspaceUnavailable")}
            </p>}
          </div>
        </div>
      </div>
      {!isWeb && !groupId && !!sections?.length && repos.length > 0 && (
        <p className="hidden shrink-0 items-center justify-center gap-2 px-5 py-3 text-caption-1-regular text-text-tertiary md:flex">
          <MousePointerClick className="size-3.5 shrink-0" aria-hidden />
          {t("chat.workspaceGroupDragHint")}
        </p>
      )}
    </section>
  );
}
