import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import type { DshHostSectionState } from "./useDshHost";
import { DshConnectionCard } from "./DshConnectionCard";

it("commits DSH on Enter only once and never during composition", () => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  const dsh: Partial<DshHostSectionState> = {
    t: i18n.t, connOpen: true, host: "fixture", port: 3080, autoStart: false,
    commitHost: vi.fn(), commitPort: vi.fn(), start: vi.fn(), save: vi.fn(), dshBin: "/fixture/bin",
  };
  const container = document.createElement("div");
  document.body.appendChild(container);
  const root = createRoot(container);
  try {
    act(() => root.render(<DshConnectionCard dsh={dsh as DshHostSectionState} />));
    const host = container.querySelector("input")!;
    function enter(isComposing: boolean) {
      act(() => {
        host.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, isComposing }));
      });
    }
    act(() => host.focus());
    enter(true);
    expect(dsh.commitHost).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(host);
    enter(false);
    expect(dsh.commitHost).toHaveBeenCalledTimes(1);
    const clear = [...container.querySelectorAll("button")].find((button) => button.textContent === i18n.t("settings.dshClear"));
    act(() => clear!.click());
    expect(dsh.save).toHaveBeenCalledExactlyOnceWith({ dshBin: null });
    expect(dsh.start).not.toHaveBeenCalled();
  } finally {
    act(() => root.unmount());
    container.remove();
  }
});
