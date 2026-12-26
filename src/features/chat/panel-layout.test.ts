import { describe, expect, it } from "vitest";
import { clampWidth, resizedWidth, resizeRange, resolvePanelLayout, WIDTH_LIMITS } from "./panel-layout";

describe("resolvePanelLayout", () => {
  it("lets a narrow remote panel use the full available row without clipping", () => {
    expect(
      resolvePanelLayout({
        storedWidth: 560,
        centerRowWidth: 420,
        narrowPanel: true,
        isWeb: true,
      }),
    ).toEqual({ panelWidth: 420, range: { min: 300, max: 420 }, overlay: true });
  });

  it("keeps the chat floor for the native split layout", () => {
    expect(
      resolvePanelLayout({
        storedWidth: 560,
        centerRowWidth: 600,
        narrowPanel: true,
        isWeb: false,
      }),
    ).toEqual({ panelWidth: 280, range: { min: 280, max: 280 }, overlay: false });
  });

  it("does not enable overlay mode for a wide remote viewport", () => {
    expect(
      resolvePanelLayout({
        storedWidth: 560,
        centerRowWidth: 1600,
        narrowPanel: false,
        isWeb: true,
      }),
    ).toEqual({ panelWidth: 560, range: { min: 300, max: 560 }, overlay: false });
  });

  it("uses the stored range before measurement and never reserves negative space", () => {
    const input = { storedWidth: 440, narrowPanel: false, isWeb: false };
    expect(resolvePanelLayout({ ...input, centerRowWidth: 0 })).toEqual({
      panelWidth: 440, range: { min: 300, max: 560 }, overlay: false,
    });
    expect(resolvePanelLayout({ ...input, centerRowWidth: 280 })).toEqual({
      panelWidth: 0, range: { min: 0, max: 0 }, overlay: false,
    });
  });
});

describe("divider limits", () => {
  it("maps horizontal motion to opposite width changes", () => {
    expect(resizedWidth("sidebar", 340, 16, WIDTH_LIMITS.sidebar)).toBe(356);
    expect(resizedWidth("panel", 340, 16, WIDTH_LIMITS.panel)).toBe(324);
  });

  it.each(["sidebar", "panel"] as const)("keeps the %s range valid at every available width", (target) => {
    const limits = WIDTH_LIMITS[target];
    for (const available of [-1, 0, limits.min - 1, limits.min, 385.5, limits.max, 900]) {
      const range = resizeRange(target, available);
      expect(range.max).toBe(Math.max(0, Math.min(available, limits.max)));
      expect(range.min).toBe(Math.min(range.max, limits.min));
      const start = clampWidth(360, range);
      for (const delta of [-1000, -16, 0, 16, 1000]) {
        const width = resizedWidth(target, start, delta, range);
        expect(width).toBeGreaterThanOrEqual(range.min);
        expect(width).toBeLessThanOrEqual(range.max);
        expect(clampWidth(width, range)).toBe(width);
      }
    }
  });
});
