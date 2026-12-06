import { useMemo } from "react";
import { useShallow } from "zustand/react/shallow";
import { useChatStore } from "@/features/chat/store";
import { buildSubagentLanes, type SubagentLane } from "./overview";

/** Real-time subagent lanes across every open session tab. Re-derives on
 *  any `bySession`/`openTabs` change — the same cost tier as the
 *  per-session run-status pill, just aggregated across every open tab
 *  instead of only the focused one. Only mounted while the workbench tab
 *  is open, so this never runs when nobody is looking at it. */
export function useSubagentLanes(): SubagentLane[] {
  const { openTabs, bySession } = useChatStore(
    useShallow((s) => ({ openTabs: s.openTabs, bySession: s.bySession })),
  );
  return useMemo(() => buildSubagentLanes(openTabs, bySession), [openTabs, bySession]);
}
