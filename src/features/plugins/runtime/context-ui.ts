import {
  addMenuRegistry,
  commandRegistry,
  composerSlotRegistry,
  markdownRegistry,
  overlayRegistry,
  pageRegistry,
  panelTabRegistry,
  scopedPluginId,
  sessionMenuRegistry,
  fileLinkMenuRegistry,
  settingsRegistry,
  statusBarRegistry,
  composerStatusRegistry,
  timelineRowRegistry,
  workspaceMenuRegistry,
  sidebarNavRegistry,
  centerTabRegistry,
  conversationModeRegistry,
} from "@ccgui/plugin-sdk";
import type { MarkdownRendererDef, PluginContext } from "@ccgui/plugin-sdk";
import { dismissCenterSurfaces } from "@/features/chat/center-surfaces";
import { createWorktreeBadgeHandle } from "./worktree-badges";
import { usePluginTabsStore } from "./center-tabs";
import { runAsPlugin } from "./hardening";
import type { ContextScope } from "./context";

export function createPanelRegistrations({ id, requirePermission, track }: ContextScope): Pick<PluginContext["ui"],
  "registerConversationMode"
  | "registerSettingsSection"
  | "registerAddMenuRow"
  | "registerComposerSlot"
  | "registerPanelTab"
> {
  return {
    registerConversationMode(def) {
      requirePermission("ui:conversation-mode", "register");
      return track(conversationModeRegistry.register({
        id: scopedPluginId(id, def.key),
        label: () => runAsPlugin(def.label),
        component: def.component,
      }));
    },
    registerSettingsSection(def) {
      requirePermission("ui:settings-section", "register");
      const key = scopedPluginId(id, def.key);
      return track(
        settingsRegistry.register({
          id: key,
          key,
          label: def.label,
          icon: def.icon,
          group: "plugins",
          order: 1000,
          component: def.component,
        }),
      );
    },
    registerAddMenuRow(def) {
      requirePermission("ui:add-menu", "register");
      const rowId = scopedPluginId(id, def.key);
      return track(
        addMenuRegistry.register({
          id: rowId,
          label: def.label,
          description: def.description,
          icon: def.icon,
          onSelect: () => runAsPlugin(def.onSelect),
        }),
      );
    },
    registerComposerSlot(def) {
      requirePermission("ui:composer-status", "register");
      return track(
        composerSlotRegistry.register({
          id: scopedPluginId(id, def.key),
          slot: def.slot,
          component: def.component,
          order: def.order,
        }),
      );
    },
    registerPanelTab(def) {
      requirePermission("ui:panel-tab", "register");
      return track(
        panelTabRegistry.register({
          id: scopedPluginId(id, def.key),
          label: def.label,
          icon: def.icon,
          component: def.component,
          order: def.order,
        }),
      );
    },
  };
}

export function createStatusAndOverlay({ id, requirePermission, track }: ContextScope): Pick<PluginContext["ui"],
  "registerStatusBarItem"
  | "registerComposerStatusItem"
  | "registerOverlay"
> {
  return {
    registerStatusBarItem(def) {
      requirePermission("ui:status-bar", "register");
      return track(
        statusBarRegistry.register({
          id: scopedPluginId(id, def.key),
          component: def.component,
          order: def.order,
          zone: def.zone,
        }),
      );
    },
    registerComposerStatusItem(def) {
      requirePermission("ui:composer-status", "register");
      return track(
        composerStatusRegistry.register({
          id: scopedPluginId(id, def.key),
          component: def.component,
          order: def.order,
        }),
      );
    },
    registerOverlay(def) {
      requirePermission("ui:overlay", "register");
      return track(overlayRegistry.register({
        id: scopedPluginId(id, def.key),
        component: def.component,
        order: def.order,
      }));
    },
  };
}

export function createCommandsAndRenderers({ id, requirePermission, track }: ContextScope): Pick<PluginContext["ui"],
  "registerCommand"
  | "registerFileLinkMenuItem"
  | "registerSessionMenuItem"
  | "openSettings"
  | "registerMarkdownRenderer"
  | "registerPage"
  | "registerTimelineRowRenderer"
> {
  return {
    registerCommand(def) {
      requirePermission("ui:command", "register");
      return track(
        commandRegistry.register({
          id: scopedPluginId(id, def.key),
          title: def.title,
          keywords: def.keywords,
          run: () => runAsPlugin(def.run),
        }),
      );
    },
    registerFileLinkMenuItem(def) {
      requirePermission("ui:file-link-menu", "register");
      return track(fileLinkMenuRegistry.register({
        id: scopedPluginId(id, def.key),
        label: (target) => runAsPlugin(() => def.label(target)),
        icon: def.icon,
        visible: def.visible
          ? (target) => runAsPlugin(() => def.visible!(target))
          : undefined,
        run: (target) => runAsPlugin(() => def.run(target)),
        order: def.order,
      }));
    },
    registerSessionMenuItem(def) {
      requirePermission("ui:session-menu", "register");
      return track(
        sessionMenuRegistry.register({
          id: scopedPluginId(id, def.key),
          label: def.label,
          icon: def.icon,
          danger: def.danger,
          run: (target) => runAsPlugin(() => def.run(target)),
        }),
      );
    },
    openSettings(key) {
      requirePermission("ui:settings-section");
      // 宿主是 hash 路由（见 features/commands/builtins.ts 的设置命令）。
      window.location.hash = `#/settings?page=${scopedPluginId(id, key)}`;
    },
    registerMarkdownRenderer(def) {
      requirePermission("ui:markdown", "register");
      return track(
        markdownRegistry.register({
          id: scopedPluginId(id, def.key),
          remarkPlugins: def.remarkPlugins,
          rehypePlugins: def.rehypePlugins,
          components: def.components as MarkdownRendererDef["components"],
        }),
      );
    },
    registerPage(def) {
      requirePermission("ui:page", "register");
      return track(
        pageRegistry.register({
          id: scopedPluginId(id, def.key),
          title: def.title,
          component: def.component,
        }),
      );
    },
    registerTimelineRowRenderer(def) {
      requirePermission("ui:timeline-row", "register");
      return track(
        timelineRowRegistry.register({
          id: scopedPluginId(id, def.key),
          kind: def.kind,
          component: def.component,
        }),
      );
    },
  };
}

export function createNavigation({ id, manifest, requirePermission, track }: ContextScope): Pick<PluginContext["ui"],
  "registerWorkspaceMenuItem"
  | "registerSidebarNav"
  | "registerWorktreeBadges"
  | "registerCenterTab"
  | "openCenterTab"
> {
  return {
    registerWorkspaceMenuItem(def) {
      requirePermission("ui:workspace-menu", "register");
      // Callbacks fire from host render/click paths, so each hop is marked
      // as plugin code (same as registerAddMenuRow/registerCommand).
      const visible = def.visible;
      return track(
        workspaceMenuRegistry.register({
          id: scopedPluginId(id, def.key),
          label: (target) => runAsPlugin(() => def.label(target)),
          icon: def.icon,
          visible: visible && ((target) => runAsPlugin(() => visible(target))),
          onSelect: (target) => runAsPlugin(() => def.onSelect(target)),
          order: def.order,
        }),
      );
    },
    registerSidebarNav(def) {
      requirePermission("ui:sidebar-entry", "register");
      const badge = def.badge;
      return track(
        sidebarNavRegistry.register({
          id: scopedPluginId(id, def.key),
          label: def.label,
          icon: def.icon,
          order: def.order,
          // 徽标 getter 在每次渲染时求值；插件抛错只让它的计数消失，
          // 不能连带整条侧栏（同 ui:worktree-badge 的隔离策略）。
          badge:
            badge &&
            (() => {
              try {
                return runAsPlugin(badge);
              } catch {
                return null;
              }
            }),
          onOpen: () => runAsPlugin(def.onOpen),
        }),
      );
    },
    registerWorktreeBadges(def) {
      requirePermission("ui:worktree-badge", "register");
      return createWorktreeBadgeHandle({
        pluginId: id,
        sourceKey: scopedPluginId(id, def.key),
        canReadWorkspaces: manifest.permissions.includes("host:workspace"),
        order: def.order,
        onClick: def.onClick,
        track,
      });
    },
    registerCenterTab(def) {
      requirePermission("ui:center-tab", "register");
      return track(
        centerTabRegistry.register({
          id: scopedPluginId(id, def.key),
          title: def.title,
          icon: def.icon,
          component: def.component,
          order: def.order,
        }),
      );
    },
    openCenterTab(key) {
      requirePermission("ui:center-tab");
      const tabId = scopedPluginId(id, key);
      if (!centerTabRegistry.get(tabId)) {
        throw new Error(`[plugins] "${id}" opened unregistered center tab ${tabId}`);
      }
      // 插件页签置前：其他中心面（浏览器/文件/插件中心/工作台/差异）让位；
      // 否则经由插件侧栏入口打开时，页签开了、画面还停在原地。
      dismissCenterSurfaces();
      usePluginTabsStore.getState().openTab(tabId);
    },
  };
}
