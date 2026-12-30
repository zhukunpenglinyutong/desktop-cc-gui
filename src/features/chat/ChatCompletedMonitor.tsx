import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import { cx } from "@/utils/cx";
import { SidebarMonitorSection } from "./SidebarMonitorSection";
import { deriveCompletedMonitorItems, selectActiveMonitorStatuses, type StatusByKey } from "./active-monitor";
import { useChatStore } from "./store";

const EMPTY_STATUSES: StatusByKey = {};

export function ChatCompletedMonitor({
  activeThreadId,
  onThreadSelect,
  statuses: sharedStatuses,
}: {
  activeThreadId?: string;
  onThreadSelect: (id: string, workspacePath?: string) => void;
  statuses?: StatusByKey;
}) {
  const { t } = useTranslation();
  const ownStatuses = useChatStore(
    useShallow((s) => (sharedStatuses ? EMPTY_STATUSES : selectActiveMonitorStatuses(s))),
  );
  const statuses = sharedStatuses ?? ownStatuses;
  const metadata = useChatStore(useShallow((s) => ({
    sessions: s.sessions,
    openTabs: s.openTabs,
    bySession: s.bySession,
    unseen: s.unseen,
    unseenErrors: s.unseenErrors,
    workspaces: s.workspaces,
    archivedWorkspaces: s.archivedWorkspaces,
    initialized: s.initialized,
  })));
  const rows = useMemo(() => {
    const items = deriveCompletedMonitorItems(metadata, statuses, t("chat.untitledSession"));
    if (items.length === 0) return [];
    const unseenLabel = t("chat.sessionUnseen");
    const failedLabel = t("chat.sessionFailed");
    return items.map((item) => ({
      ...item,
      dotClassName: cx(
        item.failed ? "sidebar-thread-status-error" : "sidebar-thread-status-unseen",
      ),
      statusLabel: item.failed ? failedLabel : unseenLabel,
    }));
  }, [metadata, statuses, t]);

  return (
    <SidebarMonitorSection
      title={t("chat.completedMonitorTitle", { count: rows.length })}
      rows={rows}
      activeThreadId={activeThreadId}
      onThreadSelect={onThreadSelect}
    />
  );
}
