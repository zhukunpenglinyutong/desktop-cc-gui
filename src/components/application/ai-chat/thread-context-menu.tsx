import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import Archive from "lucide-react/dist/esm/icons/archive";
import Columns2 from "lucide-react/dist/esm/icons/columns-2";
import Copy from "lucide-react/dist/esm/icons/copy";
import Download from "lucide-react/dist/esm/icons/download";
import FilePenLine from "lucide-react/dist/esm/icons/file-pen-line";
import FileDown from "lucide-react/dist/esm/icons/file-down";
import FolderOpen from "lucide-react/dist/esm/icons/folder-open";
import Link2 from "lucide-react/dist/esm/icons/link-2";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import Pencil from "lucide-react/dist/esm/icons/pencil";
import Rows2 from "lucide-react/dist/esm/icons/rows-2";
import SquareTerminal from "lucide-react/dist/esm/icons/square-terminal";
import Trash2 from "lucide-react/dist/esm/icons/trash-2";
import {
  sessionMenuRegistry,
  useRegistry,
  type SessionMenuItemDef,
  type SessionMenuTarget,
} from "@ccgui/plugin-sdk";
import { ContextMenu, type ContextMenuEntry } from "@/components/context-menu";
import type { ThreadAction } from "@/components/application/ai-chat/sidebar-types";
import { openSessionBeside, sessionFromThreadId } from "@/features/chat/split/store";
import { claudeResumeCommand } from "@/features/chat/claude-resume-command";
import { useChatStore } from "@/features/chat/store";
import { matchesHistorySource, sessionsByKey } from "@/features/chat/store/session-utils";
import type { SessionMeta } from "@/lib/ipc";
import { isCompressedCodexSession } from "@/lib/session-file";
import { isWeb } from "@/lib/platform";

export interface ThreadMenuState {
  x: number;
  y: number;
  threadId: string;
  source?: SessionMeta;
}

type MenuEntry = ContextMenuEntry | "separator";

/** Join non-empty entry groups with a separator between each. */
function joinSections(sections: MenuEntry[][]): MenuEntry[] {
  const entries: MenuEntry[] = [];
  for (const section of sections) {
    if (section.length === 0) continue;
    if (entries.length > 0) entries.push("separator");
    entries.push(...section);
  }
  return entries;
}

// threadId 约定为 "<engine>/<sessionId>"（侧栏行 id），引擎段不含 "/"。
function parseThreadTarget(threadId: string): SessionMenuTarget | null {
  // A workspace-scoped key has no unambiguous target in the plugin API.
  if (threadId.startsWith("[")) return null;
  const slash = threadId.indexOf("/");
  return slash > 0
    ? { engine: threadId.slice(0, slash), sessionId: threadId.slice(slash + 1) }
    : null;
}

/** Host session actions in one group; destructive deletion stays separate. */
function buildHostSections({
  threadId,
  isDraft,
  compressed,
  t,
  onThreadAction,
  onCopyId,
}: {
  threadId: string;
  isDraft: boolean;
  compressed: boolean;
  t: TFunction;
  onThreadAction?: (id: string, action: ThreadAction) => void;
  onCopyId?: (id: string) => void;
}): MenuEntry[][] {
  const actions: MenuEntry[] = [];
  if (onThreadAction && !isDraft) {
    actions.push({
      id: "rename",
      label: t("chat.renameSession"),
      icon: <Pencil className="size-4" aria-hidden />,
      onSelect: () => onThreadAction(threadId, "rename"),
    });
  }
  if (onCopyId && !isDraft) {
    actions.push({
      id: "copy-id",
      label: t("chat.copySessionId"),
      icon: <Copy className="size-4" aria-hidden />,
      onSelect: () => onCopyId(threadId),
    });
  }
  if (onThreadAction && !isDraft) {
    const target = parseThreadTarget(threadId);
    if (target && claudeResumeCommand(target.engine, target.sessionId)) {
      actions.push({
        id: "copy-claude-resume",
        label: t("chat.copyClaudeResume"),
        icon: <SquareTerminal className="size-4" aria-hidden />,
        // Claude resumes by ID from any directory but keeps working in the current one.
        title: t("chat.copyClaudeResumeHint"),
        onSelect: () => onThreadAction(threadId, "copyClaudeResume"),
      });
    }
    actions.push({
      id: "copy-path",
      label: t("chat.copySessionPath"),
      icon: <Link2 className="size-4" aria-hidden />,
      onSelect: () => onThreadAction(threadId, "copyPath"),
    });
    // Web access would open the file manager on the host, out of the remote user's sight.
    if (!isWeb) {
      actions.push({
        id: "reveal",
        label: t("chat.revealSessionFile"),
        icon: <FolderOpen className="size-4" aria-hidden />,
        onSelect: () => onThreadAction(threadId, "reveal"),
      });
      actions.push({
        id: "quick-export-markdown",
        label: t("chat.quickExportMarkdown"),
        icon: <FileDown className="size-4" aria-hidden />,
        onSelect: () => onThreadAction(threadId, "quickExportMarkdown"),
      });
    }
    if (target && target.engine !== "agy") {
      actions.push({
        id: "edit-session",
        disabled: compressed,
        title: compressed ? t("chat.sessionEditCompressed") : undefined,
        label: t("chat.editSession"),
        icon: <FilePenLine className="size-4" aria-hidden />,
        onSelect: () => onThreadAction(threadId, "edit"),
      });
    }
    actions.push({
      id: "export-markdown",
      label: t("chat.exportSessionMarkdown"),
      icon: <Download className="size-4" aria-hidden />,
      onSelect: () => onThreadAction(threadId, "exportMarkdown"),
    });
    actions.push({
      id: "refresh-rendering",
      label: t("chat.refreshSessionRendering"),
      icon: <RefreshCw className="size-4" aria-hidden />,
      onSelect: () => onThreadAction(threadId, "refresh"),
    });
    actions.push({
      id: "archive",
      label: t("chat.archiveSession"),
      icon: <Archive className="size-4" aria-hidden />,
      onSelect: () => onThreadAction(threadId, "archive"),
    });
  }
  const danger: MenuEntry[] = onThreadAction
    ? [
        {
          id: "delete",
          label: t("chat.deleteSession"),
          icon: <Trash2 className="size-4" aria-hidden />,
          danger: true,
          onSelect: () => onThreadAction(threadId, "delete"),
        },
      ]
    : [];
  return [actions, danger];
}

/** 插件追加行（ctx.ui.registerSessionMenuItem）：label 是 thunk，
 *  语言切换即时重命名；run 收到菜单所在的会话。 */
function buildPluginEntries(
  defs: readonly SessionMenuItemDef[],
  target: SessionMenuTarget | null,
): MenuEntry[] {
  if (!target) return [];
  return defs.map((def) => {
    const Icon = def.icon;
    return {
      id: def.id,
      label: def.label(),
      icon: Icon ? <Icon className="size-4" aria-hidden /> : null,
      danger: def.danger,
      onSelect: () => def.run(target),
    };
  });
}

/** 会话行的分屏入口：等价于把这个会话拖到聚焦格的左/右侧或上/下侧。 */
function buildSplitEntries(threadId: string, t: TFunction): MenuEntry[] {
  const session = sessionFromThreadId(threadId);
  if (!session) return [];
  return [
    {
      id: "split-right",
      label: t("chat.splitRight"),
      icon: <Columns2 className="size-4" aria-hidden />,
      onSelect: () => openSessionBeside(session, "right"),
    },
    {
      id: "split-down",
      label: t("chat.splitDown"),
      icon: <Rows2 className="size-4" aria-hidden />,
      onSelect: () => openSessionBeside(session, "bottom"),
    },
  ];
}

/**
 * Right-click menu for sidebar session rows. Chrome (portal anchoring,
 * viewport clamping, Escape/outside dismissal) comes from the shared
 * ContextMenu; this component only owns the session action entries.
 * Rename/delete reuse the hover-icon funnel (the page's prompt/confirm
 * dialogs); copy writes the session id to the clipboard.
 */
export function ThreadContextMenu({
  menu,
  onClose,
  onThreadAction,
  onCopyId,
}: {
  menu: ThreadMenuState;
  onClose: () => void;
  onThreadAction?: (id: string, action: ThreadAction) => void;
  onCopyId?: (id: string) => void;
}) {
  const { t } = useTranslation();
  const pluginDefs = useRegistry(sessionMenuRegistry);
  const isDraft = menu.threadId.startsWith("new:");

  const row = useChatStore((state) => sessionsByKey(state.sessions).get(menu.threadId));
  const compressed = !!row && isCompressedCodexSession(row);
  const hostSections = buildHostSections({
    compressed,
    threadId: menu.threadId,
    isDraft,
    t,
    onThreadAction,
    onCopyId,
  });
  const pluginSection =
    pluginDefs.length > 0 && !isDraft
      ? buildPluginEntries(pluginDefs, parseThreadTarget(menu.threadId))
      : [];
  const entries = joinSections([
    buildSplitEntries(menu.threadId, t),
    ...hostSections,
    pluginSection,
  ]).map((entry) => {
    if (entry === "separator" || !menu.source) return entry;
    return { ...entry, onSelect: () => {
      const current = sessionsByKey(useChatStore.getState().sessions).get(menu.threadId);
      if (!current || !matchesHistorySource(current, menu.source)) {
        useChatStore.setState({ actionError: t("chat.exportMarkdown.sourceError") });
        return;
      }
      entry.onSelect();
    } };
  });

  return (
    <ContextMenu
      x={menu.x}
      y={menu.y}
      ariaLabel={menu.threadId}
      entries={entries}
      onClose={onClose}
    />
  );
}
