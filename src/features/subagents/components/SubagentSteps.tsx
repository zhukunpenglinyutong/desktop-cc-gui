import Check from "lucide-react/dist/esm/icons/check";
import { useLayoutEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import type { AgentTaskStep } from "@/features/chat/components/agent-task-steps";
import { cx } from "@/utils/cx";

export function BreathingDot() {
  return (
    <span aria-hidden className="relative inline-flex size-2.5 shrink-0 items-center justify-center">
      <span className="absolute size-full rounded-full bg-[var(--color-status-streaming)] opacity-60 motion-safe:animate-ping" />
      <span className="relative size-1.5 rounded-full bg-[var(--color-status-streaming)]" />
    </span>
  );
}

function StepGlyph({ complete }: { complete: boolean }) {
  return complete ? (
    <Check aria-hidden className="size-3 shrink-0 text-[var(--color-status-unseen)]" />
  ) : <BreathingDot />;
}

export function SubagentStepLane({
  steps,
  selectedKey,
  detailsId,
  onSelect,
}: {
  steps: AgentTaskStep[];
  selectedKey?: string;
  detailsId?: string;
  onSelect: (stepKey: string, trigger: HTMLButtonElement) => void;
}) {
  const { t } = useTranslation();
  const laneRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const lane = laneRef.current;
    const chip = lane?.querySelector('[aria-pressed="true"]');
    if (!lane || !chip || !selectedKey) return;

    // The lane can narrow while a detail panel opens or a split pane resizes.
    // Scroll just this row so revealing a chip never moves the composer.
    const reveal = () => {
      const row = lane.getBoundingClientRect();
      const step = chip.getBoundingClientRect();
      if (step.left < row.left) lane.scrollLeft += step.left - row.left;
      else if (step.right > row.right) lane.scrollLeft += Math.ceil(step.right - row.right);
    };
    reveal();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(reveal);
    observer.observe(lane);
    observer.observe(chip);
    return () => observer.disconnect();
  }, [selectedKey]);

  return (
    <div
      ref={laneRef}
      role="group"
      aria-label={t("chat.subagentPill")}
      className="flex min-w-0 flex-1 gap-1.5 overflow-x-auto px-0.5 py-0.5"
    >
      {steps.map((step) => {
        const complete = step.state === "complete";
        const selected = step.key === selectedKey;
        const status = t(complete ? "chat.agentStatusDone" : "chat.agentStatusRunning");
        return (
          <button
            key={step.key}
            type="button"
            aria-controls={detailsId}
            aria-pressed={selected}
            aria-label={`${step.label} · ${status}`}
            title={`${step.label} · ${status}`}
            data-agent-step-key={step.key}
            onClick={(event) => onSelect(step.key, event.currentTarget)}
            className={cx(
              "flex h-6 min-w-0 max-w-[min(11rem,100%)] shrink-0 cursor-pointer items-center gap-1.5 rounded-md border px-2 text-caption-1-medium transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-border-focus-ring",
              complete
                ? "border-border-button-default bg-background-secondary-default text-text-secondary hover:bg-background-tertiary-hover"
                : "border-[var(--color-status-streaming)]/40 bg-[var(--color-status-streaming)]/10 text-text-primary hover:bg-[var(--color-status-streaming)]/20",
              selected && "border-border-focus-ring bg-pill-tab-blue-selected-background text-text-primary",
            )}
          >
            <StepGlyph complete={complete} />
            <span className="truncate">{step.label}</span>
          </button>
        );
      })}
    </div>
  );
}

export function SubagentStepDetails({ step }: { step: AgentTaskStep }) {
  const { t } = useTranslation();
  const complete = step.state === "complete";
  return (
    <div className="@container flex min-w-0 flex-col gap-2">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <h3 className="min-w-0 text-body-2-medium text-text-primary [overflow-wrap:anywhere]">{step.label}</h3>
        {step.subagentType && (
          <span className="rounded border border-border-button-default bg-background-tertiary-default px-1.5 text-caption-2-medium text-text-secondary [overflow-wrap:anywhere]">
            {step.subagentType}
          </span>
        )}
        <span className="inline-flex items-center gap-1.5 text-caption-1-medium text-text-secondary">
          <StepGlyph complete={complete} />
          {t(complete ? "chat.agentStatusDone" : "chat.agentStatusRunning")}
        </span>
      </div>
      <dl className="grid gap-2 @min-[28rem]:grid-cols-2">
        <div className="min-w-0">
          <dt className="mb-1 text-caption-1-medium text-text-tertiary">{t("subagents.detailInstruction")}</dt>
          <dd className="rounded bg-background-secondary-default px-2 py-1.5 text-caption-1-regular whitespace-pre-wrap text-text-secondary select-text [overflow-wrap:anywhere]">
            {step.detail ?? step.label}
          </dd>
        </div>
        <div className="min-w-0">
          <dt className="mb-1 text-caption-1-medium text-text-tertiary">{t("subagents.detailResult")}</dt>
          <dd className="rounded bg-background-secondary-default px-2 py-1.5 text-caption-1-regular whitespace-pre-wrap text-text-secondary select-text [overflow-wrap:anywhere]">
            {step.result ?? t("subagents.detailNoResult")}
          </dd>
        </div>
      </dl>
    </div>
  );
}
