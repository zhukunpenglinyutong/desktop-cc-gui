import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import type { TodoItem } from "@/lib/ipc";
import { cx } from "@/utils/cx";
import type { AgentTaskStep } from "./agent-task-steps";

export function BreathingDot({
  active = true,
  className,
}: {
  active?: boolean;
  className?: string;
}) {
  if (!active) {
    return (
      <span
        aria-hidden="true"
        className={cx("inline-flex size-2.5 shrink-0 items-center justify-center", className)}
      >
        <span className="size-1.5 rounded-full bg-[var(--color-status-unseen)]" />
      </span>
    );
  }

  return (
    <span
      aria-hidden="true"
      className={cx("relative inline-flex size-2.5 shrink-0 items-center justify-center", className)}
    >
      <span className="absolute inline-flex size-full animate-ping rounded-full bg-blue-400 opacity-75 duration-1000" />
      <span className="relative inline-flex size-1.5 rounded-full bg-blue-500 shadow-[0_0_6px_rgba(59,130,246,0.9)]" />
    </span>
  );
}

function BackIcon() {
  return (
    <svg aria-hidden viewBox="0 0 16 16" className="size-3.5" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
      <path d="M9.5 4 6 8l3.5 4" />
    </svg>
  );
}

/** One task's full assignment, overlaid on the list inside the same panel:
 *  allows drilling down into task details and execution status. */
function TodoStatusGlyph({
  status,
  live,
  wrap = false,
}: {
  status: TodoItem["status"];
  live: boolean;
  /** Row layout wraps the small glyphs in a sized grid cell; the detail
   *  header places them inline. */
  wrap?: boolean;
}) {
  const glyph =
    status === "complete" ? (
      <svg aria-hidden viewBox="0 0 14 14" className="size-3.5">
        <circle cx="7" cy="7" r="7" fill="var(--color-status-unseen)" />
        <path d="M4 7.5 5.646 9.146a.5.5 0 0 0 .708 0L10 5.5" fill="none" stroke="#fff" strokeWidth="1.5" strokeLinecap="round" />
      </svg>
    ) : status === "active" ? (
      <BreathingDot active={live} />
    ) : status === "blocked" ? (
      <span className="size-1.5 rounded-full bg-text-error-primary" />
    ) : (
      <span className="size-3.5 rounded-full border border-dashed border-border-checkbox-default" />
    );
  return wrap ? <span className="grid size-3.5 place-items-center">{glyph}</span> : glyph;
}

/** Status label for the todo list and detail header; `live` decides whether an
 *  active row reads "running" or is still waiting. */
function todoStatusLabel(
  t: TFunction,
  status: TodoItem["status"],
  live: boolean,
): string {
  if (status === "complete") return t("chat.agentStatusDone");
  if (status === "active") return live ? t("chat.agentStatusRunning") : t("chat.todoStatusPending");
  if (status === "blocked") return t("chat.todoStatusBlocked");
  if (status === "dropped") return "";
  return t("chat.todoStatusPending");
}

/** Text tone shared by the todo status label in both layouts. */
function todoStatusTone(status: TodoItem["status"], live: boolean): string {
  if (status === "complete") return "text-[var(--color-status-unseen)]";
  if (status === "blocked") return "text-text-error-primary";
  if (status === "active" && live) return "text-blue-500";
  return "text-text-secondary";
}

/** The detail body: the assignment, phase, live status, and long payloads. */
function TodoDetailFields({
  item,
  statusLabel,
  statusTone,
}: {
  item: TodoItem;
  statusLabel: string;
  statusTone: string;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-col gap-1.5 rounded bg-background-secondary-default p-2 text-caption-1-medium text-text-secondary">
      <div>
        <span className="text-text-tertiary">{t("chat.todoPill")}: </span>
        <span className="text-text-primary select-text font-medium">{item.content}</span>
      </div>
      {item.phase && (
        <div>
          <span className="text-text-tertiary">{t("chat.todoPhase")}: </span>
          <span className="text-text-primary select-text">{item.phase}</span>
        </div>
      )}
      <div>
        <span className="text-text-tertiary">{t("chat.todoExecutionStatus")}: </span>
        <span className={cx("font-medium", statusTone)}>{statusLabel}</span>
      </div>
      {item.reason && (
        <div className="rounded border border-red-500/20 bg-red-500/10 p-1.5 text-text-error-primary">
          <span className="font-medium">{t("chat.todoBlockReason")}: </span>
          <span className="select-text">{item.reason}</span>
        </div>
      )}
      {item.detail && (
        <pre className="max-h-40 overflow-y-auto rounded bg-background-tertiary-default/60 p-1.5 text-[12px] break-words whitespace-pre-wrap text-text-secondary select-text">
          {item.detail}
        </pre>
      )}
    </div>
  );
}

function TodoDetail({
  item,
  live,
  onBack,
}: {
  item: TodoItem;
  live: boolean;
  onBack: () => void;
}) {
  const { t } = useTranslation();
  const backRef = useRef<HTMLButtonElement>(null);
  useEffect(() => backRef.current?.focus(), []);

  const statusLabel = todoStatusLabel(t, item.status, live);
  const statusTone = todoStatusTone(item.status, live);
  const running = item.status === "active" && live;

  return (
    <div data-testid="todo-detail-overlay" className="flex flex-col gap-1 p-1">
      <div className="flex items-center gap-1.5 px-1">
        <button
          ref={backRef}
          type="button"
          onClick={onBack}
          aria-label={t("chat.todoDetailBack")}
          title={t("chat.todoDetailBack")}
          className="grid size-6 shrink-0 cursor-pointer place-items-center rounded text-foreground-icon-tertiary hover:bg-background-tertiary-hover hover:text-foreground-icon-primary"
        >
          <BackIcon />
        </button>
        <div className="flex min-w-0 items-center gap-1.5">
          {item.phase && (
            <span className="shrink-0 rounded border border-border-button-default bg-background-tertiary-default px-1.5 py-0.5 text-[11px] font-medium text-text-secondary">
              {item.phase}
            </span>
          )}
          <span className="truncate text-caption-1-medium text-text-primary">{item.content}</span>
        </div>
        <span
          className={cx(
            "ml-auto flex shrink-0 items-center gap-1 text-caption-2-medium",
            statusTone,
            running && "font-medium",
          )}
        >
          <TodoStatusGlyph status={item.status} live={live} />
          <span>{statusLabel}</span>
        </span>
      </div>

      <TodoDetailFields item={item} statusLabel={statusLabel} statusTone={statusTone} />
    </div>
  );
}

export function TodoRows({ items, live }: { items: TodoItem[]; live: boolean }) {
  const { t } = useTranslation();
  const [openKey, setOpenKey] = useState<string | null>(null);
  const restoreKey = useRef<string | null>(null);

  useEffect(() => {
    if (openKey !== null) {
      restoreKey.current = openKey;
      return;
    }
    const key = restoreKey.current;
    if (key === null) return;
    restoreKey.current = null;
    for (const button of document.querySelectorAll<HTMLButtonElement>("[data-todo-item-key]")) {
      if (button.dataset.todoItemKey === key) {
        button.focus();
        break;
      }
    }
  }, [openKey]);

  const openItem = openKey ? items.find((item) => (item.id ?? item.content) === openKey) : undefined;
  if (openItem) {
    return (
      <div data-testid="run-status-todos">
        <TodoDetail item={openItem} live={live} onBack={() => setOpenKey(null)} />
      </div>
    );
  }

  const statusText: Record<TodoItem["status"], string> = {
    pending: t("chat.todoStatusPending"),
    active: live ? t("chat.agentStatusRunning") : t("chat.todoStatusPending"),
    complete: t("chat.agentStatusDone"),
    blocked: t("chat.todoStatusBlocked"),
    dropped: "",
  };
  return (
    <ul className="flex flex-col gap-0.5 p-1" data-testid="run-status-todos">
      {items.map((item) => {
        const itemKey = item.id ?? item.content;
        return (
          <li key={itemKey}>
            <button
              type="button"
              data-todo-item-key={itemKey}
              onClick={() => setOpenKey(itemKey)}
              title={item.content}
              className="grid w-full cursor-pointer grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded px-2 py-1.5 text-left transition-colors hover:bg-background-tertiary-default/50"
            >
              <TodoStatusGlyph status={item.status} live={live} wrap />
              <div className="flex min-w-0 items-center gap-1.5">
                {item.phase && (
                  <span className="shrink-0 rounded border border-border-button-default bg-background-tertiary-default px-1 py-0.2 text-[10px] text-text-tertiary">
                    {item.phase}
                  </span>
                )}
                <span
                  className={cx(
                    "truncate text-caption-1-medium",
                    item.status === "complete" ? "text-text-tertiary" : "text-text-primary",
                  )}
                >
                  {item.content}
                </span>
              </div>
              <span
                className={cx(
                  "text-caption-2-medium shrink-0",
                  todoStatusTone(item.status, live),
                  item.status === "active" && live && "font-medium",
                )}
              >
                {statusText[item.status]}
              </span>
            </button>
          </li>
        );
      })}
    </ul>
  );
}

/** One agent's full assignment, overlaid on the list inside the same panel:
 *  task briefs run long, and leaving the strip to read one loses the panel. */
function SubagentDetail({ step, onBack }: { step: AgentTaskStep; onBack: () => void }) {
  const { t } = useTranslation();
  const complete = step.state === "complete";
  // The row that opened this overlay unmounted with the list; move focus
  // into the overlay instead of dropping it on document.body.
  const backRef = useRef<HTMLButtonElement>(null);
  useEffect(() => backRef.current?.focus(), []);
  return (
    <div data-testid="subagent-detail-overlay" className="flex flex-col gap-1 p-1">
      <div className="flex items-center gap-1.5 px-1">
        <button
          ref={backRef}
          type="button"
          onClick={onBack}
          aria-label={t("chat.agentDetailBack")}
          title={t("chat.agentDetailBack")}
          className="grid size-6 shrink-0 cursor-pointer place-items-center rounded text-foreground-icon-tertiary hover:bg-background-tertiary-hover hover:text-foreground-icon-primary"
        >
          <BackIcon />
        </button>
        <div className="flex min-w-0 items-center gap-1.5">
          {step.subagentType && (
            <span className="shrink-0 rounded border border-border-button-default bg-background-tertiary-default px-1.5 py-0.5 text-[11px] font-medium text-text-secondary">
              {step.subagentType}
            </span>
          )}
          <span className="truncate text-caption-1-medium text-text-primary">{step.label}</span>
        </div>
        <span
          className={cx(
            "ml-auto shrink-0 text-caption-2-medium",
            complete ? "text-[var(--color-status-unseen)]" : "font-medium text-blue-500",
          )}
        >
          {complete ? t("chat.agentStatusDone") : t("chat.agentStatusRunning")}
        </span>
      </div>
      <pre className="max-h-52 overflow-y-auto rounded bg-background-secondary-default px-2 py-1.5 text-caption-1-medium break-words whitespace-pre-wrap text-text-secondary">
        {step.detail ?? step.label}
      </pre>
    </div>
  );
}

export function SubagentRows({ steps }: { steps: AgentTaskStep[] }) {
  const { t } = useTranslation();
  // Open detail lives here, not in the strip: closing the panel unmounts this
  // component, so reopening always starts on the list.
  const [openKey, setOpenKey] = useState<string | null>(null);
  // Hand focus back to the row that opened the detail once the list returns.
  const restoreKey = useRef<string | null>(null);
  useEffect(() => {
    if (openKey !== null) {
      restoreKey.current = openKey;
      return;
    }
    const key = restoreKey.current;
    if (key === null) return;
    restoreKey.current = null;
    // No CSS.escape in every webview/jsdom: match by dataset instead.
    for (const button of document.querySelectorAll<HTMLButtonElement>("[data-agent-step-key]")) {
      if (button.dataset.agentStepKey === key) {
        button.focus();
        break;
      }
    }
  }, [openKey]);
  const open = openKey ? steps.find((step) => step.key === openKey) : undefined;
  if (open) return (
    <div data-testid="run-status-subagents">
      <SubagentDetail step={open} onBack={() => setOpenKey(null)} />
    </div>
  );
  return (
    <div data-testid="run-status-subagents">
      <ul className="flex flex-col gap-0.5 p-1">
        {steps.map((step) => {
          const complete = step.state === "complete";
          return (
            <li key={step.key}>
              <button
                type="button"
                data-agent-step-key={step.key}
                onClick={() => setOpenKey(step.key)}
                title={step.label}
                className="grid w-full cursor-pointer grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded px-2 py-1.5 text-left transition-colors hover:bg-background-tertiary-default/50"
              >
                <div className="flex items-center justify-center">
                  <BreathingDot active={!complete} />
                </div>
                <div className="flex min-w-0 items-center gap-1.5">
                  {step.subagentType && (
                    <span className="shrink-0 rounded border border-border-button-default bg-background-tertiary-default px-1.5 py-0.5 text-[11px] font-medium text-text-secondary">
                      {step.subagentType}
                    </span>
                  )}
                  <span
                    className={cx(
                      "truncate text-caption-1-medium",
                      complete ? "text-text-secondary" : "text-text-primary",
                    )}
                  >
                    {step.label}
                  </span>
                </div>
                <span
                  className={cx(
                    "text-caption-2-medium flex shrink-0 items-center gap-1",
                    complete
                      ? "text-[var(--color-status-unseen)]"
                      : "font-medium text-blue-500",
                  )}
                >
                  {complete ? t("chat.agentStatusDone") : t("chat.agentStatusRunning")}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
