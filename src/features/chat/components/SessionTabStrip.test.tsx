import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { writeLaunchScripts } from "@/features/launch-script/launch-script";
import { runLaunchScript } from "@/features/launch-script/run";
import { readPinnedIds, writeCustomApps, writePinnedIds } from "@/features/open-app/open-app";
import type { TitlebarStyle } from "@/features/settings/titlebar";
import { ChatPanelHeader } from "../ChatPanelHeader";
import { SessionTabStrip } from "./SessionTabStrip";

const windows = vi.hoisted(() => ({ mode: "integrated" as TitlebarStyle }));
vi.mock("@/features/settings/titlebar", async (original) => ({
  ...await original<typeof import("@/features/settings/titlebar")>(),
  useTitlebarStyle: () => windows.mode,
}));
vi.mock("@/lib/platform", () => ({ IS_MAC: false, IS_WINDOWS: true, isWeb: false }));
vi.mock("@/lib/ipc", () => ({ ipc: {} }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ isMaximized: async () => false, onResized: async () => vi.fn() }),
}));
vi.mock("@/features/files/store", () => ({ useFilesStore: () => null }));
vi.mock("@/features/terminal/store", () => ({ useTerminalStore: () => false }));
vi.mock("@/features/launch-script/run", () => ({ runLaunchScript: vi.fn(async () => {}) }));
vi.mock("@/features/plugins/hub/PluginPanelTabIcon", () => ({ pluginPanelTabIcon: () => () => null }));
vi.mock("../use-panel-tabs", () => ({
  useSortedPanelTabs: () => [{ id: "plugin:test", label: () => "Plugin" }],
  resolveActivePanelTab: () => "plugin:test",
}));
vi.mock("../split/drag", () => ({ useOptionalSplitDrag: () => null }));
vi.mock("./TabStripContextMenu", () => ({ TabStripContextMenu: () => null }));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const workspace = "/workspace";
const scripts = [
  { id: "one", label: "Development with a very long label", script: "npm run dev" },
  { id: "two", label: "Tests with another very long label", script: "npm test" },
];

function button(label: string) {
  return document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
}

describe("Windows titlebar", () => {
  let host: HTMLDivElement;
  let root: Root;
  const observers = new Map<Element, () => void>();

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    windows.mode = "integrated";
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
    vi.stubGlobal("ResizeObserver", class {
      constructor(private callback: () => void) {}
      observe(element: Element) { observers.set(element, this.callback); }
      unobserve(element: Element) { observers.delete(element); }
      disconnect() {
        for (const [element, callback] of observers) {
          if (callback === this.callback) observers.delete(element);
        }
      }
    });
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    observers.clear();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  async function render(sidebarCollapsed = false, panelCollapsed = false) {
    await act(async () => root.render(
      <SessionTabStrip
        tabs={[]}
        activeKey={null}
        onSelect={vi.fn()}
        onClose={vi.fn()}
        closeLabel="关闭"
        trafficLightInset={sidebarCollapsed}
        actions={
          <ChatPanelHeader
            workspacePath={workspace}
            panelTab="plugin:test"
            onPanelTabChange={vi.fn()}
            panelCollapsed={panelCollapsed}
            onTogglePanelCollapsed={vi.fn()}
            panelWidth={300}
            panelHeaderRef={{ current: null }}
            dragging={null}
          />
        }
      />,
    ));
  }

  it.each(["integrated", "mac", "native"] as const)("places the correct controls in %s mode", async (mode) => {
    windows.mode = mode;
    await render(true);
    expect(host.querySelector("[data-tab-strip]")?.classList.contains("h-9")).toBe(true);
    expect(!!host.querySelector('img[alt="CC GUI"]')).toBe(mode === "integrated");
    expect(!!button("关闭")).toBe(mode !== "native");
    if (mode === "integrated") {
      expect(button("关闭")?.parentElement?.classList.contains("shrink-0")).toBe(true);
      expect(button("关闭")?.classList.contains("w-11")).toBe(true);
      expect(button("关闭")?.classList.contains("h-9")).toBe(true);
    }
    await render();
    expect(!!button("关闭")).toBe(mode === "integrated");
    expect(button("更多")).toBeTruthy();
    expect(button("收起侧边栏")).toBeTruthy();
    expect(button("Plugin")).toBeTruthy();
    await render(false, true);
    expect(button("Plugin")?.closest("[inert]")).toBeTruthy();
    expect(button("更多")?.closest("[inert]")).toBeNull();
  });

  it("moves long scripts and extra pins into More and restores them without losing an edit", async () => {
    writeLaunchScripts(workspace, scripts);
    writeCustomApps([{ id: "custom:test", label: "Extra", path: "/test", icon: null }]);
    writePinnedIds(["vscode", "cursor", "finder", "idea", "custom:test", "terminal", "launchScript"]);
    const pins = readPinnedIds();
    await render();

    // jsdom has no layout. Supply the boxes after flex/grid have reserved
    // the tab viewport, the three captions + divider, More and the toggle.
    const scriptRow = button("运行启动脚本")!.parentElement!;
    const pinRow = button("在 Extra 中打开")!.parentElement!;
    function resize(width: number) {
      let available = width - 480 - 96 - (3 * 44 + 9) - 40 - 38;
      for (const [row, pitch] of [[pinRow, 30], [scriptRow, 132]] as const) {
        const budget = Math.min(row.children.length * pitch, available);
        available -= budget;
        vi.spyOn(row, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, budget, 28));
        Array.from(row.children).forEach((item, index) => {
          vi.spyOn(item, "getBoundingClientRect").mockReturnValue(new DOMRect(index * pitch, 0, pitch - 2, 28));
        });
        observers.get(row)!();
      }
    }
    act(() => resize(900));
    expect(button("关闭")?.disabled).toBe(false);
    expect(button("收起侧边栏")?.disabled).toBe(false);
    expect(button("在 Extra 中打开")?.disabled).toBe(true);
    expect(button("运行启动脚本")?.disabled).toBe(true);
    await act(async () => button("更多")!.click());
    expect(document.body.textContent).toContain("Extra");
    expect(button(`运行「${scripts[0].label}」`)).toBeTruthy();
    await act(async () => button(`运行「${scripts[1].label}」`)!.click());
    expect(runLaunchScript).toHaveBeenCalledExactlyOnceWith(workspace, "npm test");

    act(() => resize(1120));
    expect(button("运行启动脚本")?.disabled).toBe(false);
    await act(async () => button("更多")!.click());
    expect(button(`运行「${scripts[0].label}」`)).toBeNull();
    await act(async () => button(`编辑「${scripts[1].label}」`)!.click());
    const textarea = document.querySelector("textarea");
    expect(textarea?.value).toBe("npm test");
    act(() => resize(1260));
    expect(document.querySelectorAll("textarea")).toHaveLength(1);
    expect(document.querySelector("textarea")).toBe(textarea);
    expect(button(scripts[1].label)?.disabled).toBe(false);
    expect(button("在 Extra 中打开")?.disabled).toBe(false);
    expect(readPinnedIds()).toEqual(pins);
    await act(async () => root.render(null));
    expect(observers.has(scriptRow)).toBe(false);
    expect(observers.has(pinRow)).toBe(false);
  });
});
