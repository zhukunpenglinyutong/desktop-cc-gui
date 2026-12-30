import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import { useChatStore } from "@/features/chat/store";
import { sessionKey } from "@/features/chat/store/persistence";
import { EMPTY_SESSION, historyBeforeTextGrowth } from "@/features/chat/store/stream";
import { useCoalescedValue } from "@/hooks/use-throttled";
import { RUN_HISTORY_REFRESH_MS } from "@/features/chat/components/use-run-history";
import type { Message } from "@/lib/ipc";
import { buildSubagentLanes, type SubagentLane } from "./overview";

type RunField = Message[] | boolean | number | undefined;

/** Only the visible workbench calls this hook. Project the open tabs'
 * run fields instead of subscribing to every session or draft change. */
export function useSubagentLanes(): SubagentLane[] {
  const openTabs = useChatStore((s) => s.openTabs);
  const keys = useMemo(
    () => openTabs.map((tab) => sessionKey(tab.engine, tab.sessionId, tab.workspacePath)),
    [openTabs],
  );
  const fields = useChatStore(useShallow((s) => {
    const snapshot: RunField[] = [];
    for (const key of keys) {
      const session = s.bySession[key] ?? EMPTY_SESSION;
      snapshot.push(
        session.streaming ? historyBeforeTextGrowth(session.messages) : session.messages,
        session.subagentHistory,
        session.streaming,
        session.observedTurn,
      );
    }
    return snapshot;
  }));
  // Starts and stops publish immediately, including the final assistant text.
  const runStates = useMemo(() => fields.filter((field) => !Array.isArray(field)).join(), [fields]);
  const source = useMemo(() => ({ keys, runStates }), [keys, runStates]);
  const coalesced = useCoalescedValue(fields, RUN_HISTORY_REFRESH_MS, Object.is, source);
  const sessions = useChatStore((s) => s.sessions);
  const sessionTitles = useMemo(() => {
    const titles: Record<string, string> = {};
    for (const s of sessions) {
      const title = s.customTitle || s.title;
      if (title) titles[`${s.engine}/${s.sessionId}`] = title;
    }
    return titles;
  }, [sessions]);

  return useMemo(() => {
    const inputs: Parameters<typeof buildSubagentLanes>[1] = {};
    keys.forEach((key, index) => {
      const offset = index * 4;
      inputs[key] = {
        messages: coalesced[offset] as Message[],
        subagentHistory: coalesced[offset + 1] as Message[],
        streaming: coalesced[offset + 2] as boolean,
        observedTurn: coalesced[offset + 3] as number | undefined,
      };
    });
    return buildSubagentLanes(openTabs, inputs, sessionTitles);
  }, [openTabs, keys, coalesced, sessionTitles]);
}
