import { useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { SidebarDisclosure } from "@/components/application/ai-chat/repo-tree";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { cx } from "@/utils/cx";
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
  const [expanded, setExpanded] = useState(true);
  const headerId = useId();
  const listId = useId();
  const statuses = useChatStore(useShallow(selectActiveMonitorStatuses));
  const metadata = useChatStore(useShallow((s) => ({
    sessions: s.sessions,
    openTabs: s.openTabs,
    pendingPlanReviewsByKey: s.pendingPlanReviewsByKey,
    retryingByKey: s.retryingByKey,
  })));
  const items = useMemo(
    () => deriveActiveMonitorItems(metadata, statuses, t("chat.untitledSession")),
    [metadata, statuses, t],
  );
  if (items.length === 0) return null;

  return (
    <section aria-labelledby={headerId} className="border-b border-separator-border/45 pb-1.5">
      <button
        id={headerId}
        type="button"
        aria-expanded={expanded}
        aria-controls={listId}
        onClick={() => setExpanded(!expanded)}
        className="flex w-full cursor-pointer items-center gap-1 rounded-md px-1.5 py-1 text-left text-caption-2-medium text-text-tertiary tabular-nums outline-none transition-colors duration-150 hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring"
      >
        <ChevronRight
          className={cx(
            "size-3 shrink-0 text-foreground-icon-secondary transition-transform duration-150 motion-reduce:transition-none",
            expanded && "rotate-90",
          )}
          aria-hidden
        />
        {t("chat.activeMonitorTitle", { count: items.length })}
      </button>
      <div id={listId}>
        <SidebarDisclosure expanded={expanded}>
          <ul className="flex flex-col gap-0.5">
            {items.map((item) => {
              const title = item.title || t("chat.newChat");
              const selected = item.key === activeThreadId;
              return (
                <li key={item.key}>
                  <button
                    type="button"
                    aria-current={selected ? "page" : undefined}
                    onClick={() => onThreadSelect(item.key)}
                    className={cx(
                      "flex w-full cursor-pointer items-center gap-2 rounded-md px-2 py-1 text-left outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring",
                      selected ? "bg-background-secondary-hover" : "hover:bg-background-secondary-hover",
                    )}
                  >
                    <EngineIcon engine={item.engine} size={12} className="size-3 text-foreground-icon-secondary" />
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span
                        className={cx(
                          "truncate",
                          selected ? "text-caption-1-medium text-text-primary" : "text-caption-1-regular text-text-primary/90",
                        )}
                        title={title}
                      >
                        {title}
                      </span>
                      <span className="flex min-w-0 items-center gap-1.5 text-caption-2-regular text-text-tertiary">
                        <span aria-hidden className="inline-flex size-2.5 shrink-0 items-center justify-center">
                          <span
                            className={cx(
                              "sidebar-thread-status",
                              item.status === "running" ? "sidebar-thread-status-processing" : "sidebar-thread-status-awaiting",
                              item.retrying && "sidebar-thread-status-retrying",
                            )}
                          />
                        </span>
                        <span className="shrink-0 whitespace-nowrap">{t(statusLabel[item.status])}</span>
                        {item.workspaceName && (
                          <span className="truncate" title={item.workspacePath}>· {item.workspaceName}</span>
                        )}
                      </span>
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>
        </SidebarDisclosure>
      </div>
    </section>
  );
}
