import { memo, useCallback, useMemo, useSyncExternalStore } from "react";
import { type StreamReveal, createVisiblePrefixReader } from "./stream-reveal";

/** Subscribe to the reveal cursor for one text range. The server-render /
 * remount fallback shows everything: history must never animate in. */
export function useRevealedText(controller: StreamReveal, start: number, text: string) {
  const length = text.length;
  const subscribe = useCallback((notify: () => void) => controller.subscribe(start, length, notify), [controller, start, length]);
  const snapshot = useCallback(() => controller.read(start, length), [controller, start, length]);
  const count = useSyncExternalStore(subscribe, snapshot, () => length);
  const prefix = useMemo(() => createVisiblePrefixReader(text), [text]);
  return prefix(count);
}

/** Only the text runs crossing the reveal cursor rerender each frame.
 * Markdown parsing, code highlighting and the timeline stay out of this loop.
 */
export const RevealText = memo(function RevealText({ controller, start, children }: {
  controller: StreamReveal;
  start: number;
  children: string;
}) {
  const text = useRevealedText(controller, start, children);
  return <span>{text}</span>;
});
