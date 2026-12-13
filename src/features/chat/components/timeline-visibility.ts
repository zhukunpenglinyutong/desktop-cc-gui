import { createContext, useContext } from "react";

/** The chat surface gates all split panes. Each timeline narrows visibility
 *  to its own active tab. Standalone renders default to visible. */
export const TimelineVisibleContext = createContext(true);

export function useTimelineVisible(): boolean {
  return useContext(TimelineVisibleContext);
}

export const ChatSurfaceVisibleContext = createContext(true);
