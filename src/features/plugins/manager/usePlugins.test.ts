import { beforeEach, describe, expect, it, vi } from "vitest";
import type { PluginInfo } from "@/lib/ipc";
import type { PluginInstallProgress } from "@/lib/events";

const pluginList = vi.fn(async (): Promise<PluginInfo[]> => []);
const pluginInstallFromPath = vi.fn();
const pluginUninstall = vi.fn(async (_id: string, _deleteData: boolean) => {});
const pluginSetEnabled = vi.fn(async (id: string, enabled: boolean) =>
  info({ id, enabled, quarantined: false, lastError: null }),
);
vi.mock("@/lib/ipc", () => ({
  ipc: {
    pluginList: () => pluginList(),
    pluginInstallFromPath: (path: string) => pluginInstallFromPath(path),
    pluginUninstall: (id: string, deleteData: boolean) => pluginUninstall(id, deleteData),
    pluginSetEnabled: (id: string, enabled: boolean) => pluginSetEnabled(id, enabled),
  },
}));

const pickDirectory = vi.fn(async (_title: string): Promise<string | null> => "/tmp/plugin");
vi.mock("@/lib/platform", () => ({
  pickDirectory: (title: string) => pickDirectory(title),
}));

let progressCb: ((p: PluginInstallProgress) => void) | null = null;
const unlisten = vi.fn();
vi.mock("@/lib/events", () => ({
  listenPluginInstallProgress: vi.fn(async (cb: (p: PluginInstallProgress) => void) => {
    progressCb = cb;
    return unlisten;
  }),
}));

const loadPlugin = vi.fn(async (_args: unknown) => {});
const reloadPlugin = vi.fn(async (_args: unknown) => {});
vi.mock("../runtime/loader", () => ({
  bootstrapPlugins: vi.fn(async () => []),
  getPluginStatesSnapshot: () => [],
  ipcBackend: {},
  loadPlugin: (args: unknown) => loadPlugin(args),
  reloadPlugin: (args: unknown) => reloadPlugin(args),
  // Already bootstrapped: refresh() under test never re-kicks bootstrap.
  pluginsBootstrapped: () => true,
  prunePluginRuntimeState: vi.fn(),
  subscribePluginStates: () => () => {},
  unloadPlugin: vi.fn(),
}));

vi.mock("../builtin", () => ({ BUILTIN_PLUGINS: [] }));
vi.mock("@/lib/i18n", () => ({ default: { t: (key: string) => key } }));

// vi.mock calls above are hoisted, so this static import sees the mocks.
import { usePluginsStore } from "./usePlugins";
import { prunePluginRuntimeState, unloadPlugin } from "../runtime/loader";

function info(over: Partial<PluginInfo> = {}): PluginInfo {
  return {
    id: "p",
    name: "P",
    version: "1.0.0",
    description: "",
    author: "",
    tier: "js",
    source: "local",
    enabled: true,
    quarantined: false,
    lastError: null,
    permissions: [],
    installedAt: 0,
    minAppVersion: null,
    icon: null,
    screenshots: [],
    ...over,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  progressCb = null;
  usePluginsStore.setState({ installed: [], loaded: false, error: null, installing: null });
});

describe("installFromDirectory", () => {
  it("tracks copy progress and clears it when the install resolves", async () => {
    const gate = Promise.withResolvers<PluginInfo>();
    pluginInstallFromPath.mockReturnValue(gate.promise);

    const pending = usePluginsStore.getState().installFromDirectory();
    await vi.waitFor(() => expect(progressCb).not.toBeNull());
    expect(usePluginsStore.getState().installing).toEqual({ done: 0, total: 0 });

    progressCb!({ done: 5, total: 10, finished: false });
    expect(usePluginsStore.getState().installing).toEqual({ done: 5, total: 10 });

    gate.resolve(info());
    await pending;
    expect(usePluginsStore.getState().installing).toBeNull();
    expect(unlisten).toHaveBeenCalledOnce();
    // Local install over an existing id must hot-reload too (same
    // already-active no-op bug as the marketplace update path).
    expect(reloadPlugin).toHaveBeenCalledOnce();
    expect(loadPlugin).not.toHaveBeenCalled();
    expect(pluginList).toHaveBeenCalled();
  });

  it("clears the installing state and surfaces the error when install fails", async () => {
    pluginInstallFromPath.mockRejectedValue(new Error("bad manifest"));

    await usePluginsStore.getState().installFromDirectory();

    expect(usePluginsStore.getState().installing).toBeNull();
    expect(usePluginsStore.getState().error).toContain("bad manifest");
    expect(unlisten).toHaveBeenCalledOnce();
  });

  it("does nothing when the picker is cancelled", async () => {
    pickDirectory.mockResolvedValueOnce(null);

    await usePluginsStore.getState().installFromDirectory();

    expect(usePluginsStore.getState().installing).toBeNull();
    expect(pluginInstallFromPath).not.toHaveBeenCalled();
  });
});

describe("retry", () => {
  it("clears the quarantine through the backend and reloads in place", async () => {
    pluginSetEnabled.mockResolvedValueOnce(info({ quarantined: false, lastError: null }));

    await usePluginsStore
      .getState()
      .retry(info({ quarantined: true, lastError: "Importing a module script failed." }));

    // Re-enabling is the backend's "trust it again" upsert (it clears
    // quarantined + lastError), so the retry path must go through it.
    expect(pluginSetEnabled).toHaveBeenCalledWith("p", true);
    expect(reloadPlugin).toHaveBeenCalledOnce();
    expect(loadPlugin).not.toHaveBeenCalled();
    expect(pluginList).toHaveBeenCalled();
  });

  it("surfaces a backend failure without touching the loader", async () => {
    pluginSetEnabled.mockRejectedValueOnce(new Error("no such plugin"));

    await usePluginsStore.getState().retry(info({ quarantined: true }));

    expect(reloadPlugin).not.toHaveBeenCalled();
    expect(usePluginsStore.getState().error).toContain("no such plugin");
  });
});

describe("plugin state writes", () => {
  it.each(["disable", "uninstall"])("orders %s after an in-flight retry without activating stale code", async action => {
    const pending = Promise.withResolvers<PluginInfo>();
    pluginSetEnabled.mockReturnValueOnce(pending.promise);
    const store = usePluginsStore.getState();
    const retry = store.retry(info({ quarantined: true }));
    const stop = action === "disable" ? store.setEnabled(info(), false) : store.uninstall(info(), false);
    // A write for another plugin can finish while p's IPC is still pending.
    await store.setEnabled(info({ id: "q" }), false);
    const before = pluginSetEnabled.mock.calls.slice();
    const removed = pluginUninstall.mock.calls.length;
    pending.resolve(info());
    await Promise.all([retry, stop]);
    expect(before).toEqual([["p", true], ["q", false]]);
    expect(removed).toBe(0);
    expect(reloadPlugin).not.toHaveBeenCalled();
    expect(unloadPlugin).toHaveBeenCalledWith("p");
    if (action === "disable") {
      expect(pluginSetEnabled).toHaveBeenLastCalledWith("p", false);
    } else {
      expect(pluginUninstall).toHaveBeenCalledWith("p", false);
      expect(prunePluginRuntimeState).toHaveBeenCalledWith("p");
    }
  });

  it("lets a disable cancel a slow activation without waiting for it to complete", async () => {
    const loading = Promise.withResolvers<void>();
    const started = Promise.withResolvers<void>();
    loadPlugin.mockImplementationOnce(() => {
      started.resolve();
      return loading.promise;
    });
    const store = usePluginsStore.getState();
    const enable = store.setEnabled(info(), true);
    await started.promise;
    await store.setEnabled(info(), false);
    expect(unloadPlugin).toHaveBeenCalledWith("p");
    loading.resolve();
    await enable;
    expect(pluginList).toHaveBeenCalledOnce();
  });

  it("continues with a queued enable after a failed write", async () => {
    const pending = Promise.withResolvers<PluginInfo>();
    pluginSetEnabled.mockReturnValueOnce(pending.promise);
    const store = usePluginsStore.getState();
    const disable = store.setEnabled(info(), false);
    const enable = store.setEnabled(info(), true);
    pending.reject(new Error("busy"));
    await Promise.all([disable, enable]);
    expect(pluginSetEnabled.mock.calls).toEqual([["p", false], ["p", true]]);
    expect(unloadPlugin).not.toHaveBeenCalled();
    expect(loadPlugin).toHaveBeenCalledOnce();
    expect(usePluginsStore.getState().error).toBeNull();
  });

  it("shows the persisted switch and error if a queued disable fails", async () => {
    const enabled = info();
    pluginSetEnabled.mockResolvedValueOnce(enabled).mockRejectedValueOnce(new Error("disable failed"));
    pluginList.mockResolvedValueOnce([enabled]);
    const store = usePluginsStore.getState();
    await Promise.all([store.setEnabled(enabled, true), store.setEnabled(enabled, false)]);
    expect(loadPlugin).not.toHaveBeenCalled();
    expect(usePluginsStore.getState().installed).toEqual([enabled]);
    expect(usePluginsStore.getState().error).toContain("disable failed");
  });

  it("ignores stale row actions until uninstall finishes", async () => {
    const pending = Promise.withResolvers<void>();
    pluginUninstall.mockReturnValueOnce(pending.promise);
    const store = usePluginsStore.getState();
    const remove = store.uninstall(info(), false);
    const click = store.setEnabled(info(), true);
    pending.resolve();
    await Promise.all([remove, click]);
    expect(pluginSetEnabled).not.toHaveBeenCalled();
    expect(loadPlugin).not.toHaveBeenCalled();
    expect(prunePluginRuntimeState).toHaveBeenCalledWith("p");
  });

  it("does not overwrite a disabled switch with an earlier list response", async () => {
    const pending = Promise.withResolvers<PluginInfo[]>();
    const disabled = info({ enabled: false });
    pluginList.mockReturnValueOnce(pending.promise).mockResolvedValueOnce([disabled]);
    const store = usePluginsStore.getState();
    const before = store.refresh();
    await store.setEnabled(info(), false);
    pending.resolve([info()]);
    await before;
    expect(usePluginsStore.getState().installed).toEqual([disabled]);
  });
});
