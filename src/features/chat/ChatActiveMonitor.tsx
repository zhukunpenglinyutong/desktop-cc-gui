import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import { cx } from "@/utils/cx";
import { SidebarMonitorSection } from "./SidebarMonitorSection";
import { deriveActiveMonitorItems, selectActiveMonitorStatuses } from "./active-monitor";
import { useChatStore } from "./store";

const statusLabel = {
  permission: "chat.activeMonitorPermission",
  question: "chat.activeMonitorQuestion",
  plan: "chat.activeMonitorPlan",
  running: "chat.activeMonitorRunning",
} as const;

export function ChatActiveMonitor({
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
    openTabs: s.openTabs,
    pendingPlanReviewsByKey: s.pendingPlanReviewsByKey,
    retryingByKey: s.retryingByKey,
  })));
  const rows = useMemo(() => {
    const items = deriveActiveMonitorItems(metadata, statuses, t("chat.untitledSession"));
    return items.map((item) => ({
      ...item,
      title: item.title || t("chat.newChat"),
      dotClassName: cx(
        item.status === "running" ? "sidebar-thread-status-processing" : "sidebar-thread-status-awaiting",
        item.retrying && "sidebar-thread-status-retrying",
      ),
      statusLabel: t(statusLabel[item.status]),
    }));
  }, [metadata, statuses, t]);

  return (
    <SidebarMonitorSection
      title={t("chat.activeMonitorTitle", { count: rows.length })}
      rows={rows}
      activeThreadId={activeThreadId}
      onThreadSelect={onThreadSelect}
    />
  );
}
