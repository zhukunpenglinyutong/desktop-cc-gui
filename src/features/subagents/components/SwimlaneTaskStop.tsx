import { useCallback, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useChatStore } from "@/features/chat/store";
import { sessionKey, type ActiveSession } from "@/features/chat/store/persistence";
import { ipc } from "@/lib/ipc";

type StopState = { scope: string; key: string; status: "pending" | "sent" | "failed" };

export function useSwimlaneTaskStop(target: ActiveSession | undefined, allowOpenTab = false) {
  const scope = target && sessionKey(target.engine, target.sessionId, target.workspacePath);
  const [state, setState] = useState<StopState>();
  const inFlight = useRef(false);

  const request = useCallback(async (key: string, nativeTaskId?: string) => {
    if (!target || !scope || inFlight.current) return;
    inFlight.current = true;
    setState({ scope, key, status: "pending" });
    let accepted = false;
    try {
      const chat = useChatStore.getState();
      const matchesScope = (session: ActiveSession) =>
        sessionKey(session.engine, session.sessionId, session.workspacePath) === scope;
      if ((chat.active && matchesScope(chat.active)) || (allowOpenTab && chat.openTabs.some(matchesScope))) {
        if (nativeTaskId && target.engine === "claude" && target.sessionId) {
          await ipc.controlClaudeTask(target.sessionId, nativeTaskId, true);
          accepted = true;
        } else if (chat.bySession[scope]?.streaming || chat.streamingByKey[scope]) {
          await chat.interrupt(target);
          accepted = true;
        } else if (target.sessionId) {
          // The native registry also owns parked CLI processes (e.g. Claude).
          accepted = await ipc.interruptSession(target.sessionId);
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

export function SwimlaneStopButton({ nodeKey, nativeTaskId, stop }: {
  nodeKey: string;
  nativeTaskId?: string;
  stop: SwimlaneTaskStop;
}) {
  const { t } = useTranslation();
  return (
    <button
      type="button"
      title={t(nativeTaskId ? "subagents.stopAction" : "subagents.stopScope")}
      disabled={stop.pending || (stop.state?.key === nodeKey && stop.state.status === "sent")}
      onClick={() => void stop.request(nodeKey, nativeTaskId)}
      className="inline-flex min-h-6 shrink-0 cursor-pointer items-center gap-1.5 rounded-full border border-separator-border bg-background-secondary-default px-2 text-caption-1-medium text-text-secondary outline-none hover:bg-background-tertiary-error hover:text-text-error-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring disabled:cursor-default disabled:opacity-50"
    >
      <span aria-hidden>■</span>{t(nativeTaskId ? "subagents.stopAction" : "subagents.stopSessionAction")}
    </button>
  );
}
