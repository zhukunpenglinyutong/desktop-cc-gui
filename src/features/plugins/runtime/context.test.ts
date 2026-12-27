import { beforeEach, describe, expect, it, vi } from "vitest";
import { fakeStorage, manifest } from "./context-fixtures";
import { createPluginContext, injectBundleCss } from "./context";
import {
  addMenuRegistry,
  commandRegistry,
  composerSlotRegistry,
  markdownRegistry,
  pageRegistry,
  panelTabRegistry,
  sessionMenuRegistry,
  fileLinkMenuRegistry,
  settingsRegistry,
  sidebarNavRegistry,
  statusBarRegistry,
  composerStatusRegistry,
  overlayRegistry,
  conversationModeRegistry,
  timelineRowRegistry,
  workspaceMenuRegistry,
  mcpToolRegistry,
  type PluginContext,
} from "@ccgui/plugin-sdk";
import { worktreeBadgeStore } from "./worktree-badges";

describe("createPluginContext", () => {
  it("mounts overlays only with ui:overlay and removes them on dispose", () => {
    const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() => denied.ctx.ui.registerOverlay({ component: () => null })).toThrow(/ui:overlay/);
    const { ctx } = createPluginContext(manifest(["ui:overlay"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const dispose = ctx.ui.registerOverlay({ key: "pet", component: () => null, order: 5 });
    expect(overlayRegistry.get("plugin:test-plugin:pet")?.order).toBe(5);
    dispose();
    expect(overlayRegistry.get("plugin:test-plugin:pet")).toBeUndefined();
  });

  it("gates conversation modes and tracks their scoped registration for unload", () => {
    const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1" });
    const def = { key: "relay", label: () => "Relay", component: () => null };
    expect(() => denied.ctx.ui.registerConversationMode(def)).toThrow(/ui:conversation-mode/);
    const handle = createPluginContext(manifest(["ui:conversation-mode"]), fakeStorage(), { appVersion: "1" });
    handle.ctx.ui.registerConversationMode(def);
    expect(conversationModeRegistry.get("plugin:test-plugin:relay")?.component).toBe(def.component);
    handle.disposers.forEach((dispose) => dispose());
    expect(conversationModeRegistry.getSnapshot()).toEqual([]);
  });

  it("侧栏入口需单独授权，多个入口隔离命名且卸载后清除", () => {
    const def = { key: "main", label: () => "Sidebar", onOpen: vi.fn() };
    const denied = createPluginContext(manifest(["ui:settings-section"]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() => denied.ctx.ui.registerSidebarNav(def)).toThrow(/ui:sidebar-entry/);
    expect(sidebarNavRegistry.get("plugin:test-plugin:main")).toBeUndefined();
    const handle = createPluginContext(manifest(["ui:sidebar-entry"]), fakeStorage(), { appVersion: "1.0.0" });
    const dispose = handle.ctx.ui.registerSidebarNav(def);
    const disposeOther = handle.ctx.ui.registerSidebarNav({ ...def, key: "other" });
    try {
      expect(sidebarNavRegistry.get("plugin:test-plugin:main")).toBeDefined();
      expect(sidebarNavRegistry.get("plugin:test-plugin:other")).toBeDefined();
      sidebarNavRegistry.get("plugin:test-plugin:main")!.onOpen();
      expect(def.onOpen).toHaveBeenCalledOnce();
      dispose();
      expect(sidebarNavRegistry.get("plugin:test-plugin:main")).toBeUndefined();
      expect(sidebarNavRegistry.get("plugin:test-plugin:other")).toBeDefined();
    } finally {
      dispose();
      disposeOther();
    }
    expect(sidebarNavRegistry.get("plugin:test-plugin:other")).toBeUndefined();
  });

  it("registers a settings section under plugin:<id> and the disposer removes it", () => {
    const { ctx } = createPluginContext(manifest(["ui:settings-section"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const dispose = ctx.ui.registerSettingsSection({
      label: () => "Test",
      component: () => null,
    });
    expect(settingsRegistry.get("plugin:test-plugin")).toBeDefined();
    dispose();
    expect(settingsRegistry.get("plugin:test-plugin")).toBeUndefined();
  });

  it("opens only the plugin's own settings pages when permission is granted", () => {
    const originalHash = window.location.hash;
    try {
      window.location.hash = "#/settings?page=general";
      const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
      expect(() => denied.ctx.ui.openSettings()).toThrow(/ui:settings-section/);
      expect(window.location.hash).toBe("#/settings?page=general");

      const { ctx } = createPluginContext(manifest(["ui:settings-section"]), fakeStorage(), {
        appVersion: "1.0.0",
      });
      ctx.ui.openSettings();
      expect(window.location.hash).toBe("#/settings?page=plugin:test-plugin");
      ctx.ui.openSettings("advanced");
      expect(window.location.hash).toBe("#/settings?page=plugin:test-plugin:advanced");
    } finally {
      window.location.hash = originalHash;
    }
  });

  it("rejects capability use that the manifest did not declare", () => {
    const { ctx } = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() =>
      ctx.ui.registerAddMenuRow({ label: () => "x", onSelect: () => {} }),
    ).toThrow(/ui:add-menu/);
    expect(() => ctx.theme.injectCss(".a{}")).toThrow(/theme/);
    return expect(ctx.storage.get("k")).rejects.toThrow(/storage/);
  });

  it("theme.injectCss mounts a tagged <style> and its disposer removes it", () => {
    const { ctx } = createPluginContext(manifest(["theme"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const dispose = ctx.theme.injectCss(".composer { border-color: red; }");
    const node = document.head.querySelector('style[data-plugin="test-plugin"]');
    expect(node?.textContent).toContain("border-color: red");
    // Theme-API CSS stays unlayered: token overrides must beat the host's
    // unlayered :root/.dark token definitions.
    expect(node?.textContent).not.toContain("@layer");
    dispose();
    expect(document.head.querySelector('style[data-plugin="test-plugin"]')).toBeNull();
  });

  it("theme.setTokens emits :root and .dark blocks and rejects non-token keys", () => {
    const { ctx } = createPluginContext(manifest(["theme"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const dispose = ctx.theme.setTokens({
      light: { "--color-text-primary": "red" },
      dark: { "--color-text-primary": "blue" },
    });
    const css = document.head.querySelector('style[data-plugin="test-plugin"]')?.textContent ?? "";
    expect(css).toContain(":root { --color-text-primary: red;");
    expect(css).toContain(".dark { --color-text-primary: blue;");
    expect(() => ctx.theme.setTokens({ light: { color: "red" } })).toThrow(/--/);
    dispose();
  });

  it("injectCss rejects remote references (plan §8 gate rule)", () => {
    const { ctx } = createPluginContext(manifest(["theme"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    expect(() => ctx.theme.injectCss('@import url("https://evil.com/x.css");')).toThrow(/remote/);
    expect(() => ctx.theme.injectCss(".a { background: url(https://evil.com/x.png); }")).toThrow(
      /remote/,
    );
  });

  it("accumulates every registration on the handle's disposer stack", () => {
    const handle = createPluginContext(
      manifest(["ui:settings-section", "ui:add-menu", "theme"]),
      fakeStorage(),
      { appVersion: "1.0.0" },
    );
    handle.ctx.ui.registerSettingsSection({ label: () => "s", component: () => null });
    handle.ctx.ui.registerAddMenuRow({ label: () => "m", onSelect: () => {} });
    handle.ctx.theme.injectCss(".x{}");
    expect(handle.disposers).toHaveLength(3);
    for (const d of [...handle.disposers].reverse()) d();
    expect(settingsRegistry.get("plugin:test-plugin")).toBeUndefined();
    expect(addMenuRegistry.get("plugin:test-plugin")).toBeUndefined();
    expect(document.head.querySelector('style[data-plugin="test-plugin"]')).toBeNull();
  });

  it.each([
    [
      "ui:composer-status",
      (ctx: PluginContext) =>
        ctx.ui.registerComposerSlot({ slot: "addMenu", component: () => null }),
      composerSlotRegistry,
    ],
    [
      "ui:panel-tab",
      (ctx: PluginContext) =>
        ctx.ui.registerPanelTab({ label: () => "T", component: () => null }),
      panelTabRegistry,
    ],
    [
      "ui:status-bar",
      (ctx: PluginContext) =>
        ctx.ui.registerStatusBarItem({ component: () => null }),
      statusBarRegistry,
    ],
    [
      "ui:composer-status",
      (ctx: PluginContext) =>
        ctx.ui.registerComposerStatusItem({ component: () => null }),
      composerStatusRegistry,
    ],
    [
      "ui:markdown",
      (ctx: PluginContext) =>
        ctx.ui.registerMarkdownRenderer({}),
      markdownRegistry,
    ],
    [
      "ui:page",
      (ctx: PluginContext) =>
        ctx.ui.registerPage({ title: () => "P", component: () => null }),
      pageRegistry,
    ],
    [
      "ui:timeline-row",
      (ctx: PluginContext) =>
        ctx.ui.registerTimelineRowRenderer({ kind: "custom", component: () => null }),
      timelineRowRegistry,
    ],
    [
      "ui:workspace-menu",
      (ctx: PluginContext) =>
        ctx.ui.registerWorkspaceMenuItem({ label: () => "W", onSelect: () => {} }),
      workspaceMenuRegistry,
    ],
    [
      "ui:session-menu",
      (ctx: PluginContext) =>
        ctx.ui.registerSessionMenuItem({ label: () => "S", run: () => {} }),
      sessionMenuRegistry,
    ],
    [
      "ui:file-link-menu",
      (ctx: PluginContext) =>
        ctx.ui.registerFileLinkMenuItem({ label: () => "Open in Obsidian", run: () => {} }),
      fileLinkMenuRegistry,
    ],
  ])(
    "%s gates and registers under plugin:<id>, disposer removes (phase-2 ui points)",
    (permission, register, registry) => {
      const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
      expect(() => register(denied.ctx)).toThrow(new RegExp(permission));

      const { ctx } = createPluginContext(manifest([permission]), fakeStorage(), {
        appVersion: "1.0.0",
      });
      const dispose = register(ctx);
      expect(registry.get("plugin:test-plugin")).toBeDefined();
      dispose();
      expect(registry.get("plugin:test-plugin")).toBeUndefined();
    },
  );

  it("registerCommand requires a key, prefixes ids, and wraps run with the plugin guard", () => {
    const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() =>
      denied.ctx.ui.registerCommand({ key: "go", title: () => "Go", run: () => {} }),
    ).toThrow(/ui:command/);

    const { ctx } = createPluginContext(manifest(["ui:command"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    let ran = 0;
    const dispose = ctx.ui.registerCommand({
      key: "go",
      title: () => "Go",
      run: () => ran++,
    });
    const entry = commandRegistry.get("plugin:test-plugin:go");
    expect(entry?.title()).toBe("Go");
    entry?.run();
    expect(ran).toBe(1);
    dispose();
    expect(commandRegistry.get("plugin:test-plugin:go")).toBeUndefined();
  });

  it("mcp.registerTool needs mcp:tool, offers <pluginId>__<key> and withdraws it on dispose", async () => {
    const denied = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() =>
      denied.ctx.mcp.registerTool({ key: "mark_pr", description: "Mark", run: () => null }),
    ).toThrow(/mcp:tool/);

    const { ctx } = createPluginContext(manifest(["mcp:tool"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const dispose = ctx.mcp.registerTool({
      key: "mark_pr",
      description: " Mark a PR ",
      inputSchema: { type: "object", properties: { number: { type: "integer" } } },
      run: (args) => ({ marked: args.number }),
    });

    const entry = mcpToolRegistry.get("plugin:test-plugin:mark_pr");
    expect(entry).toMatchObject({
      name: "test-plugin__mark_pr",
      pluginName: "Test",
      description: "Mark a PR",
      inputSchema: { type: "object", properties: { number: { type: "integer" } } },
    });
    await expect(entry?.run({ number: 7 })).resolves.toEqual({ marked: 7 });
    dispose();
    expect(mcpToolRegistry.get("plugin:test-plugin:mark_pr")).toBeUndefined();
  });

  it("mcp.registerTool refuses a tool MCP clients could not list or call", () => {
    const { ctx } = createPluginContext(manifest(["mcp:tool"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    const tool = { key: "mark_pr", description: "Mark", run: () => null };
    expect(() => ctx.mcp.registerTool({ ...tool, key: "Mark-PR" })).toThrow(/key "Mark-PR"/);
    expect(() => ctx.mcp.registerTool({ ...tool, description: "  " })).toThrow(/description/);
    expect(() => ctx.mcp.registerTool({ ...tool, inputSchema: { type: "string" } })).toThrow(
      /inputSchema/,
    );
    expect(mcpToolRegistry.getSnapshot()).toHaveLength(0);
  });

  it("registerSessionMenuItem wraps run with the plugin guard and passes the target", () => {
    const { ctx } = createPluginContext(manifest(["ui:session-menu"]), fakeStorage(), {
      appVersion: "1.0.0",
    });
    let got: unknown = null;
    const dispose = ctx.ui.registerSessionMenuItem({
      key: "re-title",
      label: () => "Re-title",
      run: (target) => {
        got = target;
      },
    });
    const entry = sessionMenuRegistry.get("plugin:test-plugin:re-title");
    expect(entry?.label()).toBe("Re-title");
    entry?.run({ engine: "omp", sessionId: "abc-123" });
    expect(got).toEqual({ engine: "omp", sessionId: "abc-123" });
    dispose();
    expect(sessionMenuRegistry.get("plugin:test-plugin:re-title")).toBeUndefined();
  });

  it("injectBundleCss mounts bundle styles without the theme permission and rejects remote refs", () => {
    const handle = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    injectBundleCss(handle, ".bundle { color: red; }");
    const css = document.head.querySelector('style[data-plugin="test-plugin"]')?.textContent ?? "";
    expect(css).toContain("color: red");
    // Bundle CSS is wrapped in the ccgui-plugins layer (declared between
    // base and components in index.css) so it can never outrank host
    // utilities on specificity ties.
    expect(css).toMatch(/^@layer ccgui-plugins \{/);
    expect(handle.disposers).toHaveLength(1);
    handle.disposers[0]();
    expect(document.head.querySelector('style[data-plugin="test-plugin"]')).toBeNull();

    expect(() => injectBundleCss(handle, '@import url("https://evil.com/x.css");')).toThrow(
      /remote/,
    );
  });
});

describe("ctx.ui.registerWorktreeBadges", () => {
  const worktreeRows = [
    {
      id: "w1",
      path: "/Users/me/proj",
      name: "proj",
      lastOpenedAt: 17,
      sortOrder: null,
      groupId: null,
    },
    {
      id: "w2",
      path: "/Users/me/proj-worktrees/pr-1",
      name: "pr-1",
      lastOpenedAt: null,
      sortOrder: null,
      groupId: null,
      kind: "worktree" as const,
      parentId: "w1",
      meta: { worktree: { branch: "pr-1", prNumber: 12 }, secret: "must-not-leak" },
    },
  ];

  beforeEach(() => worktreeBadgeStore.reset());

  it("requires ui:worktree-badge", () => {
    const { ctx } = createPluginContext(manifest(["host:workspace"]), fakeStorage(), {
      appVersion: "1",
    });
    expect(() => ctx.ui.registerWorktreeBadges({})).toThrow(/ui:worktree-badge/);
  });

  it("allows set/clear with only ui:worktree-badge but gates list/onChange on host:workspace", () => {
    const { ctx } = createPluginContext(manifest(["ui:worktree-badge"]), fakeStorage(), {
      appVersion: "1",
    });
    const handle = ctx.ui.registerWorktreeBadges({ key: "tasks" });
    try {
      expect(() => handle.list()).toThrow(/host:workspace/);
      expect(() => handle.onChange(() => {})).toThrow(/host:workspace/);

      handle.set("w2", { label: "  TASK  ", tone: "cyan", tooltip: "task #12" });
      expect(worktreeBadgeStore.getSnapshot()["w2"]?.map((badge) => badge.label)).toEqual([
        "TASK",
      ]);
      handle.clear();
      expect(worktreeBadgeStore.getSnapshot()["w2"]).toBeUndefined();
    } finally {
      handle.dispose();
    }
  });

  it("normalises bad tones and drops empty labels instead of rendering garbage", () => {
    const { ctx } = createPluginContext(manifest(["ui:worktree-badge"]), fakeStorage(), {
      appVersion: "1",
    });
    const handle = ctx.ui.registerWorktreeBadges({});
    try {
      expect(() => handle.set("  ", { label: "x", tone: "blue" })).toThrow(/workspace id/);
      handle.set("w2", { label: "x", tone: "magenta" as never });
      expect(worktreeBadgeStore.getSnapshot()["w2"]?.[0]?.tone).toBe("neutral");
      handle.set("w2", { label: "   ", tone: "blue" });
      expect(worktreeBadgeStore.getSnapshot()["w2"]).toBeUndefined();
    } finally {
      handle.dispose();
    }
  });

  it("clears this plugin's badges on dispose and rejects later writes", () => {
    const { ctx, disposers } = createPluginContext(
      manifest(["ui:worktree-badge"]),
      fakeStorage(),
      { appVersion: "1" },
    );
    const handle = ctx.ui.registerWorktreeBadges({ key: "tasks" });
    handle.set("w2", { label: "A", tone: "blue" });
    expect(disposers.length).toBeGreaterThan(0);
    handle.dispose();
    expect(worktreeBadgeStore.getSnapshot()["w2"]).toBeUndefined();
    expect(() => handle.set("w2", { label: "B", tone: "blue" })).toThrow(/dispose/);
  });

  it("lists worktree rows and only notifies onChange on relevant changes", async () => {
    const { useChatStore } = await import("@/features/chat/store");
    const previous = useChatStore.getState().workspaces;
    useChatStore.setState({ workspaces: worktreeRows });
    const { ctx } = createPluginContext(
      manifest(["ui:worktree-badge", "host:workspace"]),
      fakeStorage(),
      { appVersion: "1" },
    );
    const handle = ctx.ui.registerWorktreeBadges({ key: "tasks" });
    try {
      expect(handle.list()).toEqual([
        {
          workspaceId: "w2",
          parentWorkspaceId: "w1",
          path: "/Users/me/proj-worktrees/pr-1",
          branch: "pr-1",
          prNumber: 12,
        },
      ]);

      const onChange = vi.fn();
      handle.onChange(onChange);

      // 改名 / 排序 / 普通工作区变化都不该唤醒插件。
      useChatStore.setState({
        workspaces: [{ ...worktreeRows[0]!, name: "renamed" }, worktreeRows[1]!],
      });
      expect(onChange).not.toHaveBeenCalled();

      useChatStore.setState({
        workspaces: [
          worktreeRows[0]!,
          { ...worktreeRows[1]!, meta: { worktree: { branch: "pr-1", prNumber: 13 } } },
        ],
      });
      expect(onChange).toHaveBeenCalledTimes(1);
      expect(onChange.mock.calls[0]![0][0].prNumber).toBe(13);
    } finally {
      handle.dispose();
      useChatStore.setState({ workspaces: previous });
    }
  });
});
