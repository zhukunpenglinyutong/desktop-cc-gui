import { useCallback, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useChatStore } from "@/features/chat/store";
import { sessionKey, type ActiveSession } from "@/features/chat/store/persistence";
import { ipc } from "@/lib/ipc";

type StopState = { scope: string; key: string; status: "pending" | "sent" | "failed" };

export function taskControlKey(key: string, id?: string, runId?: string, toolCallId?: string) {
  return JSON.stringify([key, id, runId, toolCallId]);
}

export function useSwimlaneTaskStop(target: ActiveSession | undefined, allowOpenTab = false) {
  const scope = target && sessionKey(target.engine, target.sessionId, target.workspacePath);
  const [state, setState] = useState<StopState>();
  const inFlight = useRef(false);

  const request = useCallback(async (
    nodeKey: string, nativeTaskId?: string, nativeTaskRunId?: string, wholeSession = false,
    nativeTaskRunAmbiguous = false, toolCallId?: string,
  ) => {
    if (!target || !scope || inFlight.current) return;
    const key = taskControlKey(nodeKey, nativeTaskId, nativeTaskRunId, toolCallId);
    inFlight.current = true;
    setState({ scope, key, status: "pending" });
    let accepted = false;
    try {
      const chat = useChatStore.getState();
      const matchesScope = (session: ActiveSession) =>
        sessionKey(session.engine, session.sessionId, session.workspacePath) === scope;
      if ((chat.active && matchesScope(chat.active)) || (allowOpenTab && chat.openTabs.some(matchesScope))) {
        // A lane stop is scoped to that exact native task. Falling back to a
        // session interrupt can terminate the foreground turn or a sibling.
        if (nativeTaskId && toolCallId && !nativeTaskRunAmbiguous && target.engine === "claude" && target.sessionId) {
          await ipc.controlClaudeTask(target.sessionId, nativeTaskId, true, nativeTaskRunId, toolCallId);
          accepted = true;
        } else if (wholeSession && chat.bySession[scope]?.streaming) {
          accepted = await chat.interrupt(target);
        }
      }
    } catch {
      // Show the failure in the inspector and allow the user to retry.
    } finally {
      inFlight.current = false;
      setState({ scope, key, status: accepted ? "sent" : "failed" });
    }
  }, [allowOpenTab, scope, target]);

  return {
    state: state?.scope === scope ? state : undefined,
    pending: state?.status === "pending",
    request,
  };
}

export type SwimlaneTaskStop = ReturnType<typeof useSwimlaneTaskStop>;

export function SwimlaneStopButton({ nodeKey, nativeTaskId, nativeTaskRunId, toolCallId, nativeTaskRunAmbiguous = false, stop, wholeSession = false }: {
  nodeKey: string;
  nativeTaskId?: string;
  nativeTaskRunId?: string;
  toolCallId?: string;
  nativeTaskRunAmbiguous?: boolean;
  stop: SwimlaneTaskStop;
  wholeSession?: boolean;
}) {
  const { t } = useTranslation();
  const canStopTask = nativeTaskId && toolCallId && !nativeTaskRunAmbiguous;
  const key = taskControlKey(nodeKey, nativeTaskId, nativeTaskRunId, toolCallId);
  return (
    <button
      type="button"
      title={t(wholeSession ? "subagents.stopScope" : canStopTask ? "subagents.stopAction" : "subagents.stopUnavailable")}
      disabled={(!canStopTask && !wholeSession) || stop.pending || (stop.state?.key === key && stop.state.status === "sent")}
      onClick={() => void stop.request(nodeKey, nativeTaskId, nativeTaskRunId, wholeSession, nativeTaskRunAmbiguous, toolCallId)}
      className="inline-flex min-h-6 shrink-0 cursor-pointer items-center gap-1.5 rounded-full border border-separator-border bg-background-secondary-default px-2 text-caption-1-medium text-text-secondary outline-none hover:bg-background-tertiary-error hover:text-text-error-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring disabled:cursor-default disabled:opacity-50"
    >
      <span aria-hidden>■</span>{t(wholeSession ? "subagents.stopSessionAction" : "subagents.stopAction")}
    </button>
  );
}
