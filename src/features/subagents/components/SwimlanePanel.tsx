"use client";

import { memo, useCallback, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import Workflow from "lucide-react/dist/esm/icons/workflow";
import { useChatStore } from "@/features/chat/store";
import { sessionKey, type ActiveSession } from "@/features/chat/store/persistence";
import { useRunHistory } from "@/features/chat/components/use-run-history";
import {
  currentTurnMessages, deriveRunTodos, deriveSessionRunGraph, parseTimestampMs,
} from "@/features/chat/components/agent-task-steps";
import { openSubagentWorkbench } from "@/features/chat/center-surfaces";
import { requestOpenChangesPanel } from "@/features/git/store";
import { AGENT_STATUS_ROLE } from "@/lib/message-roles";
import { laneStepId } from "../overview";
import { useSubagentWorkbenchStore } from "../store";
import { RunProgress } from "./RunProgress";
import { SwimlaneCanvas } from "./SwimlaneCanvas";
import { SwimlaneInspectorFrame } from "./SwimlaneInspector";
import { useSwimlaneTaskStop } from "./SwimlaneTaskStop";
import { selectSwimlaneNode, type SwimlaneViewState } from "./swimlane-node";

export const SwimlanePanel = memo(function SwimlanePanel({
  workspacePath,
  visible = true,
}: { workspacePath: string; visible?: boolean }) {
  const active = useChatStore((state) => state.active);
  const view = useRef<{ key: string; state: SwimlaneViewState }>();
  const target = active ?? { engine: "claude", sessionId: null, workspacePath };
  const key = sessionKey(target.engine, target.sessionId, target.workspacePath);
  if (view.current?.key !== key) view.current = { key, state: {} };
  if (!visible) return null;
  return <SessionSwimlane key={key} target={target} scope={key} viewState={view.current.state} />;
});

function SessionSwimlane({ target, scope, viewState }: {
  target: ActiveSession;
  scope: string;
  viewState: SwimlaneViewState;
}) {
  const { t } = useTranslation();
  const { messages, subagentHistory, streaming, observedTurn } = useRunHistory(scope);
  const turnStartedAt = useChatStore((state) => state.bySession[scope]?.turnStartedAt);
  const todos = useMemo(() => deriveRunTodos(messages, subagentHistory, observedTurn), [messages, subagentHistory, observedTurn]);
  const turn = currentTurnMessages(messages, observedTurn);
  const startedAtMs = parseTimestampMs(turn[0]?.ts) ?? turnStartedAt ?? parseTimestampMs(turn.find((row) => row.ts)?.ts);
  const durationMs = turn.findLast((row) => row.durationMs != null)?.durationMs;
  const endedAtMs = startedAtMs !== undefined && durationMs != null
    ? startedAtMs + durationMs : parseTimestampMs(turn.findLast((row) => row.role !== AGENT_STATUS_ROLE && row.ts)?.ts);
  const graph = useMemo(
    () => deriveSessionRunGraph(messages, subagentHistory, streaming, target.engine, observedTurn),
    [messages, subagentHistory, streaming, target.engine, observedTurn],
  );
  const prefix = laneStepId(scope, "");
  const selectedKey = useSubagentWorkbenchStore((state) =>
    state.selectedKey?.startsWith(prefix) ? state.selectedKey.slice(prefix.length) : null,
  );
  const workbenchActive = useSubagentWorkbenchStore((state) => state.active);
  const selected = useMemo(() => selectSwimlaneNode(graph, selectedKey, t), [graph, selectedKey, t]);
  const stop = useSwimlaneTaskStop(target);
  const select = useCallback((key: string | null) => {
    viewState.detailScrollTop = 0;
    useSubagentWorkbenchStore.getState().select(key ? laneStepId(scope, key) : null);
  }, [scope, viewState]);
  const openChanges = useCallback((path?: string) => {
    requestOpenChangesPanel(path ? { workspacePath: target.workspacePath, path } : undefined);
  }, [target.workspacePath]);

  const hasWorkbenchLane = graph.subagents.length > 0 || graph.backgroundTasks.length > 0;
  if (!graph.phases.length && !hasWorkbenchLane && !todos.length) {
    return (
      <div className="flex h-full flex-col items-center justify-center gap-2 px-6 text-center">
        <span className="flex size-9 items-center justify-center rounded-xl border border-border-button-default bg-background-secondary-default text-foreground-icon-tertiary">
          <Workflow className="size-4" aria-hidden />
        </span>
        <p className="text-body-2-medium text-text-secondary">{t("subagents.panelEmptyTitle")}</p>
        <p className="max-w-xs text-caption-1-regular text-text-tertiary">{t("subagents.panelEmptyBody")}</p>
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 flex-col bg-background-primary-default" data-testid="swimlane-panel">
      <SwimlaneInspectorFrame
        suspended={workbenchActive}
        onClose={() => select(null)}
        inspector={selected ? {
          node: selected,
          target,
          viewState,
          stop,
          onOpenChanges: openChanges,
          onOpenWorkbench: hasWorkbenchLane ? () => openSubagentWorkbench(laneStepId(scope, selected.key)) : undefined,
        } : undefined}
      >
        <SwimlaneCanvas
          graph={graph}
          selected={selected}
          onSelectKey={select}
          stop={stop}
          viewState={viewState}
          summary={
            <RunProgress
              graph={graph}
              todos={todos}
              streaming={streaming}
              startedAtMs={startedAtMs}
              endedAtMs={endedAtMs}
              onSelectKey={select}
            />
          }
          compact
        />
      </SwimlaneInspectorFrame>
    </div>
  );
}
