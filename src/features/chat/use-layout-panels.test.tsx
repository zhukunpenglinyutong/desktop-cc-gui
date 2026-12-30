import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it } from "vitest";
import { useLayoutPanels } from "./use-layout-panels";

function Layout() {
  const ui = useLayoutPanels();
  return (
    <>
      <aside ref={ui.sidebarRef} style={{ width: ui.sidebarWidth }} />
      <div id="sidebar" ref={ui.sidebarResizerRef} onPointerDown={ui.handleResizeStart("sidebar")} />
      <div id="header" ref={ui.panelHeaderRef} style={{ width: ui.panelWidth }} />
      <div id="panel" ref={ui.panelRef} style={{ width: ui.panelWidth }} onPointerDown={ui.handleResizeStart("panel")} />
    </>
  );
}

it("clamps both drag directions, writes only on release and unbinds after cancellation", () => {
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const container = document.createElement("div");
  const root = createRoot(container);
  const sidebarKey = "ccgui-next.sidebarWidth";
  const panelKey = "ccgui-next.panelWidth";
  const el = (selector: string) => container.querySelector<HTMLElement>(selector)!;
  function point(target: EventTarget, event: string, x: number) {
    act(() => {
      target.dispatchEvent(new MouseEvent(event, { clientX: x, button: 0, bubbles: true }));
    });
  }
  try {
    act(() => root.render(<Layout />));
    point(el("#sidebar"), "pointerdown", 100);
    point(window, "pointermove", 1000);
    expect(el("aside").style.width).toBe("480px");
    expect(el("#sidebar").style.left).toBe("480px");
    expect(localStorage.getItem(sidebarKey)).toBeNull();
    point(window, "pointerup", 1000);
    expect(localStorage.getItem(sidebarKey)).toBe("480");

    point(el("#panel"), "pointerdown", 500);
    point(window, "pointermove", 400);
    expect(el("#header").style.width).toBe("400px");
    point(window, "pointermove", 0);
    expect(el("#panel").style.width).toBe("560px");
    expect(localStorage.getItem(panelKey)).toBeNull();
    point(window, "pointercancel", 0);
    point(window, "pointermove", 500);
    expect(localStorage.getItem(panelKey)).toBe("560");
    expect(el("#header").style.width).toBe("560px");
  } finally {
    act(() => root.unmount());
    localStorage.removeItem(sidebarKey);
    localStorage.removeItem(panelKey);
  }
});
