import { useTranslation } from "react-i18next";
import type { SessionRunGraph } from "@/features/chat/components/agent-task-steps";
import { LiveElapsed } from "@/features/chat/components/LiveElapsed";
import type { TodoItem } from "@/lib/ipc";
import { cx } from "@/utils/cx";
import { SwimlaneDisclosure } from "./SwimlaneDisclosure";
import { SwimlaneStatusIcon, type SwimlaneStatus } from "./SwimlaneStatusIcon";
import { phaseTitle } from "./swimlane-node";

const segmentColors: Record<SwimlaneStatus, string> = {
  complete: "bg-button-ghost-foreground/65",
  active: "bg-button-ghost-foreground/30",
  paused: "bg-background-tertiary-hover",
  stopped: "bg-background-tertiary-hover",
  pending: "bg-background-tertiary-hover",
  failed: "bg-background-tertiary-error",
  blocked: "bg-background-tertiary-hover",
};

export function RunProgress({ graph, todos, streaming, startedAtMs, endedAtMs, onSelectKey }: {
  graph: SessionRunGraph;
  todos: TodoItem[];
  streaming: boolean;
  startedAtMs?: number;
  endedAtMs?: number;
  onSelectKey: (key: string) => void;
}) {
  const { t } = useTranslation();
  const checklist: { key: string; title: string; state: SwimlaneStatus; nodeKey?: string }[] = todos.length
    ? todos.map((todo, index) => ({
      key: todo.id ?? String(index),
      title: todo.content,
      state: todo.status === "dropped" ? "pending" : todo.status,
    }))
    : graph.phases.map((phase) => ({
      key: phase.key, title: phaseTitle(phase, t), state: phase.state, nodeKey: phase.key,
    }));
  if (!checklist.length) return null;

  const activeStep = graph.mainSteps.findLast((step) => step.state === "active");
  const activeItem = graph.activeItem;
  let action: string | undefined;
  if (activeStep) {
    action = activeStep.title ?? (activeStep.label === "callTool" ? activeStep.tool : t(`subagents.mainStep.${activeStep.label}`));
  } else if (activeItem?.kind === "subagent") {
    action = activeItem.label;
  } else if (activeItem?.kind === "background") {
    action = activeItem.label ?? t(`subagents.mainStep.${activeItem.operation}`);
  } else if (streaming) {
    action = checklist.find((step) => step.state === "active")?.title ?? t("subagents.mainStep.writingReply");
  }
  const completed = checklist.filter((step) => step.state === "complete").length;
  const progress = t("subagents.laneProgress", { done: completed, total: checklist.length });
  const progressLabel = t(todos.length ? "subagents.todoProgress" : "subagents.phaseProgress", {
    done: completed, total: checklist.length,
  });

  return (
    <section aria-label={t("subagents.runProgress")} className="mb-4 rounded-xl border border-separator-border bg-background-secondary-default/50 p-3">
      <header className="flex min-w-0 items-center gap-2">
        <h2 className="min-w-0 truncate text-caption-1-medium text-text-secondary">{t("subagents.runProgress")}</h2>
        <span className="shrink-0 rounded-full bg-button-ghost-background px-1.5 py-0.5 text-caption-2-medium tabular-nums text-button-ghost-foreground" title={progressLabel}>
          {progress}
        </span>
      </header>
      {action && (
        <div className="mt-2 flex min-w-0 items-center gap-2 text-body-2-medium text-text-primary">
          <SwimlaneStatusIcon state="active" />
          <span className="min-w-0 truncate" title={action}>{t("subagents.runningAction", { action })}</span>
        </div>
      )}
      <div
        role="progressbar"
        aria-label={t("subagents.runProgress")}
        aria-valuemin={0}
        aria-valuemax={checklist.length}
        aria-valuenow={completed}
        aria-valuetext={progressLabel}
        className="mt-2.5 flex h-1.5 gap-0.5 overflow-hidden rounded-full"
      >
        {checklist.length <= 12 ? checklist.map((step) => (
          <span key={step.key} className={cx("min-w-0 flex-1 rounded-full transition-colors motion-reduce:transition-none", segmentColors[step.state])} />
        )) : (
          <span className="w-full overflow-hidden bg-background-tertiary-hover">
            <span className="block h-full rounded-full bg-button-ghost-foreground/65 transition-[width] duration-[180ms] motion-reduce:transition-none" style={{ width: `${completed / checklist.length * 100}%` }} />
          </span>
        )}
      </div>
      <ol className="mt-2 max-h-28 space-y-0.5 overflow-y-auto">
        {checklist.map((step) => {
          const label = (
            <>
              <SwimlaneStatusIcon state={step.state} />
              <span className="min-w-0 truncate" title={step.title}>{step.title}</span>
              <span className="sr-only">{t(`subagents.status.${step.state}`)}</span>
            </>
          );
          const row = cx(
            "flex min-h-6 w-full min-w-0 items-center gap-2 rounded-md px-1.5 text-left text-caption-1-regular",
            step.state === "active" ? "bg-background-secondary-hover text-text-primary" : "text-text-secondary",
          );
          const key = step.nodeKey;
          return (
            <li key={step.key}>
              {key ? (
                <button type="button" onClick={() => onSelectKey(key)}
                  className={cx(row, "cursor-pointer outline-none hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring")}>
                  {label}
                </button>
              ) : <div className={row}>{label}</div>}
            </li>
          );
        })}
      </ol>
      {(graph.mainSteps.length > 0 || startedAtMs !== undefined) && (
        <footer className="mt-2 flex items-start justify-between gap-2 border-t border-separator-border pt-1.5">
          {graph.mainSteps.length > 0 && (
            <div className="min-w-0 flex-1">
              <SwimlaneDisclosure summary={<span className="min-w-0 truncate">{t("subagents.toolCalls", { count: graph.mainSteps.length })}</span>}>
                <ol className="max-h-32 space-y-0.5 overflow-y-auto px-1.5 py-1">
                  {graph.mainSteps.map((step) => (
                    <li key={step.key}>
                      <button type="button" onClick={() => onSelectKey(step.key)}
                        className="flex min-h-6 w-full min-w-0 cursor-pointer items-center gap-2 rounded-md px-1 text-left text-caption-1-regular text-text-secondary outline-none hover:bg-background-secondary-hover focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring">
                        <SwimlaneStatusIcon state={step.state} />
                        <span className="truncate">{step.title ?? t(`subagents.mainStep.${step.label}`)}</span>
                      </button>
                    </li>
                  ))}
                </ol>
              </SwimlaneDisclosure>
            </div>
          )}
          {startedAtMs !== undefined && (
            <span className="ml-auto flex min-h-7 shrink-0 items-center gap-1.5 text-caption-1-regular tabular-nums text-text-tertiary">
              <span>{t("subagents.elapsed")}</span>
              <LiveElapsed startedAtMs={startedAtMs} endedAtMs={endedAtMs ?? startedAtMs} active={streaming} clock />
            </span>
          )}
        </footer>
      )}
    </section>
  );
}
