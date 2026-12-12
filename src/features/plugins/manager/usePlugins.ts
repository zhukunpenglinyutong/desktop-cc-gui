import { useSyncExternalStore } from "react";
import { create } from "zustand";
import { ipc, type PluginInfo } from "@/lib/ipc";
import { listenPluginInstallProgress } from "@/lib/events";
import { pickDirectory } from "@/lib/platform";
import {
  bootstrapPlugins,
  getPluginStatesSnapshot,
  ipcBackend,
  loadPlugin,
  pluginsBootstrapped,
  prunePluginRuntimeState,
  reloadPlugin,
  subscribePluginStates,
  unloadPlugin,
} from "../runtime/loader";
import i18n from "@/lib/i18n";
import { BUILTIN_PLUGINS } from "../builtin";

/** Live runtime states (loading/active/failed/quarantined/…) for the manager UI. */
export function usePluginStates() {
  return useSyncExternalStore(subscribePluginStates, getPluginStatesSnapshot);
}

interface PluginsStore {
  installed: PluginInfo[];
  loaded: boolean;
  error: string | null;
  /** Non-null while an install copy runs; done/total are bytes (total 0 = measuring). */
  installing: { done: number; total: number } | null;
  refresh: () => Promise<void>;
  installFromDirectory: () => Promise<void>;
  setEnabled: (plugin: PluginInfo, enabled: boolean) => Promise<void>;
  /** Clear a quarantine/failure and load the plugin again, in place. */
  retry: (plugin: PluginInfo) => Promise<void>;
  uninstall: (plugin: PluginInfo, deleteData: boolean) => Promise<void>;
}

/** Builtin metadata merged into the manager list: a builtin's state record
 *  (created by enable/quarantine upserts) carries no manifest fields, so the
 *  builtin's own info wins the display fields while the record wins state
 *  (enabled/quarantined/lastError). One row per id. */
function withBuiltins(installed: PluginInfo[]): PluginInfo[] {
  const builtinById: Record<string, PluginInfo> = {};
  for (const b of BUILTIN_PLUGINS) builtinById[b.info.id] = b.info;
  const seen: Record<string, true> = {};
  const merged = installed.flatMap((record) => {
    const builtin = builtinById[record.id];
    // State-only leftovers of a since-removed builtin (no directory, no
    // manifest fields) must not surface as ghost rows.
    if (!builtin && record.source === "builtin" && record.version === "") return [];
    if (!builtin) return [record];
    seen[record.id] = true;
    return {
      ...builtin,
      enabled: record.enabled,
      quarantined: record.quarantined,
      lastError: record.lastError,
      installedAt: record.installedAt,
    };
  });
  for (const builtin of BUILTIN_PLUGINS) {
    if (!seen[builtin.info.id]) merged.push(builtin.info);
  }
  return merged;
}

/** Builtins carry no manifest fields in their backend record, so the loader
 *  needs the in-tree manifest/activate pair when the id matches one. */
function loadableFor(plugin: PluginInfo, info: PluginInfo) {
  const builtin = BUILTIN_PLUGINS.find((b) => b.info.id === plugin.id);
  return { info, manifest: builtin?.manifest, builtinActivate: builtin?.builtinActivate };
}

// Native writes can start out of order. Serialize only the writes for one
// plugin, so a slow activation never blocks a later disable or uninstall.
const writes = new Map<string, { write: Promise<PluginInfo | void>; removing: boolean }>();
let refreshSequence = 0;

async function changePlugin(
  plugin: PluginInfo,
  action: "enable" | "disable" | "retry" | "uninstall",
  deleteData = false,
): Promise<void> {
  const { id } = plugin;
  const previous = writes.get(id);
  // plugin_set_enabled is an upsert. A click on the row awaiting removal
  // must not recreate the record after the uninstall has deleted it.
  if (previous?.removing) return;
  const persist = async () => {
    if (action === "uninstall") {
      unloadPlugin(id);
      await ipc.pluginUninstall(id, deleteData);
      prunePluginRuntimeState(id);
      return;
    }
    // Enabling also clears quarantine and lastError for an explicit retry.
    const info = await ipc.pluginSetEnabled(id, action !== "disable");
    if (!info.enabled) return unloadPlugin(id);
    return info;
  };
  const write = (previous?.write ?? Promise.resolve()).then(persist, persist);
  writes.set(id, { write, removing: action === "uninstall" });
  const current = () => writes.get(id)?.write === write;
  try {
    const info = await write;
    if (info && current()) {
      const activate = action === "retry" ? reloadPlugin : loadPlugin;
      await activate(loadableFor(plugin, info));
    }
    if (current()) await usePluginsStore.getState().refresh();
  } catch (error) {
    // A superseded write may have persisted without refreshing the row.
    if (current() && previous) await usePluginsStore.getState().refresh();
    if (current()) usePluginsStore.setState({ error: String(error) });
  } finally {
    if (current()) writes.delete(id);
  }
}

export const usePluginsStore = create<PluginsStore>((set, get) => ({
  installed: [],
  loaded: false,
  error: null,
  installing: null,

  refresh: async () => {
    const sequence = ++refreshSequence;
    try {
      // Self-heal: if the startup bootstrap gave up (backend lost the
      // startup race), opening 插件管理 re-runs it so enabled plugins
      // activate instead of only showing a persisted "on" switch.
      if (!pluginsBootstrapped()) {
        await bootstrapPlugins(ipcBackend, BUILTIN_PLUGINS).catch(() => {});
      }
      const installed = await ipc.pluginList();
      if (sequence === refreshSequence) set({ installed: withBuiltins(installed), loaded: true, error: null });
    } catch (error) {
      if (sequence === refreshSequence) set({ error: String(error), loaded: true });
    }
  },

  installFromDirectory: async () => {
    const path = await pickDirectory(i18n.t("plugins.installPickTitle"));
    if (!path) return;
    set({ installing: { done: 0, total: 0 } });
    const unlisten = await listenPluginInstallProgress((p) => {
      set({ installing: { done: p.done, total: p.total } });
    });
    try {
      const info = await ipc.pluginInstallFromPath(path);
      // reloadPlugin, not loadPlugin: installing from a directory over an
      // existing id is an update of a possibly-running plugin, and loadPlugin
      // early-returns for an already-active id (the user then kept the old
      // code until an app restart).
      if (info.enabled) await reloadPlugin({ info });
      await get().refresh();
    } catch (error) {
      set({ error: String(error) });
    } finally {
      unlisten();
      set({ installing: null });
    }
  },

  setEnabled: (plugin, enabled) => changePlugin(plugin, enabled ? "enable" : "disable"),
  retry: plugin => changePlugin(plugin, "retry"),
  uninstall: (plugin, deleteData) => changePlugin(plugin, "uninstall", deleteData),
}));
