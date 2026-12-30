import { useLayoutEffect, useMemo, useState } from "react";
import { registerFullscreenChatOverlay } from "@/features/chat/center-surfaces";
import type { TFunction } from "i18next";
import type { EngineInfo } from "@/lib/ipc";
import { useTranslation } from "react-i18next";
import { useNavigate, useSearchParams } from "react-router-dom";
import {
  SettingsShell,
  type SettingsNavGroup,
} from "@/components/application/settings/settings-shell";
import {
  pluginIdFromRegistryKey,
  settingsRegistry,
  useRegistry,
  type SettingsSectionDef,
} from "@ccgui/plugin-sdk";
import { PluginBoundary } from "@/features/plugins/boundary/PluginBoundary";
import { pluginSettingsNavIcon } from "@/features/plugins/hub/PluginSettingsNavIcon";
import { useChatStore } from "@/features/chat/store";
import { ENGINE_IDS, type EngineId } from "./providers";
import { CliHeaderActions } from "./CliHeaderActions";
import {
  orderByStoredKeys,
  useCliNavOrder,
  writeCliNavOrder,
} from "@/lib/cli-nav-order";
import { readStoredJson, writeStored } from "@/lib/storage";
import { settingsSearchEntries } from "./settings-search";
// Side-effect import: registers all builtin sections into settingsRegistry
// (and their page-internal search rows, see ./sections).
import "./sections";

/** A nav group plus its rail order, sorted before handing to the modal. */
type RailGroup = SettingsNavGroup & { order: number };
type RailItems = SettingsNavGroup["items"];

/** Rail meta for known nav groups (label + rail order). A group the SDK adds
 *  later isn't listed here — it falls back to label = group id, appended
 *  after the known rails, so new groups render instead of silently
 *  vanishing (empty groups are filtered out as before). */
const GROUP_META: Record<string, { labelKey: string; order: number }> = {
  system: { labelKey: "settings.groupSystem", order: 0 },
  plugins: { labelKey: "settings.groupPlugins", order: 1 },
  cli: { labelKey: "settings.cliManage", order: 2 },
  capabilities: { labelKey: "settings.groupCapabilities", order: 3 },
  workspace: { labelKey: "settings.groupWorkspace", order: 4 },
  misc: { labelKey: "settings.groupMisc", order: 5 },
};
export const PLUGINS_NAV_ORDER_KEY = "ccgui-next.settingsPluginsNavOrder:v1";
export const PLUGINS_NAV_EXPANDED_KEY = "ccgui-next.settingsPluginsNavExpanded:v1";

const KNOWN_GROUP_COUNT = Object.keys(GROUP_META).length;
// The rail order lives in @/lib/cli-nav-order, shared with the composer CLI
// picker so both surfaces follow the same drag order.

/** Unknown page params fall back to General. */
const renderPage = (key: string) => {
  const def = settingsRegistry.get(key);
  if (!def) {
    const fallback = settingsRegistry.get("general");
    return fallback ? <fallback.component /> : null;
  }
  const Component = def.component;
  // Plugin-rendered pages are wrapped so a render crash unmounts only the
  // plugin subtree (plan acceptance 1b); host pages stay unwrapped.
  if (key.startsWith("plugin:")) {
    return (
      <PluginBoundary pluginId={pluginIdFromRegistryKey(key)}>
        <Component />
      </PluginBoundary>
    );
  }
  return <Component />;
};
/** CLI 管理 pages get the docs/version/update cluster next to the title. */
const renderHeaderActions = (key: string) => {
  if (!key.startsWith("cli:")) return null;
  const engine = key.slice("cli:".length);
  if (!(ENGINE_IDS as readonly string[]).includes(engine)) return null;
  return <CliHeaderActions engine={engine as EngineId} />;
};

function usePluginRail() {
  const [pluginsNavOrder, setPluginsNavOrder] = useState<string[]>(() =>
    readStoredJson(PLUGINS_NAV_ORDER_KEY, (value) =>
      Array.isArray(value) && value.every((key) => typeof key === "string") ? value as string[] : null,
    ) ?? [],
  );
  const [pluginsExpanded, setPluginsExpanded] = useState(() =>
    readStoredJson(PLUGINS_NAV_EXPANDED_KEY, (value) =>
      typeof value === "boolean" ? value : null,
    ) ?? true,
  );

  return useMemo(() => ({
    order: pluginsNavOrder,
    expanded: pluginsExpanded,
    onExpandedChange(expanded: boolean) {
      setPluginsExpanded(expanded);
      writeStored(PLUGINS_NAV_EXPANDED_KEY, JSON.stringify(expanded));
    },
    onReorderItems(keys: string[]) {
      // Disabled plugins keep their slots so enabling them restores their order.
      let index = 0;
      const visible = new Set(keys);
      const next = pluginsNavOrder.map((key) => visible.has(key) ? keys[index++] : key);
      next.push(...keys.slice(index));
      setPluginsNavOrder(next);
      writeStored(PLUGINS_NAV_ORDER_KEY, JSON.stringify(next));
    },
  }), [pluginsNavOrder, pluginsExpanded]);
}

function groupSections(sections: readonly SettingsSectionDef[]) {
  const groups = new Map<string, RailItems>();
  for (const def of [...sections].sort((a, b) => a.order - b.order)) {
    const item = { key: def.key, label: def.label(), icon: pluginSettingsNavIcon(def) };
    const bucket = groups.get(def.group);
    if (bucket) bucket.push(item);
    else groups.set(def.group, [item]);
  }
  return groups;
}

function cliGroups(
  ordered: RailItems,
  engines: readonly EngineInfo[],
  order: number,
  t: TFunction,
): RailGroup[] {
  const enabled = new Set(engines.filter((engine) => engine.enabled).map((engine) => engine.id));
  const available = new Set(engines.filter((engine) => engine.available).map((engine) => engine.id));
  const active: RailItems = [];
  const missing: RailItems = [];
  const disabled: RailItems = [];
  for (const item of ordered) {
    // Don't classify plugin sections or CLIs while the probe is pending.
    if (engines.length > 0 && item.key.startsWith("cli:")) {
      const id = item.key.slice("cli:".length);
      if (!available.has(id)) {
        missing.push({ ...item, disabled: true });
        continue;
      }
      if (!enabled.has(id)) {
        disabled.push({ ...item, disabled: true });
        continue;
      }
    }
    active.push(item);
  }

  const rail: RailGroup[] = [{
    id: "cli",
    label: t(GROUP_META.cli.labelKey),
    order,
    items: active,
    collapsible: true,
    defaultExpanded: true,
    onReorderItems(keys) {
      // Only the visible active rows participate in a drag.
      writeCliNavOrder([...keys, ...disabled.map((item) => item.key), ...missing.map((item) => item.key)]);
    },
    dragHandleLabel: t("settings.cliDrag"),
  }];
  if (missing.length > 0) {
    rail.push({
      id: "cli-missing",
      label: t("settings.cliNotInstalledGroup"),
      order: order + 0.5,
      items: missing,
      collapsible: true,
      nested: true,
    });
  }
  if (disabled.length > 0) {
    rail.push({
      id: "cli-disabled",
      label: t("settings.cliDisabledGroup"),
      order: order + 0.6,
      items: disabled,
      collapsible: true,
      nested: true,
    });
  }
  return rail;
}

/**
 * Settings route: fullscreen settings shell. ChatPage itself is mounted once
 * by App on every route, so opening and closing settings never rebuilds
 * the chat tree.
 *
 * Nav groups and pages come from settingsRegistry: builtin sections register
 * in ./sections, plugin sections arrive via ctx.ui.registerSettingsSection
 * (plan §4.2 #1).
 */
export default function SettingsPage() {
  useLayoutEffect(() => registerFullscreenChatOverlay(), []);
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const [searchParams] = useSearchParams();
  const sections = useRegistry(settingsRegistry);
  const cliNavOrder = useCliNavOrder();
  const plugins = usePluginRail();
  /** Engine enable states; the chat store refreshes them on every CLI config
   *  change, so toggling a CLI's enable switch moves its rail row live. An
   *  empty list (probe still running or failed) means "don't split" — never
   *  collapse the whole rail away. */
  const engines = useChatStore((s) => s.engines);
  /** CLI 管理 rail keys in display order (user order wins over registry order). */
  const orderedCliKeys = useMemo(() => {
    const keys = sections
      .filter((def) => def.group === "cli")
      .sort((a, b) => a.order - b.order)
      .map((def) => def.key);
    return orderByStoredKeys(
      keys.map((key) => ({ key })),
      cliNavOrder,
    ).map((entry) => entry.key);
  }, [sections, cliNavOrder]);
  // Legacy links land on a CLI 管理 page: ?page=cliConfig → first CLI,
  // ?page=dsh → the DSH engine page (its host section merged there).
  // ?page=agentsPrompts was the old combined 智能体与提示词 page; it opens the
  // 智能体 half, which was that page's default tab.
  const rawPage = searchParams.get("page") ?? "general";
  const pageParam =
    rawPage === "cliConfig"
      ? (orderedCliKeys[0] ?? "general")
      : rawPage === "dsh"
        ? "cli:dsh"
        : rawPage === "agentsPrompts"
          ? "agents"
          : rawPage;

  const groups = useMemo<RailGroup[]>(() => {
    const rail: RailGroup[] = [];
    for (const [index, [id, items]] of [...groupSections(sections)].entries()) {
      const meta = GROUP_META[id];
      const order = meta?.order ?? KNOWN_GROUP_COUNT + index;
      if (id === "cli") {
        rail.push(...cliGroups(orderByStoredKeys(items, orderedCliKeys), engines, order, t));
      } else if (id === "plugins") {
        rail.push({
          id,
          label: t("settings.groupPlugins"),
          order,
          items: orderByStoredKeys(items, plugins.order),
          collapsible: true,
          expanded: plugins.expanded,
          onExpandedChange: plugins.onExpandedChange,
          onReorderItems: plugins.onReorderItems,
          dragHandleLabel: t("settings.cliDrag"),
        });
      } else {
        rail.push({ id, label: meta ? t(meta.labelKey) : id, order, items });
      }
    }
    return rail.sort((a, b) => a.order - b.order);
    // Label getters capture the current language.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sections, t, i18n.language, orderedCliKeys, engines, plugins]);

  const titles = useMemo(() => {
    const map: Record<string, string> = {};
    for (const def of sections) map[def.key] = def.label();
    return map;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sections, i18n.language]);

  return (
    <SettingsShell
      key={pageParam}
      onClose={() => navigate("/")}
      defaultPage={pageParam}
      ariaLabel={t("settings.title")}
      groups={groups}
      titles={titles}
      renderPage={renderPage}
      renderHeaderActions={renderHeaderActions}
      searchEntries={settingsSearchEntries()}
    />
  );
}
