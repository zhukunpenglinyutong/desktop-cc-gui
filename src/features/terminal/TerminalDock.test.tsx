import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { TerminalDock } from "./TerminalDock";
import { useTerminalStore } from "./store";

vi.mock("./TerminalView", () => ({
  TerminalView: ({ id }: { id: string }) => <div data-tab={id} />,
}));
vi.mock("@/lib/ipc", () => ({ ipc: { terminalClose: async () => {} } }));

let root: Root;
let container: HTMLElement;

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.useFakeTimers();
  useTerminalStore.setState({ open: true, height: 320, tabsByWorkspace: {}, activeByWorkspace: {} });
  container = document.createElement("div");
  root = createRoot(container);
  act(() => root.render(<StrictMode><TerminalDock workspacePath="/fixture" /></StrictMode>));
});

afterEach(() => {
  act(() => root.unmount());
  useTerminalStore.getState().removeWorkspace("/fixture");
  vi.useRealTimers();
});

function pointer(type: string, clientY: number, pointerId = 1) {
  const target = type === "pointerdown" ? container.querySelector('[role="separator"]')! : window;
  const event = new MouseEvent(type, { bubbles: true, button: 0, clientY });
  Object.defineProperty(event, "pointerId", { value: pointerId });
  target.dispatchEvent(event);
}

it("creates one tab for an empty workspace even with StrictMode effect replay", () => {
  expect(container.querySelectorAll('[role="tab"]')).toHaveLength(1);
  expect(container.querySelectorAll('[aria-selected="true"]')).toHaveLength(1);
});

it("keeps the current height when the drag handle is clicked without moving", () => {
  act(() => pointer("pointerdown", 100));
  act(() => pointer("pointerup", 100));
  expect(useTerminalStore.getState().height).toBe(320);
});

it("drops pending frames and pointer listeners when the panel closes mid-drag", () => {
  act(() => pointer("pointerdown", 100));
  act(() => pointer("pointermove", 60));
  act(() => useTerminalStore.getState().closePanel());
  act(() => {
    vi.advanceTimersByTime(20);
    pointer("pointermove", 40);
    pointer("pointerup", 40);
  });
  expect(useTerminalStore.getState().height).toBe(320);
});

it.each(["pointerup", "pointercancel"])("ignores a second touch and its %s during resize", (end) => {
  act(() => pointer("pointerdown", 100, 1));
  act(() => pointer("pointerdown", 200, 2));
  act(() => pointer("pointermove", 120, 2));
  act(() => pointer(end, 120, 2));
  expect(useTerminalStore.getState().height).toBe(320);

  act(() => pointer("pointermove", 60, 1));
  act(() => pointer("pointerup", 60, 1));
  expect(useTerminalStore.getState().height).toBe(360);

  act(() => pointer("pointerdown", 200, 2));
  act(() => pointer("pointermove", 220, 2));
  act(() => pointer("pointerup", 220, 2));
  expect(useTerminalStore.getState().height).toBe(340);
});
