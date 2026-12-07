"use client";

import { memo, useCallback, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import Workflow from "lucide-react/dist/esm/icons/workflow";
import { useChatStore } from "@/features/chat/store";
import { sessionKey, type ActiveSession } from "@/features/chat/store/persistence";
import { useRunHistory } from "@/features/chat/components/use-run-history";
import { deriveSessionRunGraph } from "@/features/chat/components/agent-task-steps";
import { ipc } from "@/lib/ipc";
import { requestOpenChangesPanel } from "@/features/git/store";
import { laneStepId } from "../overview";
import { useSubagentWorkbenchStore } from "../store";
import { SwimlaneCanvas, type SwimlaneViewState } from "./SwimlaneCanvas";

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
  const { messages, subagentHistory, streaming } = useRunHistory(scope);
  const graph = useMemo(
    () => deriveSessionRunGraph(messages, subagentHistory, streaming, target.engine),
    [messages, subagentHistory, streaming, target.engine],
  );
  const prefix = laneStepId(scope, "");
  const selected = useSubagentWorkbenchStore((state) =>
    state.selectedKey?.startsWith(prefix) ? state.selectedKey.slice(prefix.length) : null,
  );
  const select = useCallback((key: string | null) => {
    useSubagentWorkbenchStore.getState().select(key ? laneStepId(scope, key) : null);
  }, [scope]);
  const openChanges = useCallback((path?: string) => {
    requestOpenChangesPanel(path ? { workspacePath: target.workspacePath, path } : undefined);
  }, [target.workspacePath]);

  const stopTask = useCallback(async (nativeTaskId?: string) => {
    const state = useChatStore.getState();
    const active = state.active;
    if (!active || sessionKey(active.engine, active.sessionId, active.workspacePath) !== scope) return false;
    if (nativeTaskId && active.engine === "claude" && active.sessionId) {
      await ipc.controlClaudeTask(active.sessionId, nativeTaskId, true);
      return true;
    }
    if (state.bySession[scope]?.streaming || state.streamingByKey[scope]) {
      await state.interrupt(active);
      return true;
    }
    // The native registry also owns parked CLI processes (e.g. Claude).
    // A transcript task id is not a native process handle.
    return active.sessionId ? ipc.interruptSession(active.sessionId) : false;
  }, [scope]);
  const readTaskOutput = useCallback(async (taskId: string) => {
    if (target.engine !== "claude" || !target.sessionId) return undefined;
    const response = await ipc.controlClaudeTask(target.sessionId, taskId, false);
    return response?.output;
  }, [target.engine, target.sessionId]);

  if (!graph.phases.length && !graph.subagents.length && !graph.backgroundTasks.length) {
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
      <SwimlaneCanvas
        graph={graph}
        selectedKey={selected}
        onSelectKey={select}
        onStopTask={stopTask}
        readTaskOutput={readTaskOutput}
        onOpenChanges={openChanges}
        viewState={viewState}
        overlayDetails
        compact
      />
    </div>
  );
}
