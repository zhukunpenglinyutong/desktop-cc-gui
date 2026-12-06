"use client";

import { useTranslation } from "react-i18next";
import X from "lucide-react/dist/esm/icons/x";
import Bot from "lucide-react/dist/esm/icons/bot";
import { Button } from "@/components/base/buttons/button";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { BreathingDot } from "@/features/chat/components/RunStatusStrip";
import { useChatStore } from "@/features/chat/store";
import { dismissCenterSurfaces } from "@/features/chat/center-surfaces";
import { cx } from "@/utils/cx";
import { useSubagentWorkbenchStore } from "../store";
import { useSubagentLanes } from "../use-subagent-lanes";
import { baseName, laneStepId, resolveSelection, type SubagentLane } from "../overview";
import type { AgentTaskStep } from "@/features/chat/components/agent-task-steps";

/** One subagent block inside a lane: breathing dot while active, a check
 *  once settled — same visual language as the composer's run-status pill
 *  (`RunStatusStrip`), just laid out as a swimlane block instead of a list
 *  row, so the two surfaces always read the same state the same way. */
function SubagentBlock({
  step,
  selected,
  onClick,
}: {
  step: AgentTaskStep;
  selected: boolean;
  onClick: () => void;
}) {
  const complete = step.state === "complete";
  return (
    <button
      type="button"
      onClick={onClick}
      title={step.label}
      className={cx(
        "flex h-8 max-w-[220px] shrink-0 items-center gap-1.5 rounded-md border px-2 text-caption-1-medium transition-colors",
        selected
          ? "border-foreground-icon-secondary bg-background-tertiary-default"
          : complete
            ? "border-border-button-default bg-background-secondary-default hover:bg-background-tertiary-default/60"
            : "border-blue-400/60 bg-blue-400/10 hover:bg-blue-400/20",
      )}
    >
      <BreathingDot active={!complete} />
      <span className="truncate text-text-primary">{step.label}</span>
    </button>
  );
}

/** One lane: the session's short label (workspace folder + engine) and a
 *  horizontally scrolling row of its subagent blocks, in dispatch order —
 *  the swimlane the user asked for: progress reads left→right per
 *  session, one row per conversation. */
function SubagentLaneRow({
  lane,
  selectedKey,
  onSelectStep,
  onOpenSession,
}: {
  lane: SubagentLane;
  selectedKey: string | null;
  onSelectStep: (id: string) => void;
  onOpenSession: (lane: SubagentLane) => void;
}) {
  const { t } = useTranslation();
  const done = lane.steps.filter((step) => step.state === "complete").length;
  // 跟页签条同一套标题规则（customTitle || title || 新对话）：同一个项目
  // 开了多个对话时，光靠文件夹名 + 引擎名分不清是哪一个（issue 6 回归）。
  const sessionLabel = lane.title ?? t("chat.newChat");
  return (
    <div className="flex flex-col gap-1.5 rounded-lg border border-border-button-default bg-background-primary-default p-2.5">
      <div className="flex items-center gap-2">
        <EngineIcon engine={lane.engine} size={16} className="shrink-0 text-foreground-icon-primary" />
        <div className="flex min-w-0 flex-col">
          <button
            type="button"
            onClick={() => onOpenSession(lane)}
            className="min-w-0 cursor-pointer truncate text-left text-body-2-medium text-text-primary hover:underline"
            title={sessionLabel}
          >
            {sessionLabel}
          </button>
          <span className="truncate text-caption-2-regular text-text-tertiary" title={lane.workspacePath}>
            {baseName(lane.workspacePath)} · {CLI_DISPLAY_NAMES[lane.engine] ?? lane.engine}
          </span>
        </div>
        <span className="ml-auto shrink-0 text-caption-1-medium tabular-nums text-text-tertiary">
          {t("subagents.laneProgress", { done, total: lane.steps.length })}
        </span>
      </div>
      <div className="flex gap-1.5 overflow-x-auto pb-0.5">
        {lane.steps.map((step) => (
          <SubagentBlock
            key={step.key}
            step={step}
            selected={selectedKey === laneStepId(lane.key, step.key)}
            onClick={() => onSelectStep(laneStepId(lane.key, step.key))}
          />
        ))}
      </div>
    </div>
  );
}

/** Detail drawer: the selected subagent's assignment, current status, and
 *  (once settled) its result — the "指令 + 结果" depth every engine can
 *  support, since most subagent protocols never expose their own
 *  turn-by-turn exchange to the host app. */
function SubagentDetailDrawer({
  lane,
  step,
  onClose,
  onOpenSession,
}: {
  lane: SubagentLane;
  step: AgentTaskStep;
  onClose: () => void;
  onOpenSession: () => void;
}) {
  const { t } = useTranslation();
  const complete = step.state === "complete";
  return (
    <aside className="flex w-80 shrink-0 flex-col gap-3 border-l border-separator-border p-4">
      <div className="flex items-center justify-between gap-2">
        <span className="text-caption-1-medium uppercase tracking-wide text-text-tertiary">
          {t("subagents.detailEyebrow")}
        </span>
        <Button size="xs" variant="ghost" iconOnly leadingIcon={X} aria-label={t("common.close")} onClick={onClose} />
      </div>
      <div className="flex items-center gap-2">
        {step.subagentType && (
          <span className="shrink-0 rounded border border-border-button-default bg-background-tertiary-default px-1.5 py-0.5 text-[11px] font-medium text-text-secondary">
            {step.subagentType}
          </span>
        )}
        <h3 className="truncate text-body-medium text-text-primary">{step.label}</h3>
      </div>
      <span
        className={cx(
          "inline-flex w-fit items-center gap-1.5 rounded-full px-2 py-0.5 text-caption-1-medium",
          complete
            ? "bg-[var(--color-status-unseen)]/15 text-[var(--color-status-unseen)]"
            : "bg-blue-400/15 text-blue-500",
        )}
      >
        <BreathingDot active={!complete} />
        {complete ? t("chat.agentStatusDone") : t("chat.agentStatusRunning")}
      </span>
      <div className="flex flex-col gap-1">
        <span className="text-caption-1-medium text-text-tertiary">{t("subagents.detailInstruction")}</span>
        <pre className="max-h-64 overflow-y-auto rounded bg-background-secondary-default px-2 py-1.5 text-caption-1-medium break-words whitespace-pre-wrap text-text-secondary">
          {step.detail ?? step.label}
        </pre>
      </div>
      {step.result && (
        <div className="flex flex-col gap-1">
          <span className="text-caption-1-medium text-text-tertiary">{t("subagents.detailResult")}</span>
          <pre className="max-h-64 overflow-y-auto rounded bg-background-secondary-default px-2 py-1.5 text-caption-1-medium break-words whitespace-pre-wrap text-text-secondary">
            {step.result}
          </pre>
        </div>
      )}
      <p className="text-caption-1-regular leading-relaxed text-text-tertiary">
        {t("subagents.detailReadonlyNote")}
      </p>
      <Button size="xs" variant="secondary" onClick={onOpenSession}>
        {t("subagents.openSession", { name: baseName(lane.workspacePath) })}
      </Button>
    </aside>
  );
}

/** Center-tab panel: real-time swimlanes of every open session's subagent
 *  activity, one lane per session, click a block for its instruction/
 *  status/result. No history scan — a lane exists only while its tab is
 *  open and has dispatched at least one subagent this session. */
export function SubagentWorkbench() {
  const { t } = useTranslation();
  const lanes = useSubagentLanes();
  const selectedKey = useSubagentWorkbenchStore((s) => s.selectedKey);
  const select = useSubagentWorkbenchStore((s) => s.select);
  const focusTab = useChatStore((s) => s.focusTab);

  const selection = resolveSelection(lanes, selectedKey);
  // 跟侧边栏点会话（handleThreadSelect）和系统通知一样，跳转前先让其他
  // 中心面清场——否则工作台自己的 active 一直是 true，对话面永远被挡住，
  // 页签高亮也停在 subagents:workbench 不会跳走。focusTab 本身支持
  // sessionId === null 的待发页签，这里不再额外设限。
  const openSession = (lane: SubagentLane) => {
    dismissCenterSurfaces();
    focusTab(lane.engine, lane.sessionId, lane.workspacePath);
  };

  return (
    <div className="flex h-full min-h-0 w-full">
      <div className="flex min-h-0 flex-1 flex-col">
        <header className="flex items-center gap-2 border-b border-separator-border px-4 py-3">
          <Bot className="size-4 text-foreground-icon-primary" aria-hidden />
          <h2 className="text-body-medium text-text-primary">{t("subagents.title")}</h2>
          <span className="text-caption-1-regular text-text-tertiary">{t("subagents.subtitle")}</span>
        </header>
        <div className="flex min-h-0 flex-1 flex-col gap-2.5 overflow-y-auto p-4">
          {lanes.length === 0 ? (
            <div className="flex flex-1 flex-col items-center justify-center gap-1.5 text-center">
              <Bot className="size-6 text-foreground-icon-tertiary" aria-hidden />
              <p className="text-body-2-medium text-text-secondary">{t("subagents.emptyTitle")}</p>
              <p className="max-w-sm text-caption-1-regular text-text-tertiary">{t("subagents.emptyBody")}</p>
            </div>
          ) : (
            lanes.map((lane) => (
              <SubagentLaneRow
                key={lane.key}
                lane={lane}
                selectedKey={selectedKey}
                onSelectStep={select}
                onOpenSession={openSession}
              />
            ))
          )}
        </div>
      </div>
      {selection && (
        <SubagentDetailDrawer
          lane={selection.lane}
          step={selection.step}
          onClose={() => select(null)}
          onOpenSession={() => openSession(selection.lane)}
        />
      )}
    </div>
  );
}
