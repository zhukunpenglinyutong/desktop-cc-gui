export const CHAT_MIN_WIDTH = 320;
export type ResizeTarget = "sidebar" | "panel";

export interface WidthRange {
  min: number;
  max: number;
}

export const WIDTH_LIMITS = {
  sidebar: { min: 200, max: 480 },
  panel: { min: 300, max: 560 },
} as const;

/** A short row can force a width below the stored minimum. In that case
 * the separator has one possible position until the window grows again. */
export function resizeRange(target: ResizeTarget, available: number): WidthRange {
  const limits = WIDTH_LIMITS[target];
  const max = Math.max(0, Math.min(limits.max, available));
  return { min: Math.min(limits.min, max), max };
}

export function clampWidth(width: number, { min, max }: WidthRange): number {
  return Math.min(max, Math.max(min, width));
}

export function resizedWidth(
  target: ResizeTarget,
  width: number,
  deltaX: number,
  range: WidthRange,
): number {
  return clampWidth(width + (target === "sidebar" ? deltaX : -deltaX), range);
}

export interface PanelLayoutInput {
  storedWidth: number;
  centerRowWidth: number;
  narrowPanel: boolean;
  isWeb: boolean;
}

export interface PanelLayout {
  panelWidth: number;
  range: WidthRange;
  overlay: boolean;
}

/**
 * A narrow remote browser gets the panel as an overlay: reserving a chat
 * column would make the panel itself narrower than its persisted width.
 * Native windows and wide web views keep the split layout and its chat floor.
 */
export function resolvePanelLayout({
  storedWidth,
  centerRowWidth,
  narrowPanel,
  isWeb,
}: PanelLayoutInput): PanelLayout {
  const overlay = isWeb && narrowPanel;
  const range = centerRowWidth > 0
    ? resizeRange("panel", centerRowWidth - (overlay ? 0 : CHAT_MIN_WIDTH))
    : WIDTH_LIMITS.panel;
  return { panelWidth: clampWidth(storedWidth, range), range, overlay };
}
