import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { workspaceMenuRegistry, type Disposer } from "@ccgui/plugin-sdk";
import i18n from "@/lib/i18n";
import { useChatStore } from "@/features/chat/store";
import { ipc } from "@/lib/ipc";
import type * as Platform from "@/lib/platform";
import { WorkspaceContextMenu } from "./workspace-context-menu";

const platform = vi.hoisted(() => ({ isWeb: true }));
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...(await importOriginal<typeof Platform>()),
  get isWeb() { return platform.isWeb; },
}));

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
    platform.isWeb = true;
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

  describe("Pi workspace trust", () => {
    const workspace = { id: menu.workspaceId, path: "/ws", name: "ws", lastOpenedAt: null, sortOrder: 0, groupId: null };
    const worktree = { ...workspace, id: "child", path: "/tree", parentId: workspace.id, kind: "worktree" as const };
    const item = (key: string) => menuItems().find((button) => button.textContent === i18n.t(key));
    const grant = () => item("chat.piWorkspaceTrustEnable");
    const revoke = () => item("chat.piWorkspaceTrustRevoke");
    const dialogButton = (key: string) => [...document.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')]
      .find((button) => button.textContent === i18n.t(key))!;
    const confirm = () => act(async () => dialogButton("common.confirm").click());
    const open = (workspaceId = workspace.id) => act(async () => {
      root.render(<WorkspaceContextMenu menu={{ ...menu, workspaceId }} onClose={() => {}} />);
    });

    beforeEach(() => {
      platform.isWeb = false;
      useChatStore.setState({ workspaces: [workspace, worktree] });
      vi.spyOn(ipc, "getPiWorkspaceTrust").mockResolvedValue(false);
      vi.spyOn(ipc, "preparePiWorkspaceTrust").mockResolvedValue({ root: "/real", directoryId: "original" });
      vi.spyOn(ipc, "setPiWorkspaceTrust").mockImplementation(async (_id, _path, trusted) => trusted);
    });

    it("confirms the exact worktree and revokes it independently of its parent", async () => {
      await open(worktree.id);
      expect(ipc.getPiWorkspaceTrust).toHaveBeenCalledWith(worktree.id, worktree.path);
      expect(grant()?.title).toContain("MCP");
      await act(async () => grant()!.click());
      const dialog = document.querySelector('[role="dialog"]');
      for (const detail of [worktree.path, "/real", "--approve", ".pi/mcp.json", ".agents/skills", "trust.json", "false"]) {
        expect(dialog?.textContent).toContain(detail);
      }
      expect(ipc.setPiWorkspaceTrust).not.toHaveBeenCalled();
      await confirm();
      expect(ipc.setPiWorkspaceTrust).toHaveBeenCalledWith(worktree.id, worktree.path, true, { root: "/real", directoryId: "original" });
      expect(revoke()).toBeDefined();
      await open();
      expect(grant()).toBeDefined();
      vi.mocked(ipc.getPiWorkspaceTrust).mockResolvedValueOnce(true);
      await open(worktree.id);
      await act(async () => revoke()!.click());
      expect(ipc.setPiWorkspaceTrust).toHaveBeenLastCalledWith(worktree.id, worktree.path, false);
      expect(grant()).toBeDefined();
    });

    it("requires a fresh directory identity after a replacement at the same path", async () => {
      const pending = Promise.withResolvers<{ root: string; directoryId: string }>();
      vi.mocked(ipc.preparePiWorkspaceTrust).mockReturnValueOnce(pending.promise);
      vi.mocked(ipc.setPiWorkspaceTrust).mockRejectedValueOnce("PI_WORKSPACE_CHANGED");
      await open();
      await act(async () => grant()!.click());
      expect(dialogButton("common.confirm").disabled).toBe(true);
      await act(async () => pending.resolve({ root: workspace.path, directoryId: "before" }));
      await confirm();
      expect(document.querySelector('[role="alert"]')?.textContent).toBe(i18n.t("chat.piWorkspaceTrustChanged"));
      expect(dialogButton("common.confirm").disabled).toBe(true);
      await act(async () => dialogButton("common.cancel").click());
      await act(async () => grant()!.click());
      await confirm();
      expect(ipc.preparePiWorkspaceTrust).toHaveBeenCalledTimes(2);
      expect(revoke()).toBeDefined();
    });

    it("keeps approval disabled when directory identity cannot be read", async () => {
      vi.mocked(ipc.preparePiWorkspaceTrust).mockRejectedValueOnce(new Error("missing"));
      await open();
      await act(async () => grant()!.click());
      expect(dialogButton("common.confirm").disabled).toBe(true);
      expect(document.querySelector('[role="alert"]')?.textContent).toBe(i18n.t("chat.piWorkspaceTrustUnknown"));
      expect(ipc.setPiWorkspaceTrust).not.toHaveBeenCalled();
    });

    it("does not write on cancel or after the confirmed path changes", async () => {
      await open();
      await act(async () => grant()!.click());
      await act(async () => dialogButton("common.cancel").click());
      await act(async () => grant()!.click());
      await act(async () => useChatStore.setState({ workspaces: [{ ...workspace, path: "/renamed" }] }));
      expect(dialogButton("common.confirm").disabled).toBe(true);
      expect(document.querySelector('[role="alert"]')?.textContent).toBe(i18n.t("chat.piWorkspaceTrustChanged"));
      expect(ipc.setPiWorkspaceTrust).not.toHaveBeenCalled();
    });

    it.each(["rejected", "declined"])("keeps the confirmation open for a %s grant", async (result) => {
      if (result === "rejected") vi.mocked(ipc.setPiWorkspaceTrust).mockRejectedValueOnce(new Error("read-only"));
      else vi.mocked(ipc.setPiWorkspaceTrust).mockResolvedValueOnce(false);
      await open();
      await act(async () => grant()!.click());
      await confirm();
      expect(document.querySelector('[role="alert"]')?.textContent).toBe(i18n.t("chat.piWorkspaceTrustSaveFailed"));
      expect(dialogButton("common.confirm").disabled).toBe(false);
      await confirm();
      expect(revoke()).toBeDefined();
    });

    it("shows the committed state if the grant or revoke reply is lost", async () => {
      vi.mocked(ipc.setPiWorkspaceTrust).mockRejectedValue(new Error("reply lost"));
      await open();
      await act(async () => grant()!.click());
      vi.mocked(ipc.getPiWorkspaceTrust).mockResolvedValueOnce(true);
      await confirm();
      expect(revoke()).toBeDefined();
      await act(async () => revoke()!.click());
      expect(grant()).toBeDefined();
    });

    it("shows a failed revocation when the backend still reports trust", async () => {
      vi.mocked(ipc.getPiWorkspaceTrust).mockResolvedValue(true);
      vi.mocked(ipc.setPiWorkspaceTrust).mockRejectedValueOnce(new Error("read-only"));
      await open();
      await act(async () => revoke()!.click());
      expect(menuItems().some((button) => button.textContent?.includes(i18n.t("chat.piWorkspaceTrustSaveFailed")))).toBe(true);
      expect(grant()).toBeUndefined();
    });

    it("blocks further changes if both the write and readback fail", async () => {
      await open();
      await act(async () => grant()!.click());
      vi.mocked(ipc.setPiWorkspaceTrust).mockRejectedValueOnce(new Error("reply lost"));
      vi.mocked(ipc.getPiWorkspaceTrust).mockRejectedValueOnce(new Error("unavailable"));
      await confirm();
      expect(document.querySelector('[role="alert"]')?.textContent).toBe(i18n.t("chat.piWorkspaceTrustUnknown"));
      expect(dialogButton("common.confirm").disabled).toBe(true);
    });

    it("offers neither action after a failed initial read", async () => {
      vi.mocked(ipc.getPiWorkspaceTrust).mockRejectedValueOnce(new Error("unavailable"));
      await open();
      expect(item("chat.piWorkspaceTrustUnknown")?.disabled).toBe(true);
      expect(grant()).toBeUndefined();
      expect(revoke()).toBeUndefined();
    });

    it("ignores late reads and writes from a previously selected workspace", async () => {
      const read = Promise.withResolvers<boolean>();
      vi.mocked(ipc.getPiWorkspaceTrust).mockReturnValueOnce(read.promise);
      await open();
      expect(item("chat.piWorkspaceTrustLoading")?.disabled).toBe(true);
      await open(worktree.id);
      await act(async () => read.resolve(true));
      expect(grant()).toBeDefined();
      const write = Promise.withResolvers<boolean>();
      vi.mocked(ipc.setPiWorkspaceTrust).mockReturnValueOnce(write.promise);
      await act(async () => grant()!.click());
      await confirm();
      expect(dialogButton("common.confirm").disabled).toBe(true);
      await open();
      expect(grant()).toBeDefined();
      await act(async () => write.resolve(true));
      expect(grant()).toBeDefined();
    });

    it.each([{ meta: { wsl: { distro: "Ubuntu" } } }, { path: "//wsl$/Ubuntu/ws" }, { path: "\\\\wsl.localhost\\Ubuntu\\ws" }])(
      "explains why WSL trust is unavailable for %j", async (remote) => {
        useChatStore.setState({ workspaces: [{ ...workspace, ...remote }] });
        await open();
        expect(item("chat.piWorkspaceTrustWsl")?.disabled).toBe(true);
        expect(ipc.getPiWorkspaceTrust).not.toHaveBeenCalled();
      },
    );

    it("hides both actions on Web without reading permissions", async () => {
      platform.isWeb = true;
      await open();
      expect(grant()).toBeUndefined();
      expect(revoke()).toBeUndefined();
      expect(ipc.getPiWorkspaceTrust).not.toHaveBeenCalled();
      expect(item("chat.workspaceDefaultEngine")).toBeDefined();
    });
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
    expect(menuItems()[1]).toBe(item);
    expect(menuItems()[2]?.textContent).toBe(i18n.t("chat.archiveWorkspace"));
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
