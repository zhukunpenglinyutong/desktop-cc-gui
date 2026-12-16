/** Last visible scroll offset of each open Markdown preview, keyed by path.
 *  A plain Map keeps scroll events out of React/Zustand state: remembering an
 *  offset must not re-render the preview. */
const positions = new Map<string, number>();

export function rememberPreviewScroll(path: string, top: number): void {
  if (Number.isFinite(top)) positions.set(path, Math.max(0, top));
}

export function recallPreviewScroll(path: string): number | undefined {
  return positions.get(path);
}

/** Drop a tab's offset when its preview is closed, reloaded, or its text changes. */
export function forgetPreviewScroll(path: string): void {
  positions.delete(path);
}
