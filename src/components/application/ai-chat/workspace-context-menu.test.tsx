import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { workspaceMenuRegistry, type Disposer } from "@ccgui/plugin-sdk";
import i18n from "@/lib/i18n";
import { useChatStore } from "@/features/chat/store";
import { ipc, type AppSettings } from "@/lib/ipc";
import { WorkspaceContextMenu } from "./workspace-context-menu";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** Registered workspace-menu entries are foreign code rendered inside the
 *  host's sidebar menu. These cover the isolation contract: a crashing entry
 *  must not take the builtin actions down with it, the status parenthetical
 *  must stay token-driven, and an extension-only menu must not outlive its
 *  last owner. */
describe("workspace menu plugin isolation", () => {
  let container: HTMLDivElement;
  let root: Root;
  let disposers: Disposer[];
  const menu = { x: 10, y: 10, workspaceId: "menu-workspace", archived: false };

  beforeEach(() => {
    useChatStore.setState({ workspaces: [], workspaceDefaultEngines: {}, engines: [] });
    disposers = [];
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    for (const dispose of disposers) dispose();
    vi.restoreAllMocks();
  });

  function menuItems(): HTMLButtonElement[] {
    return [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')];
  }

  it("右键工作区切换置顶，归档行不提供置顶", () => {
    useChatStore.setState({ workspaces: [{ id: menu.workspaceId, path: "/ws", name: "ws", lastOpenedAt: null, sortOrder: 0, groupId: null, pinned: false }] });
    const onSetPinned = vi.fn();
    act(() => root.render(<WorkspaceContextMenu menu={menu} onClose={() => {}} onSetPinned={onSetPinned} />));
    const pin = menuItems().find((button) => button.textContent === i18n.t("chat.pinWorkspace"));
    expect(pin).toBeDefined();
    act(() => pin!.click());
    expect(onSetPinned).toHaveBeenCalledWith(menu.workspaceId, true);

    act(() => useChatStore.setState({ workspaces: useChatStore.getState().workspaces.map((w) => ({ ...w, pinned: true })) }));
    expect(menuItems().some((button) => button.textContent === i18n.t("chat.unpinWorkspace"))).toBe(true);

    act(() => root.render(<WorkspaceContextMenu menu={{ ...menu, archived: true }} onClose={() => {}} onSetPinned={onSetPinned} />));
    expect(menuItems().some((button) => button.textContent === i18n.t("chat.unpinWorkspace"))).toBe(false);

    act(() => useChatStore.setState({ workspaces: [{ ...useChatStore.getState().workspaces[0]!, parentId: "parent", kind: "worktree" }] }));
    act(() => root.render(<WorkspaceContextMenu menu={menu} onClose={() => {}} onSetPinned={onSetPinned} />));
    expect(menuItems().some((button) => button.textContent === i18n.t("chat.unpinWorkspace"))).toBe(false);
  });

  it("copies the right-clicked workspace's full path", async () => {
    useChatStore.setState({ workspaces: [{ id: menu.workspaceId, path: "/Users/me/ws", name: "ws", lastOpenedAt: null, sortOrder: 0, groupId: null }] });
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    const onClose = vi.fn();
    act(() => root.render(<WorkspaceContextMenu menu={menu} onClose={onClose} />));
    const item = menuItems().find((button) => button.textContent === i18n.t("files.copyPath"));
    expect(item).toBeDefined();
    await act(async () => item!.click());
    expect(writeText).toHaveBeenCalledWith("/Users/me/ws");
    expect(onClose).toHaveBeenCalled();
    vi.unstubAllGlobals();
  });

  it("authorizes Pi project trust only for the workspace whose menu action was selected", async () => {
    const workspace = { id: menu.workspaceId, path: "/trusted/workspace", name: "workspace", lastOpenedAt: null, sortOrder: 0, groupId: null };
    const otherWorkspace = { id: "other-workspace", path: "/other/workspace", name: "other", lastOpenedAt: null, sortOrder: 1, groupId: null };
    useChatStore.setState({ workspaces: [workspace, otherWorkspace] });
    let saved = { theme: "dark", piApprovedWorkspacePaths: [] as string[], customModels: {} } as AppSettings;
    vi.spyOn(ipc, "getAppSettings").mockImplementation(async () => ({ ...saved }));
    vi.spyOn(ipc, "updateAppSettings").mockImplementation(async (settings) => { saved = settings; });

    await act(async () => {
      root.render(<WorkspaceContextMenu menu={menu} onClose={() => {}} />);
      await Promise.resolve();
    });
    const enable = () => menuItems().find((button) => button.textContent === i18n.t("chat.piWorkspaceTrustEnable"));
    expect(enable()).toBeDefined();
    expect(enable()?.title).toContain("MCP");
    expect(enable()?.title).toContain(".agents/skills");

    await act(async () => enable()!.click());
    const dialog = document.querySelector('[role="dialog"]');
    expect(dialog?.textContent).toContain("--approve");
    expect(dialog?.textContent).toContain(".pi/mcp.json");
    expect(dialog?.textContent).toContain(".agents/skills");
    expect(dialog?.textContent).toContain("trust.json");
    expect(saved.piApprovedWorkspacePaths).toEqual([]);
    const confirm = [...dialog!.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent === i18n.t("common.confirm"));
    await act(async () => confirm!.click());
    expect(saved.piApprovedWorkspacePaths).toEqual([workspace.path]);
    expect(menuItems().some((button) => button.textContent === i18n.t("chat.piWorkspaceTrustRevoke"))).toBe(true);
    const revoke = menuItems().find((button) => button.textContent === i18n.t("chat.piWorkspaceTrustRevoke"));
    await act(async () => revoke!.click());
    expect(saved.piApprovedWorkspacePaths).toEqual([]);

    await act(async () => root.render(<WorkspaceContextMenu menu={{ ...menu, workspaceId: otherWorkspace.id }} onClose={() => {}} />));
    expect(enable()).toBeDefined();
    expect(saved.piApprovedWorkspacePaths).toEqual([]);
  });

  it("keeps declined trust and failed saves unauthorized", async () => {
    const workspace = { id: menu.workspaceId, path: "/untrusted/workspace", name: "untrusted", lastOpenedAt: null, sortOrder: 0, groupId: null };
    useChatStore.setState({ workspaces: [workspace] });
    const saved = { theme: "dark", piApprovedWorkspacePaths: [] as string[], customModels: {} } as AppSettings;
    vi.spyOn(ipc, "getAppSettings").mockResolvedValue(saved);
    const save = vi.spyOn(ipc, "updateAppSettings").mockRejectedValue(new Error("read-only settings"));
    await act(async () => root.render(<WorkspaceContextMenu menu={menu} onClose={() => {}} />));

    await act(async () => menuItems().find((button) => button.textContent === i18n.t("chat.piWorkspaceTrustEnable"))!.click());
    await act(async () => [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find((button) => button.textContent === i18n.t("common.cancel"))!.click());
    expect(save).not.toHaveBeenCalled();
    expect(menuItems().some((button) => button.textContent === i18n.t("chat.piWorkspaceTrustEnable"))).toBe(true);

    await act(async () => menuItems().find((button) => button.textContent === i18n.t("chat.piWorkspaceTrustEnable"))!.click());
    await act(async () => [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].find((button) => button.textContent === i18n.t("common.confirm"))!.click());
    expect(document.querySelector('[role="alert"]')?.textContent).toBe(i18n.t("chat.piWorkspaceTrustSaveFailed"));
    expect(saved.piApprovedWorkspacePaths).toEqual([]);
  });

  it("opens the default engine picker for the right-clicked workspace", () => {
    useChatStore.setState({
      workspaces: [{ id: menu.workspaceId, path: "/ws", name: "ws", lastOpenedAt: null, sortOrder: 0, groupId: null }],
      workspaceDefaultEngines: { [menu.workspaceId]: "codex" },
      engines: [{ id: "codex", enabled: true, available: true, supportsImages: true, permissions: [] }],
    });
    act(() => root.render(<WorkspaceContextMenu menu={menu} onClose={() => {}} onSetArchived={() => {}} />));
    const item = menuItems().find((button) => button.textContent === i18n.t("chat.workspaceDefaultEngine"));
    expect(item).toBeDefined();
    expect(menuItems()[0]?.textContent).toBe(i18n.t("files.copyPath"));
    expect(menuItems()[1]?.textContent).toBe(i18n.t("chat.piWorkspaceTrustEnable"));
    expect(menuItems()[2]).toBe(item);
    expect(menuItems()[3]?.textContent).toBe(i18n.t("chat.archiveWorkspace"));
    act(() => item!.click());
    expect(document.querySelector('[role="dialog"] button[aria-haspopup="listbox"]')?.textContent).toContain(i18n.t("settings.engines.codex"));
  });

  it("keeps the workspace alias action usable when a plugin icon crashes", () => {
    const BrokenIcon = () => {
      throw new Error("plugin icon failed");
    };
    vi.spyOn(console, "error").mockImplementation(() => {});
    disposers.push(
      workspaceMenuRegistry.register({
        id: "plugin:workspace-icon-test:broken",
        label: () => "Plugin action",
        icon: BrokenIcon,
        onSelect: () => {},
      }),
    );
    let renamed = false;
    act(() =>
      root.render(
        <WorkspaceContextMenu
          menu={menu}
          onClose={() => {}}
          onSetAlias={() => {
            renamed = true;
          }}
        />,
      ),
    );

    const alias = menuItems().find(
      (button) => button.textContent === i18n.t("chat.setWorkspaceAlias"),
    );
    expect(alias).toBeDefined();
    act(() => alias!.click());
    expect(renamed).toBe(true);
    // The crashing icon falls back to the generic glyph instead of unmounting
    // the row, so the plugin entry is still selectable.
    expect(menuItems().some((button) => button.textContent === "Plugin action")).toBe(true);
  });

  it("drops only the entry whose label throws", () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    disposers.push(
      workspaceMenuRegistry.register({
        id: "plugin:workspace-label-test:broken",
        label: () => {
          throw new Error("label failed");
        },
        onSelect: () => {},
      }),
      workspaceMenuRegistry.register({
        id: "plugin:workspace-label-test:healthy",
        label: () => "Healthy action",
        onSelect: () => {},
      }),
    );
    act(() => root.render(<WorkspaceContextMenu menu={menu} onClose={() => {}} />));

    expect(menuItems().map((button) => button.textContent)).toEqual(["Healthy action"]);
  });

  it("renders the workspace status in a colored parenthetical", () => {
    disposers.push(
      workspaceMenuRegistry.register({
        id: "plugin:workspace-status-test:action",
        label: () => ({ text: "CCB", status: { text: "已启用", tone: "success" } }),
        onSelect: () => {},
      }),
    );
    act(() => root.render(<WorkspaceContextMenu menu={menu} onClose={() => {}} />));

    const item = menuItems().find((button) => button.textContent === "CCB (已启用)");
    expect(item).toBeDefined();
    const status = item!.querySelector("[data-workspace-menu-status]");
    expect(status?.textContent).toBe("(已启用)");
    expect(status?.className).toContain("text-notification-success-foreground");
  });

  it("passes the right-clicked workspace to onSelect, not the active one", () => {
    const targets: unknown[] = [];
    disposers.push(
      workspaceMenuRegistry.register({
        id: "plugin:workspace-target-test:action",
        label: () => "Plugin action",
        onSelect: (target) => targets.push(target),
      }),
    );
    act(() =>
      root.render(
        <WorkspaceContextMenu
          menu={{ x: 4, y: 4, workspaceId: "right-clicked", archived: true }}
          onClose={() => {}}
        />,
      ),
    );

    act(() => menuItems()[0]!.click());
    expect(targets).toEqual([{ workspaceId: "right-clicked", archived: true }]);
  });

  it("removes an open plugin-only menu when its last owner unloads", () => {
    const dispose = workspaceMenuRegistry.register({
      id: "plugin:workspace-unload-test:action",
      label: () => "Plugin action",
      onSelect: () => {},
    });
    disposers.push(dispose);
    let closed = false;
    act(() =>
      root.render(
        <WorkspaceContextMenu
          menu={menu}
          onClose={() => {
            closed = true;
          }}
        />,
      ),
    );
    expect(document.querySelector('[role="menu"]')).not.toBeNull();

    act(() => dispose());

    expect(document.querySelector('[role="menu"]')).toBeNull();
    expect(closed).toBe(true);
  });
});
