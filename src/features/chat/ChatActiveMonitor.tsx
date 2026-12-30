import { useId, useMemo, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { useShallow } from "zustand/react/shallow";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { engineDisplayName } from "@/components/application/ai-chat/session-engine-filter";
import { SidebarDisclosure } from "@/components/application/ai-chat/sidebar-disclosure";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { cx } from "@/utils/cx";
import { deriveActiveMonitorItems, selectActiveMonitorStatuses, type ActiveMonitorItem } from "./active-monitor";
import { useChatStore } from "./store";

const statusLabel = {
  permission: "chat.activeMonitorPermission",
  question: "chat.activeMonitorQuestion",
  plan: "chat.activeMonitorPlan",
  running: "chat.activeMonitorRunning",
} as const;

function handleListKeyDown(event: KeyboardEvent<HTMLUListElement>) {
  if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
  if (!(event.target instanceof HTMLButtonElement)) return;
  const row = event.target.closest("li");
  let next: Element | null | undefined;
  switch (event.key) {
    case "ArrowUp": next = row?.previousElementSibling; break;
    case "ArrowDown": next = row?.nextElementSibling; break;
    case "Home": next = event.currentTarget.firstElementChild; break;
    case "End": next = event.currentTarget.lastElementChild; break;
    default: return;
  }
  event.preventDefault();
  next?.querySelector("button")?.focus();
}

function ActiveMonitorRow({
  item,
  selected,
  onThreadSelect,
}: {
  item: ActiveMonitorItem;
  selected: boolean;
  onThreadSelect: (id: string) => void;
}) {
  const { t } = useTranslation();
  const title = item.title || t("chat.newChat");
  const pending = item.status !== "running";
  const status = t(item.retrying ? "chat.activeMonitorRetrying" : statusLabel[item.status]);
  const description = [engineDisplayName(item.engine), status, item.workspacePath].filter(Boolean).join(" · ");

  return (
    <li>
      <button
        type="button"
        aria-current={selected ? "page" : undefined}
        aria-label={title}
        aria-description={description}
        title={`${title}\n${description}`}
        onClick={() => onThreadSelect(item.key)}
        className={cx(
          "flex w-full cursor-pointer items-start gap-2 rounded-lg py-1.5 pr-2 pl-[9px] text-left text-body-2-regular outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring motion-reduce:transition-none",
          selected
            ? "bg-background-secondary-hover text-text-primary"
            : "text-text-primary/75 hover:bg-background-secondary-hover hover:text-text-primary",
        )}
      >
        <span aria-hidden className="flex h-[1lh] shrink-0 items-center">
          <span className={cx("sidebar-thread-status sidebar-thread-status-monitor", pending && "sidebar-thread-status-awaiting")} />
        </span>
        {/* Share one grid cell so the measured reveal includes wrapped title
            lines. The compact label takes over as soon as closing starts. */}
        <span className="grid min-w-0 flex-1 grid-cols-1">
          {!selected && (
            <span className="col-start-1 row-start-1 flex flex-wrap content-start items-baseline gap-x-2 gap-y-0.5">
              <span className="min-w-0 flex-[1_1_2em] truncate">{title}</span>
              {pending && (
                <span className="ml-auto text-caption-2-medium wrap-anywhere text-status-yellow-text">{status}</span>
              )}
            </span>
          )}
          <SidebarDisclosure as="span" expanded={selected} className="col-start-1 row-start-1 min-h-[1lh]">
            <span className={cx("block", !selected && "invisible")}>
              <span className="block text-body-2-medium wrap-anywhere">{title}</span>
              <span className="flex flex-wrap items-center gap-x-[5px] gap-y-0.5 pt-1 pb-0.5 text-caption-2-regular text-text-primary/60">
                <span className={cx("flex min-w-0 items-center gap-[5px] wrap-anywhere", pending && "text-caption-2-medium text-status-yellow-text")}>
                  <EngineIcon engine={item.engine} size={12} className="text-foreground-icon-secondary" />
                  {status}
                </span>
                {item.workspaceName && <span className="flex-[1_1_3em] truncate">· {item.workspaceName}</span>}
              </span>
            </span>
          </SidebarDisclosure>
        </span>
      </button>
    </li>
  );
}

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
  const pendingCount = items.filter((item) => item.status !== "running").length;

  return (
    <section aria-labelledby={headerId} className="border-b border-separator-border pb-2">
      <button
        id={headerId}
        type="button"
        aria-expanded={expanded}
        aria-controls={listId}
        onClick={() => setExpanded(!expanded)}
        className="mb-0.5 flex min-h-[29px] w-full cursor-pointer items-center gap-1.5 rounded-lg px-2 py-[5px] text-left text-caption-1-medium text-text-primary/60 tabular-nums outline-none transition-colors duration-150 hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring motion-reduce:transition-none"
      >
        <span className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-1.5 gap-y-0.5">
          <span>
            <span className="text-caption-1-semibold text-text-primary/80">{t("chat.activeMonitorTitle")}</span> {items.length}
          </span>
          {pendingCount > 0 && (
            <span className="ml-auto text-caption-2-medium text-status-yellow-text">
              {" "}{t("chat.activeMonitorPendingCount", { count: pendingCount })}
            </span>
          )}
        </span>
        <ChevronRight
          className={cx(
            "size-3.5 shrink-0 text-foreground-icon-secondary transition-transform duration-150 motion-reduce:transition-none",
            expanded && "rotate-90",
          )}
          aria-hidden
        />
      </button>
      <div id={listId}>
        <SidebarDisclosure expanded={expanded}>
          <ul className="flex flex-col gap-0.5" onKeyDown={handleListKeyDown}>
            {items.map((item) => (
              <ActiveMonitorRow key={item.key} item={item} selected={item.key === activeThreadId} onThreadSelect={onThreadSelect} />
            ))}
          </ul>
        </SidebarDisclosure>
      </div>
    </section>
  );
}
