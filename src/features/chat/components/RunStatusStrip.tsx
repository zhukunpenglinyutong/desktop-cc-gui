import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { memo, useContext, useEffect, useId, useMemo, useRef, useState } from "react";
import ChevronLeft from "lucide-react/dist/esm/icons/chevron-left";
import ChevronUp from "lucide-react/dist/esm/icons/chevron-up";
import CircleCheck from "lucide-react/dist/esm/icons/circle-check";
import CircleX from "lucide-react/dist/esm/icons/circle-x";
import Minus from "lucide-react/dist/esm/icons/minus";
import Square from "lucide-react/dist/esm/icons/square";
import TriangleAlert from "lucide-react/dist/esm/icons/triangle-alert";
import Workflow from "lucide-react/dist/esm/icons/workflow";
import X from "lucide-react/dist/esm/icons/x";
import { BreathingDot } from "@/features/subagents/components/BreathingDot";
import { laneStepId } from "@/features/subagents/overview";
import { requestOpenSwimlanePanel } from "@/features/subagents/store";
import { requestOpenChangesPanel } from "@/features/git/store";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { type TodoItem } from "@/lib/ipc";
import { cx } from "@/utils/cx";
import { useChatStore } from "../store";
import { sessionKey as keyOfSession } from "../store/persistence";
import {
  currentTurnMessages,
  deriveEditedFiles,
  deriveSessionRunGraph,
  deriveRunTodos,
  parseTimestampMs,
  shortTaskTitle,
} from "./agent-task-steps";
import { createEditLineStatsBuilder, type EditLineStat } from "./edit-line-stats";
import { LiveElapsed } from "./LiveElapsed";
import { RollingStat } from "./RollingStat";
import { useRunHistory } from "./use-run-history";
import { GrantNavigationContext } from "./grant-navigation";

const CHROME_OPEN_KEY = "ccgui.chat.runStatusChromeOpen";

function readChromeOpen(): boolean {
  try {
    return localStorage.getItem(CHROME_OPEN_KEY) !== "0";
  } catch {
    return true;
  }
}

function writeChromeOpen(open: boolean) {
  try {
    localStorage.setItem(CHROME_OPEN_KEY, open ? "1" : "0");
  } catch {
    // preference simply doesn't persist
  }
}

function LineStats({ stat }: { stat: EditLineStat }) {
  return (
    <span className="inline-flex items-center gap-1 tabular-nums">
      <RollingStat
        className="min-w-[1.5ch] justify-end text-[var(--color-status-unseen)]"
        prefix="+"
        value={stat.additions}
        data-testid="run-status-edit-additions"
      />
      <RollingStat
        className="min-w-[1.5ch] justify-end text-text-error-primary"
        prefix="−"
        value={stat.deletions}
        data-testid="run-status-edit-deletions"
      />
    </span>
  );
}

function TodoStatusGlyph({
  status,
  live,
  wrap = false,
}: {
  status: TodoItem["status"];
  live: boolean;
  wrap?: boolean;
}) {
  const glyph =
    status === "complete" ? (
      <CircleCheck aria-hidden className="size-3.5 text-[var(--color-status-unseen)]" />
    ) : status === "active" ? (
      live ? <BreathingDot /> : <span className="size-1.5 rounded-full bg-foreground-icon-tertiary" />
    ) : status === "blocked" ? (
      <span className="size-1.5 rounded-full bg-text-error-primary" />
    ) : (
      <span className="size-3.5 rounded-full border border-dashed border-border-checkbox-default" />
    );
  return wrap ? <span className="grid size-3.5 place-items-center">{glyph}</span> : glyph;
}

function todoStatusLabel(t: TFunction, status: TodoItem["status"], live: boolean): string {
  if (status === "complete") return t("chat.agentStatusDone");
  if (status === "active") return live ? t("chat.agentStatusRunning") : t("chat.todoStatusPending");
  if (status === "blocked") return t("chat.todoStatusBlocked");
  if (status === "dropped") return "";
  return t("chat.todoStatusPending");
}

function todoStatusTone(status: TodoItem["status"], live: boolean): string {
  if (status === "complete") return "text-[var(--color-status-unseen)]";
  if (status === "blocked") return "text-text-error-primary";
  if (status === "active" && live) return "text-[var(--color-status-streaming)]";
  return "text-text-secondary";
}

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
        <span className="font-medium text-text-primary select-text">{item.content}</span>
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
        <div className="rounded border border-border-error-default/20 bg-background-tertiary-error p-1.5 text-text-error-primary">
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

function TodoDetail({ item, live, onBack }: { item: TodoItem; live: boolean; onBack: () => void }) {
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
          <ChevronLeft aria-hidden className="size-3.5" />
        </button>
        <div className="flex min-w-0 items-center gap-1.5">
          {item.phase && (
            <span className="shrink-0 rounded border border-border-button-default bg-background-tertiary-default px-1.5 py-0.5 text-[11px] font-medium text-text-secondary">
              {item.phase}
            </span>
          )}
          <span className="truncate text-caption-1-medium text-text-primary">{item.content}</span>
        </div>
        <span className={cx("ml-auto flex shrink-0 items-center gap-1 text-caption-2-medium", statusTone, running && "font-medium")}>
          <TodoStatusGlyph status={item.status} live={live} />
          <span>{statusLabel}</span>
        </span>
      </div>
      <TodoDetailFields item={item} statusLabel={statusLabel} statusTone={statusTone} />
    </div>
  );
}

function TodoRows({ items, live }: { items: TodoItem[]; live: boolean }) {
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
                  "shrink-0 text-caption-2-medium",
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

const ICON_BUTTON = "grid size-6 shrink-0 cursor-pointer place-items-center rounded-md text-foreground-icon-secondary hover:bg-background-tertiary-hover hover:text-text-primary focus-visible:outline-2 focus-visible:outline-border-focus-ring";
const PILL = "inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-md px-1.5 py-0.5 text-caption-1-medium text-text-secondary hover:bg-background-tertiary-hover hover:text-text-primary focus-visible:outline-2 focus-visible:outline-border-focus-ring";

export function runStatusAnchorId(sessionKey: string, section: "approval" | "error" | `grant-${number}`): string {
  return `run-${section}-${encodeURIComponent(sessionKey)}`;
}

function revealAnchor(id: string) {
  const target = document.getElementById(id);
  target?.scrollIntoView?.({ block: "nearest" });
  target?.focus({ preventScroll: true });
}

interface RunStatusStripProps {
  sessionKey: string;
  engine: string;
  workspacePath: string;
  className?: string;
  integrated?: boolean;
  onStop?: () => void;
  awaiting?: "permission" | "question" | "plan";
}

export const RunStatusStrip = memo(function RunStatusStrip(props: RunStatusStripProps) {
  return <SessionRunStatus key={props.sessionKey} {...props} />;
});

function SessionRunStatus({
  sessionKey, engine, workspacePath, className, integrated = false, onStop, awaiting,
}: RunStatusStripProps) {
  const { t } = useTranslation();
  const grantNavigation = useContext(GrantNavigationContext);
  const { messages, subagentHistory, streaming, observedTurn } = useRunHistory(sessionKey);
  const error = useChatStore((state) => state.bySession[sessionKey]?.error);
  const interrupted = useChatStore((state) => state.bySession[sessionKey]?.interrupted);
  const runStartedAt = useChatStore((state) => state.bySession[sessionKey]?.turnStartedAt);
  const turn = currentTurnMessages(messages, observedTurn);
  const graph = useMemo(
    () => deriveSessionRunGraph(messages, subagentHistory, streaming, engine, observedTurn),
    [messages, subagentHistory, streaming, engine, observedTurn],
  );
  const files = useMemo(() => deriveEditedFiles(turn, workspacePath), [turn, workspacePath]);
  const todos = useMemo(() => deriveRunTodos(messages, subagentHistory, observedTurn), [messages, subagentHistory, observedTurn]);
  const buildEditStats = useMemo(() => createEditLineStatsBuilder(workspacePath), [workspacePath]);
  const lineStats = useMemo(() => {
    const stats = [...buildEditStats(turn).values()];
    return stats.length ? stats.reduce(
      (sum, stat) => ({ additions: sum.additions + stat.additions, deletions: sum.deletions + stat.deletions }),
      { additions: 0, deletions: 0 },
    ) : null;
  }, [buildEditStats, turn]);
  const turnStartSeq = turn[0]?.seq ?? Infinity;
  const agents = graph.subagents.filter((item) => item.state === "active" || (item.sourceSeq ?? -1) >= turnStartSeq);
  const tasks = graph.backgroundTasks.filter((item) => item.state === "active" || item.seq >= turnStartSeq);
  const pendingGrant = turn.findLast((row) => row.role === "grant" && row.grant?.status === "pending");
  const settledAt = parseTimestampMs(turn.findLast((row) => row.role !== AGENT_STATUS_ROLE && row.ts)?.ts);
  const userStartedAt = parseTimestampMs(turn[0]?.ts) ?? runStartedAt ?? undefined;
  const failed = graph.mainSteps.findLast((step, index, steps) =>
    step.state === "failed" && !steps.slice(index + 1).some((next) =>
      next.state === "complete" && next.tool === step.tool && next.label === step.label && next.detail === step.detail),
  );
  const failedTask = tasks.findLast((task) => task.state === "failed");
  const failedAgent = agents.findLast((agent) => agent.state === "failed");
  const active = graph.activeItem;
  const persistent = graph.persistentTasks[0];
  const hasSwimlane = graph.phases.length > 0 || agents.length > 0 || tasks.length > 0;
  const hasRunContent = hasSwimlane || files.length > 0 || todos.length > 0;

  const [chromeOpen, setChromeOpen] = useState(readChromeOpen);
  const [todoOpen, setTodoOpen] = useState(false);
  const stripRef = useRef<HTMLDivElement>(null);
  const detailRef = useRef<HTMLDivElement>(null);
  const todoTrigger = useRef<HTMLButtonElement>(null);
  const chromeToggle = useRef<HTMLButtonElement>(null);
  const focusChrome = useRef(false);
  const panelId = useId();

  useEffect(() => {
    if (focusChrome.current) chromeToggle.current?.focus({ preventScroll: true });
    focusChrome.current = false;
  }, [chromeOpen]);

  useEffect(() => {
    if (!todoOpen) return;
    detailRef.current?.focus({ preventScroll: true });
    const onPointer = (event: PointerEvent) => {
      if (event.target instanceof Node && !stripRef.current?.contains(event.target)) setTodoOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (detailRef.current?.contains(document.activeElement)) todoTrigger.current?.focus({ preventScroll: true });
      setTodoOpen(false);
    };
    document.addEventListener("pointerdown", onPointer);
    window.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onPointer);
      window.removeEventListener("keydown", onKey);
    };
  }, [todoOpen]);
  useEffect(() => {
    if (!todos.length) setTodoOpen(false);
  }, [todos.length]);

  const focusId = active?.key ?? turn[0]?.seq;
  const clock = useRef<{ sessionKey: string; key: typeof focusId; start: number }>();
  if (streaming || active) {
    if (!clock.current || clock.current.sessionKey !== sessionKey || clock.current.key !== focusId) {
      clock.current = { sessionKey, key: focusId, start: active?.startedAtMs ?? userStartedAt ?? Date.now() };
    }
  } else {
    clock.current = undefined;
  }

  if (!hasRunContent && !awaiting && !pendingGrant && !error) return null;

  const tabForStrip = () => {
    const state = useChatStore.getState();
    const matches = (tab: NonNullable<typeof state.active>) =>
      keyOfSession(tab.engine, tab.sessionId, tab.workspacePath) === sessionKey;
    return state.active && matches(state.active) ? state.active : state.openTabs.find(matches);
  };
  const focusPanelSession = () => {
    const state = useChatStore.getState();
    const tab = tabForStrip();
    if (tab && tab !== state.active) state.focusTab(tab.engine, tab.sessionId, tab.workspacePath);
  };
  const openSwimlane = (step?: string) => {
    focusPanelSession();
    requestOpenSwimlanePanel(step ? laneStepId(sessionKey, step) : undefined);
  };
  const openChanges = () => {
    focusPanelSession();
    requestOpenChangesPanel();
  };
  const stop = () => {
    if (onStop) onStop();
    else {
      const tab = tabForStrip();
      if (tab) void useChatStore.getState().interrupt(tab);
    }
  };
  const toggleChrome = () => {
    setTodoOpen(false);
    focusChrome.current = true;
    writeChromeOpen(!chromeOpen);
    setChromeOpen(!chromeOpen);
  };

  let headline: string;
  let tone: "warning" | "error" | "running" | "done" | "service";
  let jump: (() => void) | undefined;
  let startedAt: number | undefined;
  let endedAt: number | undefined;
  if (awaiting) {
    tone = "warning";
    headline = t(awaiting === "permission" ? "chat.runAwaitingApproval" : awaiting === "plan" ? "chat.runAwaitingPlan" : "chat.runAwaitingAnswer");
    jump = () => revealAnchor(runStatusAnchorId(sessionKey, "approval"));
  } else if (pendingGrant) {
    tone = "warning";
    headline = t("chat.runAwaitingApproval");
    jump = () => grantNavigation?.current?.(sessionKey, pendingGrant.seq);
  } else if (error) {
    tone = "error";
    headline = t("chat.runTurnFailed");
    jump = () => revealAnchor(runStatusAnchorId(sessionKey, "error"));
  } else if (failed || failedTask || failedAgent) {
    tone = "error";
    const label = failed
      ? failed.title ?? t(`subagents.mainStep.${failed.label}`)
      : failedAgent?.label ?? failedTask?.label ?? t(`subagents.mainStep.${failedTask!.operation}`);
    headline = t("chat.runFailedItem", { label });
    const phase = failed && graph.phases.find((group) => group.steps.includes(failed));
    jump = () => openSwimlane(phase?.key ?? failedAgent?.key ?? failedTask?.key);
  } else if (active || streaming) {
    tone = "running";
    const label = active?.kind === "main"
      ? active.title ?? t(`subagents.mainStep.${active.label}`)
      : active?.kind === "background"
        ? active.label ?? t(`subagents.mainStep.${active.operation}`)
        : active?.label || shortTaskTitle(todos.find((item) => item.status === "active")?.content ?? "");
    headline = label ? t("chat.runningItem", { label }) : t("chat.agentStatusRunning");
    startedAt = active?.startedAtMs ?? clock.current?.start;
  } else if (persistent) {
    tone = "service";
    headline = t("chat.runService", { label: persistent.label ?? t(`subagents.mainStep.${persistent.operation}`) });
    startedAt = persistent.startedAtMs;
  } else {
    tone = interrupted ? "warning" : "done";
    headline = t(interrupted ? "chat.runTurnStopped" : "chat.runTurnDone");
    startedAt = userStartedAt;
    const duration = turn.findLast((row) => row.role === "assistant")?.durationMs;
    endedAt = startedAt !== undefined && duration != null ? startedAt + duration : settledAt ?? startedAt;
  }

  const glyph = tone === "running" || tone === "service" ? <BreathingDot />
    : tone === "error" ? <CircleX className="size-3.5 shrink-0" aria-hidden />
    : tone === "warning" ? <TriangleAlert className="size-3.5 shrink-0" aria-hidden />
    : <CircleCheck className="size-3.5 shrink-0 text-[var(--color-status-unseen)]" aria-hidden />;
  const statusTone = tone === "error" ? "text-text-error-primary"
    : tone === "warning" ? "text-amber-700 dark:text-amber-300" : "text-text-primary";

  if (!chromeOpen) {
    return (
      <div ref={stripRef} className={cx("relative flex items-center justify-end", integrated && "-mx-2 -mt-2 px-2 pt-1", className)} data-testid="run-status-strip">
        <button
          type="button"
          ref={chromeToggle}
          aria-label={t("chat.runStatusExpand")}
          aria-expanded={false}
          title={headline}
          onClick={toggleChrome}
          className={cx("inline-flex h-5 min-w-0 max-w-full cursor-pointer items-center gap-1.5 rounded-full border border-border-button-default bg-background-secondary-default px-2 text-caption-2-medium tabular-nums hover:bg-background-tertiary-hover focus-visible:outline-2 focus-visible:outline-border-focus-ring", statusTone)}
        >
          {glyph}<span className="truncate">{headline}</span><ChevronUp className="size-3 shrink-0" aria-hidden />
        </button>
      </div>
    );
  }

  const lead = <>{glyph}<span className="min-w-0 truncate">{headline}</span></>;
  return (
    <div ref={stripRef} data-testid="run-status-strip" className={cx(
      "group/run-status relative flex min-w-0 flex-col tabular-nums",
      integrated
        ? "-mx-2 -mt-2 mb-0.5 rounded-t-[15px] border-b border-separator-border bg-background-secondary-default/70 px-3 py-1.5"
        : "rounded-xl border border-separator-border bg-background-secondary-default/70 px-3 py-1.5",
      className,
    )}>
      {todoOpen && todos.length > 0 && (
        <div id={panelId} ref={detailRef} tabIndex={-1} role="region" aria-label={t("chat.todoPill")}
          className="absolute inset-x-0 bottom-full z-20 mb-2 max-h-[min(32dvh,16rem)] overflow-y-auto overscroll-contain rounded-xl border border-border-button-default bg-background-primary-default shadow-dropdown"
        >
          <div className="sticky top-0 z-10 flex items-center justify-between border-b border-separator-border bg-background-primary-default px-2.5 py-1.5">
            <span className="text-caption-1-medium text-text-secondary">{t("chat.todoPill")}</span>
            <button type="button" aria-label={t("common.close")} className={ICON_BUTTON} onClick={() => {
              setTodoOpen(false);
              todoTrigger.current?.focus({ preventScroll: true });
            }}><X className="size-3.5" aria-hidden /></button>
          </div>
          <TodoRows items={todos} live={streaming} />
        </div>
      )}
      <div className="flex min-h-6 min-w-0 items-center gap-1.5">
        <div className={cx("flex min-w-0 flex-1 items-center gap-1.5 text-caption-1-medium", statusTone)}>
          <div role="status" title={headline} className="flex min-w-0 items-center gap-1.5">
            {jump ? <button type="button" onClick={jump} className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 rounded text-left hover:underline focus-visible:outline-2 focus-visible:outline-border-focus-ring">{lead}</button> : lead}
            {startedAt !== undefined && (
              <span aria-hidden className="shrink-0 font-mono text-caption-2-regular text-text-tertiary">
                · <LiveElapsed startedAtMs={startedAt} endedAtMs={endedAt} active={tone === "running" || tone === "service"} />
              </span>
            )}
          </div>
          {tone === "running" && streaming && (
            <button
              type="button" aria-label={t("chat.stop")} title={t("chat.stop")} onClick={stop}
              className={cx(ICON_BUTTON, "pointer-events-none size-5 opacity-0 transition-opacity focus-visible:pointer-events-auto focus-visible:opacity-100 group-hover/run-status:pointer-events-auto group-hover/run-status:opacity-100 [@media(hover:none)]:pointer-events-auto [@media(hover:none)]:opacity-100")}
            ><Square className="size-2.5 fill-current" aria-hidden /></button>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-0.5">
          {todos.length > 0 && (
            <button type="button" ref={todoTrigger} className={PILL} aria-controls={panelId} aria-expanded={todoOpen} onClick={() => setTodoOpen(!todoOpen)}>
              {t("chat.todoShort")} {t("subagents.laneProgress", { done: todos.filter((item) => item.status === "complete").length, total: todos.length })}
            </button>
          )}
          {files.length > 0 && (
            <button type="button" className={PILL} onClick={openChanges} aria-label={t("chat.runOpenChanges")} title={t("chat.editedFiles", { count: files.length })}>
              {lineStats ? <LineStats stat={lineStats} /> : t("chat.editedFilesShort", { count: files.length })}
            </button>
          )}
          {tasks.length > 0 && <button type="button" className={PILL} onClick={() => openSwimlane()}>{t("chat.runBackgroundCount", { count: tasks.length })}</button>}
          {agents.length > 0 && <button type="button" className={PILL} onClick={() => openSwimlane()}>{t("chat.runParallelCount", { count: agents.length })}</button>}
          {hasSwimlane && (
            <button type="button" aria-label={t("chat.openSwimlane")} title={t("chat.openSwimlane")} onClick={() => openSwimlane()} className={ICON_BUTTON}>
              <Workflow className="size-3.5" aria-hidden />
            </button>
          )}
          <button type="button" ref={chromeToggle} aria-label={t("chat.runStatusCollapse")} aria-expanded={true} title={t("chat.runStatusCollapse")} onClick={toggleChrome} className={ICON_BUTTON}>
            <Minus className="size-3.5" aria-hidden />
          </button>
        </div>
      </div>
    </div>
  );
}
