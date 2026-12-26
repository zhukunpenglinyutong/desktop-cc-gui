import { useId, useLayoutEffect, useRef, useState } from "react";
import ChevronRight from "lucide-react/dist/esm/icons/chevron-right";
import { SidebarDisclosure } from "@/components/application/ai-chat/repo-tree";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { cx } from "@/utils/cx";

export interface SidebarMonitorRow {
  key: string;
  engine: string;
  title: string;
  workspacePath: string;
  workspaceName: string;
  dotClassName: string;
  statusLabel: string;
}

export function SidebarMonitorSection({
  title,
  rows,
  activeThreadId,
  onThreadSelect,
}: {
  title: string;
  rows: SidebarMonitorRow[];
  activeThreadId?: string;
  onThreadSelect: (id: string, workspacePath?: string) => void;
}) {
  const [expanded, setExpanded] = useState(true);
  const headerId = useId();
  const listId = useId();
  const rowRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const pendingFocusRef = useRef<{ key: string; index: number; aside: HTMLElement | null } | null>(null);

  useLayoutEffect(() => {
    const pending = pendingFocusRef.current;
    if (!pending) return;
    if (rows.some((row) => row.key === pending.key)) {
      pendingFocusRef.current = null;
      return;
    }
    pendingFocusRef.current = null;
    if (document.activeElement && document.activeElement !== document.body) return;
    if (rows.length > 0) {
      rowRefs.current[Math.min(pending.index, rows.length - 1)]?.focus();
      return;
    }
    const fallback = pending.aside?.querySelector<HTMLElement>(
      'button[aria-current="page"], [role="tab"][aria-selected="true"], button:not([disabled])',
    );
    fallback?.focus();
  }, [rows]);

  if (rows.length === 0) return null;

  return (
    <section aria-labelledby={headerId} className="border-b border-separator-border pb-2">
      <button
        id={headerId}
        type="button"
        aria-expanded={expanded}
        aria-controls={listId}
        onClick={() => setExpanded(!expanded)}
        className="flex w-full cursor-pointer items-center gap-1 rounded-2lg px-1 py-[5px] text-left text-caption-1-medium text-text-tertiary tabular-nums outline-none transition-colors duration-150 hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring"
      >
        <ChevronRight
          className={cx(
            "size-3.5 shrink-0 text-foreground-icon-secondary transition-transform duration-150 motion-reduce:transition-none",
            expanded && "rotate-90",
          )}
          aria-hidden
        />
        {title}
      </button>
      <div id={listId}>
        <SidebarDisclosure expanded={expanded}>
          <ul className="flex flex-col gap-0.5">
            {rows.map((row, index) => {
              const selected = row.key === activeThreadId;
              return (
                <li key={row.key}>
                  <button
                    ref={(node) => {
                      rowRefs.current[index] = node;
                    }}
                    type="button"
                    aria-current={selected ? "page" : undefined}
                    onClick={(event) => {
                      if (document.activeElement === event.currentTarget) {
                        pendingFocusRef.current = {
                          key: row.key,
                          index,
                          aside: event.currentTarget.closest("aside"),
                        };
                      }
                      onThreadSelect(row.key, row.workspacePath);
                    }}
                    className={cx(
                      "flex w-full cursor-pointer items-center gap-2 rounded-2lg px-2 py-1.5 text-left outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring",
                      selected ? "bg-background-secondary-hover" : "hover:bg-background-secondary-hover",
                    )}
                  >
                    <EngineIcon engine={row.engine} size={12} className="size-3 text-foreground-icon-secondary" />
                    <span className="flex min-w-0 flex-1 flex-col">
                      <span className="truncate text-body-2-medium text-text-secondary" title={row.title}>{row.title}</span>
                      <span className="flex min-w-0 items-center gap-1.5 text-caption-2-medium text-text-tertiary">
                        <span aria-hidden className="inline-flex size-2.5 shrink-0 items-center justify-center">
                          <span className={cx("sidebar-thread-status", row.dotClassName)} />
                        </span>
                        <span className="shrink-0 whitespace-nowrap">{row.statusLabel}</span>
                        {row.workspaceName && (
                          <span className="truncate" title={row.workspacePath}>· {row.workspaceName}</span>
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
