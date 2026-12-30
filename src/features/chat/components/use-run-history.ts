import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import { useCoalescedValue } from "@/hooks/use-throttled";
import { useChatStore } from "../store";
import { EMPTY_SESSION, historyBeforeTextGrowth } from "../store/stream";
import { sameSummaryHistory } from "./agent-task-steps";

export const RUN_HISTORY_REFRESH_MS = 250;

export function useRunHistory(key: string | undefined) {
  const [liveMessages, liveSubagentHistory, streaming, observedTurn] = useChatStore(useShallow((state) => {
    const session = (key ? state.bySession[key] : undefined) ?? EMPTY_SESSION;
    return [
      session.streaming ? historyBeforeTextGrowth(session.messages) : session.messages,
      session.subagentHistory ?? EMPTY_SESSION.subagentHistory,
      session.streaming,
      session.observedTurn,
    ] as const;
  }));
  // On settle, use the committed timestamps for the completed turn's duration.
  const equal = streaming ? sameSummaryHistory : Object.is;
  const source = useMemo(() => ({ key, streaming, observedTurn }), [key, streaming, observedTurn]);
  const messages = useCoalescedValue(liveMessages, RUN_HISTORY_REFRESH_MS, equal, source);
  const subagentHistory = useCoalescedValue(liveSubagentHistory, RUN_HISTORY_REFRESH_MS, equal, source);
  return { messages, subagentHistory, streaming, observedTurn: streaming ? observedTurn : undefined };
}
