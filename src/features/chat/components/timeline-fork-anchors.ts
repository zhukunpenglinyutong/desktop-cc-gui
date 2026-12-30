import type { Message } from "@/lib/ipc";
import type { TimelineRow } from "./timeline-rows";
import type { ForkAnchorTarget } from "./turn-anchors";
export type { ForkAnchorTarget } from "./turn-anchors";
export { resolveForkAnchor, resolveForkAnchors, resolvePreviousTurnAnchor, resolvePreviousTurnAnchors } from "./turn-anchors";
export function forkAnchorFor(
  row: TimelineRow,
  anchors: ReadonlyMap<Message, ForkAnchorTarget>,
): ForkAnchorTarget | null {
  return row.kind === "msg" ? (anchors.get(row.message) ?? null) : null;
}
