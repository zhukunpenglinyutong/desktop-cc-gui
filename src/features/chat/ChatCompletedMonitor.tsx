import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import { cx } from "@/utils/cx";
import { SidebarMonitorSection } from "./SidebarMonitorSection";
import { deriveCompletedMonitorItems, selectActiveMonitorStatuses } from "./active-monitor";
import { useChatStore } from "./store";

export function ChatCompletedMonitor({
  activeThreadId,
  onThreadSelect,
}: {
  activeThreadId?: string;
  onThreadSelect: (id: string) => void;
}) {
  const { t } = useTranslation();
  const statuses = useChatStore(useShallow(selectActiveMonitorStatuses));
  const metadata = useChatStore(useShallow((s) => ({
    sessions: s.sessions,
    unseen: s.unseen,
    workspaces: s.workspaces,
    archivedWorkspaces: s.archivedWorkspaces,
  })));
  const rows = useMemo(() => {
    const items = deriveCompletedMonitorItems(metadata, statuses, t("chat.untitledSession"));
    const statusLabel = t("chat.sessionUnseen");
    return items.map((item) => ({
      ...item,
      dotClassName: cx("sidebar-thread-status-unseen"),
      statusLabel,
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
