import { act, type Ref } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { ChatSidebarFrame } from "./ChatSidebarFrame";
import { ChatSidePanel } from "./ChatSidePanel";
import { useLayoutPanels } from "./use-layout-panels";

// Keep both real separators and the hook. The panel contents need no native services.
vi.mock("@/components/application/ai-chat/ai-chat-sidebar", () => ({
  AiChatSidebar: ({ width, rootRef }: { width: number; rootRef: Ref<HTMLElement> }) =>
    <aside ref={rootRef} style={{ width }} />,
}));
vi.mock("./ChatActiveMonitor", () => ({ ChatActiveMonitor: () => null }));
vi.mock("./panel-tabs", () => ({ ChangesTab: () => null }));
vi.mock("./use-panel-tabs", () => ({
  resolveActivePanelTab: () => undefined,
  useSortedPanelTabs: () => [],
}));
vi.mock("@/features/plugins/boundary/PluginBoundary", () => ({ PluginBoundary: vi.fn() }));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
const sidebarKey = "ccgui-next.sidebarWidth";
const panelKey = "ccgui-next.panelWidth";
const noop = () => {};

function Layout({ overlay = false, collapsed = false }) {
  const layout = useLayoutPanels({ narrowPanel: overlay, isWeb: overlay });
  return (
    <>
      <ChatSidebarFrame
        active={null}
        collapsed={collapsed}
        width={layout.sidebarWidth}
        dragging={layout.dragging}
        sidebarRef={layout.sidebarRef}
        resizerRef={layout.sidebarResizerRef}
        resizeRange={layout.sidebarRange}
        onResizeStart={layout.handleResizeStart("sidebar")}
        onResizeKeyDown={layout.handleResizeKeyDown("sidebar")}
        repos={[]} archivedRepos={[]}
        onClose={noop} onThreadSelect={noop} onThreadAction={noop} onCopyThreadId={noop}
        onAddWorkspace={noop} onRemoveWorkspace={noop} onWorkspaceAlias={noop}
        onSetWorkspaceArchived={noop} onSetWorkspacePinned={noop}
        onNewWorktree={noop} onDeleteWorktree={noop} onNewSessionInWorkspace={noop}
        onNewSession={noop} onReorderWorkspaces={noop} onDropWorkspaceToSection={noop}
        onCreateGroup={() => null}
      />
      <div id="header" ref={layout.panelHeaderRef} style={{ width: layout.panelWidth }} />
      <div id="row" ref={layout.centerRowRef}>
        <ChatSidePanel
          active={{ engine: "codex", sessionId: null, workspacePath: "/fixture" }}
          panelRef={layout.panelRef}
          panelWidth={layout.panelWidth}
          panelCollapsed={collapsed}
          dragging={layout.dragging}
          panelTab={layout.panelTab}
          overlay={layout.panelOverlay}
          resizeRange={layout.panelRange}
          onResizeStart={layout.handleResizeStart("panel")}
          onResizeKeyDown={layout.handleResizeKeyDown("panel")}
        />
      </div>
    </>
  );
}

describe("chat dividers", () => {
  let container: HTMLDivElement;
  let root: Root;
  let measure: () => void;

  beforeEach(() => {
    localStorage.clear();
    vi.stubGlobal("matchMedia", () => ({ matches: false }));
    vi.stubGlobal("ResizeObserver", class {
      constructor(callback: () => void) { measure = callback; }
      observe() {}
      disconnect() {}
    });
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
    localStorage.clear();
  });

  function render(overlay = false, collapsed = false) {
    act(() => root.render(<MemoryRouter><Layout overlay={overlay} collapsed={collapsed} /></MemoryRouter>));
    return container.querySelectorAll<HTMLDivElement>('[role="separator"]');
  }

  function measureRow(width: number) {
    const row = container.querySelector("#row")!;
    const sidebar = container.querySelector("aside")!;
    row.getBoundingClientRect = () => new DOMRect(0, 0, width, 600);
    sidebar.getBoundingClientRect = () => new DOMRect(0, 0, parseFloat(sidebar.style.width), 600);
    act(() => measure());
  }

  function key(element: HTMLElement, key: string) {
    const event = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, key });
    act(() => { element.dispatchEvent(event); });
    return event.defaultPrevented;
  }

  function pointer(target: EventTarget, type: string, clientX: number, pointerId = 1) {
    const event = new MouseEvent(type, { bubbles: true, cancelable: true, clientX });
    Object.defineProperty(event, "pointerId", { value: pointerId });
    act(() => { target.dispatchEvent(event); });
  }

  function expectRange(element: HTMLElement, min: number, value: number, max: number) {
    expect(["min", "now", "max"].map((name) => element.getAttribute(`aria-value${name}`)))
      .toEqual([String(min), String(value), String(max)]);
  }

  it("exposes named keyboard stops only while expanded and moves both edges by 16px", () => {
    const [sidebar, panel] = render();
    for (const divider of [sidebar, panel]) {
      expect(divider.tabIndex).toBe(0);
      expect(divider.getAttribute("aria-label")).toBeTruthy();
      expect(divider.getAttribute("aria-orientation")).toBe("vertical");
      expect(divider.firstElementChild!.classList).toContain("group-focus-visible:opacity-100");
      divider.focus();
      expect(document.activeElement).toBe(divider);
      expect(key(divider, "ArrowUp")).toBe(false);
    }
    expectRange(sidebar, 200, 228, 480);
    expectRange(panel, 300, 300, 560);
    expect(key(sidebar, "ArrowRight")).toBe(true);
    expect(key(panel, "ArrowLeft")).toBe(true);
    expectRange(sidebar, 200, 244, 480);
    expectRange(panel, 300, 316, 560);
    expect(sidebar.style.left).toBe("244px");
    expect(panel.parentElement!.style.width).toBe("316px");
    expect(localStorage.getItem(sidebarKey)).toBe("244");
    expect(localStorage.getItem(panelKey)).toBe("316");
    key(sidebar, "ArrowLeft");
    key(panel, "ArrowRight");
    expectRange(sidebar, 200, 228, 480);
    expectRange(panel, 300, 300, 560);
    expect(render(false, true)).toHaveLength(0);
  });

  it("uses the displayed panel width, preserving the preference across a forced clamp", () => {
    localStorage.setItem(panelKey, "520");
    const [, panel] = render();
    measureRow(600);
    expectRange(panel, 280, 280, 280);
    key(panel, "ArrowRight");
    pointer(panel, "pointerdown", 500);
    pointer(window, "pointermove", 600);
    pointer(window, "pointerup", 600);
    expect(localStorage.getItem(panelKey)).toBe("520");
    measureRow(900);
    expectRange(panel, 300, 520, 560);
    measureRow(700);
    expectRange(panel, 300, 380, 380);
    key(panel, "ArrowLeft");
    expect(localStorage.getItem(panelKey)).toBe("520");
    key(panel, "ArrowRight");
    expectRange(panel, 300, 364, 380);
    expect(localStorage.getItem(panelKey)).toBe("364");
  });

  it("previews the overlay edge and header live and persists only on matching release", () => {
    localStorage.setItem(panelKey, "560");
    const [, panel] = render(true);
    measureRow(420);
    expectRange(panel, 300, 420, 420);
    pointer(panel, "pointerdown", 100);
    pointer(window, "pointermove", 116);
    expectRange(panel, 300, 404, 420);
    expect(panel.parentElement!.style.width).toBe("404px");
    expect(container.querySelector<HTMLElement>("#header")!.style.width).toBe("404px");
    pointer(window, "pointerup", 116, 2);
    expect(localStorage.getItem(panelKey)).toBe("560");
    pointer(window, "pointerup", 116);
    expect(localStorage.getItem(panelKey)).toBe("404");
    key(panel, "ArrowLeft");
    expectRange(panel, 300, 420, 420);
  });

  it("releases the divider and rolls back on window blur even if pointerup is lost", () => {
    const [sidebar] = render();
    pointer(sidebar, "pointerdown", 228);
    pointer(window, "pointermove", 340);
    act(() => { window.dispatchEvent(new Event("blur")); });
    expectRange(sidebar, 200, 228, 480);
    pointer(window, "pointerup", 340);
    key(sidebar, "ArrowRight");
    expectRange(sidebar, 200, 244, 480);
  });

  it("releases a drag if collapsing the panel removes the separator before pointerup", () => {
    const [, panel] = render();
    pointer(panel, "pointerdown", 500);
    pointer(window, "pointermove", 420);
    render(false, true);
    const [, reopened] = render();
    key(reopened, "ArrowLeft");
    expectRange(reopened, 300, 316, 560);
    pointer(window, "pointerup", 420);
    expect(localStorage.getItem(panelKey)).toBe("316");
  });

  it("keeps the live preview through a change of available width", () => {
    const [, panel] = render();
    measureRow(790);
    pointer(panel, "pointerdown", 500);
    pointer(window, "pointermove", 420);
    measureRow(680);
    expectRange(panel, 300, 360, 360);
    pointer(window, "pointerup", 420);
    expect(localStorage.getItem(panelKey)).toBe("360");
  });

  it("clamps the sidebar to its available space and rolls back a cancelled drag", () => {
    localStorage.setItem(sidebarKey, "440");
    const [sidebar] = render();
    measureRow(330);
    key(sidebar, "ArrowRight");
    expectRange(sidebar, 200, 450, 450);
    pointer(sidebar, "pointerdown", 450);
    pointer(window, "pointermove", 0);
    expectRange(sidebar, 200, 200, 450);
    expect(sidebar.style.left).toBe("200px");
    expect(container.querySelector("aside")!.style.width).toBe("200px");
    pointer(window, "pointercancel", 0);
    pointer(window, "pointerup", 0);
    expectRange(sidebar, 200, 450, 450);
    expect(sidebar.style.left).toBe("450px");
    expect(localStorage.getItem(sidebarKey)).toBe("450");
  });
});
