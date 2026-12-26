"use client";

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import Bot from "lucide-react/dist/esm/icons/bot";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { CLI_DISPLAY_NAMES } from "@/components/foundations/icons/engine-brands";
import { useChatStore } from "@/features/chat/store";
import { dismissCenterSurfaces } from "@/features/chat/center-surfaces";
import { requestOpenChangesPanel } from "@/features/git/store";
import { useSubagentWorkbenchStore } from "../store";
import { useSubagentLanes } from "../use-subagent-lanes";
import { baseName, laneStepId, resolveSelection, type SubagentLane } from "../overview";
import { SwimlaneCanvas } from "./SwimlaneCanvas";
import { SwimlaneInspectorFrame } from "./SwimlaneInspector";
import { useSwimlaneTaskStop } from "./SwimlaneTaskStop";
import { selectSwimlaneNode, type SwimlaneSelection, type SwimlaneViewState } from "./swimlane-node";

/** One card per open conversation with its own filter and scroll position. */
const SubagentLaneRow = memo(function SubagentLaneRow({
  lane,
  selected,
  onSelectStep,
  onOpenSession,
  viewState,
}: {
  lane: SubagentLane;
  selected: SwimlaneSelection | null;
  onSelectStep: (id: string) => void;
  onOpenSession: (lane: SubagentLane) => void;
  viewState: SwimlaneViewState;
}) {
  const { t } = useTranslation();
  const selectNode = useCallback((key: string | null) => {
    viewState.detailScrollTop = 0;
    onSelectStep(key ? laneStepId(lane.key, key) : "");
  }, [onSelectStep, lane.key, viewState]);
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
          {t("subagents.summaryCounts", { active: lane.graph.activeCount, done: lane.graph.completedCount })}
        </span>
      </div>
      <div className="overflow-hidden rounded-lg border border-separator-border bg-background-primary-default">
        <SwimlaneCanvas
          graph={lane.graph}
          selected={selected}
          onSelectKey={selectNode}
          viewState={viewState}
          compact
        />
      </div>
    </div>
  );
});

interface WorkbenchViewState {
  scrollTop: number;
  lanes: Map<string, SwimlaneViewState>;
}

/** Real-time activity for open sessions. Hidden tabs retain scroll and filters. */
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

  const selection = useMemo(() => resolveSelection(lanes, selectedKey), [lanes, selectedKey]);
  const selectedLane = selection?.lane;
  const node = useMemo(() => selection
    ? selectSwimlaneNode(selection.lane.graph, selection.step.key, t) : null, [selection, t]);
  const stop = useSwimlaneTaskStop(selectedLane, true);
  const laneListRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (laneListRef.current) laneListRef.current.scrollTop = viewState.scrollTop;
  }, [viewState]);
  const resolvedKey = node ? selectedKey : null;
  useEffect(() => {
    if (!resolvedKey) return;
    laneListRef.current?.querySelector('[data-swimlane-node][aria-pressed="true"]')?.scrollIntoView?.({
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

  const detailView = selectedLane ? laneViews[lanes.indexOf(selectedLane)] : undefined;
  return (
    <div className="flex h-full min-h-0 w-full flex-col">
      <SwimlaneInspectorFrame
        onClose={() => {
          if (detailView) detailView.detailScrollTop = 0;
          select(null);
        }}
        inspector={node && selectedLane && detailView ? {
          node,
          target: selectedLane,
          viewState: detailView,
          stop,
          onOpenChanges: (path) => {
            openSession(selectedLane);
            requestOpenChangesPanel(path ? { workspacePath: selectedLane.workspacePath, path } : undefined);
          },
        } : undefined}
      >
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
                selected={lane === selectedLane ? node : null}
                onSelectStep={selectStep}
                viewState={laneViews[index]}
                onOpenSession={openSession}
              />
            ))
          )}
        </div>
      </SwimlaneInspectorFrame>
    </div>
  );
}
