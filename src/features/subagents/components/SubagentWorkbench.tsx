"use client";

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import X from "lucide-react/dist/esm/icons/x";
import Bot from "lucide-react/dist/esm/icons/bot";
import { Button } from "@/components/base/buttons/button";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { useChatStore } from "@/features/chat/store";
import { dismissCenterSurfaces } from "@/features/chat/center-surfaces";
import { useSubagentWorkbenchStore } from "../store";
import { useSubagentLanes } from "../use-subagent-lanes";
import { baseName, laneStepId, resolveSelection, subagentProgress, type SubagentLane } from "../overview";
import { SubagentStepDetails, SubagentStepLane } from "./SubagentSteps";
import { SwimlaneCanvas, type SwimlaneViewState } from "./SwimlaneCanvas";
import type { AgentTaskStep } from "@/features/chat/components/agent-task-steps";

/** One lane: the session's short label (workspace folder + engine) and a
 *  horizontally scrolling row of its subagent blocks, in dispatch order —
 *  the swimlane the user asked for: progress reads left→right per
 *  session, one row per conversation. */
const SubagentLaneRow = memo(function SubagentLaneRow({
  lane,
  selectedKey,
  onSelectStep,
  onOpenSession,
  viewState,
}: {
  lane: SubagentLane;
  selectedKey: string | null;
  onSelectStep: (id: string) => void;
  onOpenSession: (lane: SubagentLane) => void;
  viewState: SwimlaneViewState;
}) {
  const { t } = useTranslation();
  const selectNode = useCallback((key: string | null) => onSelectStep(key ? laneStepId(lane.key, key) : ""), [onSelectStep, lane.key]);
  const { done, total } = subagentProgress(lane.steps);
  const selectedStep = lane.steps.find((step) => laneStepId(lane.key, step.key) === selectedKey);
  // 跟页签条同一套标题规则（customTitle || title || 新对话）：同一个项目
  // 开了多个对话时，光靠文件夹名 + 引擎名分不清是哪一个（issue 6 回归）。
  const sessionLabel = lane.title ?? t("chat.newChat");
  return (
    <div className="flex min-w-0 shrink-0 flex-col gap-1.5 rounded-lg border border-border-button-default bg-background-primary-default p-2.5">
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
          {lane.graph
            ? t("subagents.summaryCounts", { active: lane.graph.activeCount, done: lane.graph.completedCount })
            : t("subagents.laneProgress", { done, total })}
        </span>
      </div>
      {lane.graph ? (
        <div className="overflow-hidden rounded-lg border border-separator-border bg-background-primary-default">
          <SwimlaneCanvas
            graph={lane.graph}
            selectedKey={selectedKey?.slice(lane.key.length + 2) ?? null}
            onSelectKey={selectNode}
            viewState={viewState}
            compact
          />
        </div>
      ) : (
        <SubagentStepLane
          steps={lane.steps}
          selectedKey={selectedStep?.key}
          onSelect={(key) => onSelectStep(laneStepId(lane.key, key))}
        />
      )}
    </div>
  );
});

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
  return (
    <aside className="flex max-h-[55%] min-w-0 flex-col gap-3 overflow-y-auto border-t border-separator-border p-4 @min-[40rem]:max-h-none @min-[40rem]:w-80 @min-[40rem]:shrink-0 @min-[40rem]:border-t-0 @min-[40rem]:border-l">
      <div className="flex items-center justify-between gap-2">
        <span className="text-caption-1-medium uppercase tracking-wide text-text-tertiary">
          {t("subagents.detailEyebrow")}
        </span>
        <Button size="xs" variant="ghost" iconOnly leadingIcon={X} aria-label={t("common.close")} onClick={onClose} />
      </div>
      <SubagentStepDetails step={step} />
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
interface WorkbenchViewState {
  scrollTop: number;
  lanes: Map<string, SwimlaneViewState>;
}

export const SubagentWorkbench = memo(function SubagentWorkbench({ visible = true }: { visible?: boolean }) {
  const viewState = useRef<WorkbenchViewState>({ scrollTop: 0, lanes: new Map() });
  return visible ? <VisibleWorkbench viewState={viewState.current} /> : null;
});

function VisibleWorkbench({ viewState }: { viewState: WorkbenchViewState }) {
  const { t } = useTranslation();
  const lanes = useSubagentLanes();
  const selectedKey = useSubagentWorkbenchStore((s) => s.selectedKey);
  const select = useSubagentWorkbenchStore((s) => s.select);
  const focusTab = useChatStore((s) => s.focusTab);

  const selection = resolveSelection(lanes, selectedKey);
  const laneListRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (laneListRef.current) laneListRef.current.scrollTop = viewState.scrollTop;
  }, [viewState]);
  const resolvedKey = selection ? selectedKey : null;
  useEffect(() => {
    if (!resolvedKey) return;
    laneListRef.current?.querySelector('[aria-pressed="true"]')?.scrollIntoView?.({
      block: "nearest",
      inline: "nearest",
    });
  }, [resolvedKey]);
  // 跟侧边栏点会话（handleThreadSelect）和系统通知一样，跳转前先让其他
  // 中心面清场——否则工作台自己的 active 一直是 true，对话面永远被挡住，
  // 页签高亮也停在 subagents:workbench 不会跳走。focusTab 本身支持
  // sessionId === null 的待发页签，这里不再额外设限。
  const openSession = useCallback((lane: SubagentLane) => {
    dismissCenterSurfaces();
    focusTab(lane.engine, lane.sessionId, lane.workspacePath);
  }, [focusTab]);
  const selectStep = useCallback((id: string) => select(id || null), [select]);

  // Keep the filter and scroll position while the workbench is covered.
  const laneViews = useMemo(() => lanes.map((lane) => viewState.lanes.get(lane.key) ?? {}), [lanes, viewState]);
  useLayoutEffect(() => {
    viewState.lanes = new Map(lanes.map((lane, index) => [lane.key, laneViews[index]]));
  }, [lanes, laneViews, viewState]);

  return (
    <div className="@container h-full min-h-0 w-full">
      <div className="flex h-full min-h-0 flex-col @min-[40rem]:flex-row">
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <header className="flex flex-wrap items-center gap-2 border-b border-separator-border px-4 py-3">
            <Bot className="size-4 text-foreground-icon-primary" aria-hidden />
            <h2 className="text-body-medium text-text-primary">{t("subagents.title")}</h2>
            <span className="text-caption-1-regular text-text-tertiary">{t("subagents.subtitle")}</span>
          </header>
          <div ref={laneListRef} onScroll={(e) => { viewState.scrollTop = e.currentTarget.scrollTop; }} className="flex min-h-0 flex-1 flex-col gap-2.5 overflow-y-auto p-4">
            {lanes.length === 0 ? (
              <div className="flex flex-1 flex-col items-center justify-center gap-1.5 text-center">
                <Bot className="size-6 text-foreground-icon-tertiary" aria-hidden />
                <p className="text-body-2-medium text-text-secondary">{t("subagents.emptyTitle")}</p>
                <p className="max-w-sm text-caption-1-regular text-text-tertiary">{t("subagents.emptyBody")}</p>
              </div>
            ) : (
              lanes.map((lane, index) => (
                <SubagentLaneRow
                  key={lane.key}
                  lane={lane}
                  selectedKey={selectedKey?.startsWith(lane.key + "::") ? selectedKey : null}
                  onSelectStep={selectStep}
                  viewState={laneViews[index]}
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
    </div>
  );
}
