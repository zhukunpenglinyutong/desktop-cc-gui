import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import { useChatStore } from "@/features/chat/store";
import { useCoalescedValue } from "@/hooks/use-throttled";
import { buildSubagentLanes, type SubagentLane } from "./overview";

/** Lanes do not need per-token cadence: a session-wide fold re-read on
 *  every stream flush, across every open tab, is pure churn for a swimlane
 *  view nobody reads at that resolution. Same tier as the composer's
 *  run-status pill (`RunStatusStrip`'s `STRIP_REFRESH_MS`). */
const LANES_REFRESH_MS = 250;

/** Real-time subagent lanes across every open session tab. The workbench
 *  stays mounted while its tab is merely open (not necessarily in view —
 *  the keep-alive pattern shared with the other center-tab workbenches),
 *  so this keeps recomputing while another surface covers it; the
 *  coalescing below is what keeps that affordable, not non-mounting. */
export function useSubagentLanes(): SubagentLane[] {
  const { openTabs, bySession } = useChatStore(
    useShallow((s) => ({ openTabs: s.openTabs, bySession: s.bySession })),
  );
  const sessions = useChatStore((s) => s.sessions);
  const sessionTitles = useMemo(() => {
    const titles: Record<string, string> = {};
    for (const s of sessions) {
      const title = s.customTitle || s.title;
      if (title) titles[`${s.engine}/${s.sessionId}`] = title;
    }
    return titles;
  }, [sessions]);
  const coalescedBySession = useCoalescedValue(bySession, LANES_REFRESH_MS);
  return useMemo(
    () => buildSubagentLanes(openTabs, coalescedBySession, sessionTitles),
    [openTabs, coalescedBySession, sessionTitles],
  );
}
