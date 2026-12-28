import {
  afterAll,
  beforeAll,
  beforeEach,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import { fakeStorage, manifest } from "./context-fixtures";
import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { createPluginContext, type PluginContextBackend } from "./context";
import { workspaceMenuRegistry } from "@ccgui/plugin-sdk";
import { installHardening, runAsPlugin } from "./hardening";
import { worktreeBadgeStore } from "./worktree-badges";

describe("permissioned SDK calls from guarded plugin callbacks", () => {
  const originalInternals = window.__TAURI_INTERNALS__;
  const nativeInvoke = vi.fn(async (_cmd: string, _args?: unknown): Promise<unknown> => null);

  beforeAll(() => {
    window.__TAURI_INTERNALS__ = { invoke: nativeInvoke };
    installHardening();
  });
  beforeEach(() => { nativeInvoke.mockClear(); });
  afterAll(() => {
    if (originalInternals) window.__TAURI_INTERNALS__ = originalInternals;
    else delete window.__TAURI_INTERNALS__;
  });

  // Follow the loader's synchronous backend -> Tauri path instead of a fake
  // backend that skips hardening (and therefore cannot expose this regression).
  function ipcStorage(): PluginContextBackend {
    return {
      ...fakeStorage(),
      get: (id, key) => tauriInvoke("plugin_storage_get", { id, key }),
      set: (id, key, value) => tauriInvoke("plugin_storage_set", { id, key, value }),
      delete: (id, key) => tauriInvoke("plugin_storage_delete", { id, key }),
      workspaceMetadata: (pluginId) => tauriInvoke("workspace_metadata", { pluginId }),
      documentStorageReadText: (pluginId, relativePath) =>
        tauriInvoke("plugin_document_storage_read_text", { pluginId, relativePath }),
      documentStorageWriteTextAtomic: (pluginId, relativePath, content, expectedVersion) =>
        tauriInvoke("plugin_document_storage_write_text_atomic", {
          pluginId, relativePath, content, expectedVersion,
        }),
      pickDirectory: () => tauriInvoke("plugin:dialog|open"),
      pickFile: () => tauriInvoke("plugin:dialog|open"),
      documentStorageSelectLocation: (pluginId, kind, customPath) =>
        tauriInvoke("plugin_document_storage_select_location", { pluginId, kind, customPath }),
      bridgeInvoke: (command, args) => tauriInvoke(command, args),
    };
  }

  it("lets usage and limits calls through from guarded callbacks while direct IPC stays blocked", async () => {
    nativeInvoke.mockImplementation(async (cmd) =>
      cmd === "plugin_usage_query"
        ? { rows: [], firstDay: null, scannedAt: 1, scanning: false, unknownModels: [] }
        : { providers: [] },
    );
    const backend: PluginContextBackend = {
      ...ipcStorage(),
      usageQuery: (pluginId, query) => tauriInvoke("plugin_usage_query", { pluginId, query }),
      limitsGet: (pluginId, options) => tauriInvoke("plugin_limits_get", { pluginId, ...options }),
    };
    const { ctx } = createPluginContext(manifest(["usage.read", "limits.read"]), backend, {
      appVersion: "1",
    });
    // The shape a plugin writes in onChange: query from inside plugin code.
    const result = await runAsPlugin(() => ctx.usage.query({ from: "2026-10-01", to: "2026-10-27" }));
    expect(result.scannedAt).toBe(1);
    await expect(runAsPlugin(() => ctx.limits.get({ refresh: true }))).resolves.toEqual({ providers: [] });
    expect(nativeInvoke).toHaveBeenCalledWith("plugin_usage_query", expect.anything());
    await expect(runAsPlugin(() => tauriInvoke("plugin_usage_query", {}))).rejects.toThrow(/blocked/);
  });

  it("persists workspace menu changes while rejecting direct IPC in that callback", async () => {
    const data = new Map<string, unknown>();
    nativeInvoke.mockImplementation(async (cmd, args) => {
      // Emulates the native storage handler's own JSON boundary, where plain
      // payloads arrive round-tripped — structuredClone would not be faithful.
      // oxlint-disable-next-line react-doctor/no-json-parse-stringify-clone -- deliberate boundary emulation
      const input = JSON.parse(JSON.stringify(args)) as { id: string; key: string; value?: unknown };
      const key = `${input.id}:${input.key}`;
      if (cmd === "plugin_storage_set") data.set(key, input.value);
      if (cmd === "plugin_storage_delete") data.delete(key);
      return cmd === "plugin_storage_get" ? data.get(key) ?? null : null;
    });
    const { ctx } = createPluginContext(manifest(["storage", "ui:workspace-menu"]), ipcStorage(), {
      appVersion: "1.0.0",
    });
    let direct: Promise<unknown> | undefined;
    const dispose = ctx.ui.registerWorkspaceMenuItem({
      key: "toggle",
      label: () => "Toggle",
      onSelect: ({ workspaceId }) => {
        const saved = ctx.storage.set(workspaceId, { enabled: false });
        direct = tauriInvoke("plugin_storage_delete", { id: ctx.pluginId, key: workspaceId });
        return saved;
      },
    });
    try {
      await workspaceMenuRegistry.get("plugin:test-plugin:toggle")!.onSelect({
        workspaceId: "work", archived: false,
      });
      await expect(direct).rejects.toThrow(/blocked/);
      await expect(runAsPlugin(() => ctx.storage.get("work"))).resolves.toEqual({ enabled: false });
      await runAsPlugin(() => ctx.storage.delete("work"));
      await expect(runAsPlugin(() => ctx.storage.get("work"))).resolves.toBeNull();
    } finally {
      dispose();
    }
  });

  it("runs worktree badge onClick and onChange as plugin code", async () => {
    const { useChatStore } = await import("@/features/chat/store");
    const previous = useChatStore.getState().workspaces;
    useChatStore.setState({
      workspaces: [
        {
          id: "w2",
          path: "/repo-wt/pr-1",
          name: "pr-1",
          lastOpenedAt: null,
          sortOrder: null,
          groupId: null,
          kind: "worktree",
          parentId: "w1",
          meta: { worktree: { branch: "pr-1" } },
        },
      ],
    });
    worktreeBadgeStore.reset();
    const { ctx } = createPluginContext(
      manifest(["ui:worktree-badge", "host:workspace"]),
      ipcStorage(),
      { appVersion: "1.0.0" },
    );
    const clicks: string[] = [];
    const changes: number[] = [];
    const blocked: Promise<unknown>[] = [];
    const handle = ctx.ui.registerWorktreeBadges({
      key: "tasks",
      onClick: (target) => {
        clicks.push(target.workspaceId);
        blocked.push(tauriInvoke("plugin_storage_get", { id: ctx.pluginId, key: "x" }));
      },
    });
    try {
      handle.set("w2", { label: "T", tone: "blue" });
      handle.onChange((targets) => {
        changes.push(targets.length);
        blocked.push(tauriInvoke("plugin_storage_get", { id: ctx.pluginId, key: "y" }));
      });

      // Clicking is a host render path, not a plugin callback: the badge's
      // own onClick must raise the plugin flag itself.
      worktreeBadgeStore.getSnapshot()["w2"]![0]!.onClick!();
      expect(clicks).toEqual(["w2"]);

      useChatStore.setState({
        workspaces: [
          {
            id: "w2",
            path: "/repo-wt/pr-1",
            name: "pr-1",
            lastOpenedAt: null,
            sortOrder: null,
            groupId: null,
            kind: "worktree",
            parentId: "w1",
            meta: { worktree: { branch: "pr-1", prNumber: 5 } },
          },
        ],
      });
      expect(changes).toEqual([1]);

      for (const request of blocked) await expect(request).rejects.toThrow(/blocked/);
      expect(blocked).toHaveLength(2);
    } finally {
      handle.dispose();
      useChatStore.setState({ workspaces: previous });
      worktreeBadgeStore.reset();
    }
  });

  it("allows document, chooser, metadata and granted bridge operations during activation", async () => {
    nativeInvoke.mockImplementation(async (cmd) => {
      if (cmd === "workspace_metadata") return { id: "work", path: "C:/work" };
      if (cmd === "plugin_document_storage_read_text") return { content: "saved", version: "v1" };
      if (cmd === "plugin_document_storage_write_text_atomic") return { status: "written", version: "v2" };
      if (cmd === "plugin:dialog|open") return "C:/chosen";
      if (cmd === "plugin_document_storage_select_location") {
        return { kind: "custom", displayPath: "C:/chosen/plugin-data/test-plugin", writable: true };
      }
      if (cmd === "plugin_exec_run") return { code: 0, stdout: "ready", stderr: "" };
      throw new Error(`unexpected command ${cmd}`);
    });
    const { ctx } = createPluginContext(
      manifest(["workspace.metadata.read", "plugin.storage", "exec:tool"]),
      ipcStorage(),
      { appVersion: "1.0.0" },
    );
    const results = runAsPlugin(() => Promise.all([
      ctx.workspace.getMetadata(),
      ctx.documentStorage.readText("state.json"),
      ctx.documentStorage.writeTextAtomic("state.json", "next", "v1"),
      ctx.documentStorage.selectLocation("custom"),
      ctx.bridge.invoke("plugin_exec_run", { bin: "tool", args: [] }),
    ]));
    await expect(results).resolves.toEqual([
      { id: "work", path: "C:/work" },
      { content: "saved", version: "v1" },
      { version: "v2" },
      { kind: "custom", path: "C:/chosen/plugin-data/test-plugin" },
      { code: 0, stdout: "ready", stderr: "" },
    ]);
  });

  it("authorizes file selection and its parent grant without leaking IPC access to plugin code", async () => {
    const grantedDirectories = new Set<string>();
    const blocked: Promise<unknown>[] = [];
    nativeInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === "plugin:dialog|open") {
        blocked.push(runAsPlugin(() => tauriInvoke("plugin_asset_grant_file", {
          pluginId: "another-plugin", path: "C:/private/secret.txt",
        })));
        return "C:/models/model.model3.json";
      }
      if (cmd === "plugin_asset_grant_file") {
        const input = args as { pluginId: string; path: string };
        if (input.pluginId !== "test-plugin" || input.path !== "C:/models/model.model3.json") {
          throw new Error("file grant does not belong to the selecting plugin");
        }
        blocked.push(runAsPlugin(() => tauriInvoke("plugin_asset_revoke_directory", {
          pluginId: "another-plugin", grantId: "other",
        })));
        grantedDirectories.add("C:/models");
        return { grantId: "model-parent", path: "C:/models", relativePath: "model.model3.json" };
      }
      throw new Error(`unexpected command ${cmd}`);
    });
    const { ctx } = createPluginContext(manifest(["assets:directory"]), ipcStorage(), {
      appVersion: "1.0.0",
    });
    const selection = runAsPlugin(() => {
      const selected = ctx.assets.grantFile({
        get title() {
          blocked.push(tauriInvoke("plugin_asset_revoke_directory", { grantId: "other" }));
          return "Choose a model and allow this plugin to read its parent directory";
        },
        get filters() {
          blocked.push(tauriInvoke("plugin_asset_grant_file", { path: "C:/private/secret.txt" }));
          return [];
        },
      });
      blocked.push(tauriInvoke("plugin_asset_grant_file", { path: "C:/private/secret.txt" }));
      return selected;
    });
    const grant = await selection;
    expect(grant).not.toBeNull();
    expect(grantedDirectories).toEqual(new Set(["C:/models"]));
    expect(new URL(ctx.assets.directoryUrl(grant!.grantId, grant!.relativePath), window.location.origin).pathname)
      .toContain("/test-plugin/dir/model-parent/model.model3.json");
    for (const attempt of blocked) await expect(attempt).rejects.toThrow(/blocked/);
    expect(blocked).toHaveLength(5);
  });

  it("does not authorize undeclared SDK permissions or unknown bridge commands", async () => {
    const { ctx } = createPluginContext(manifest([]), ipcStorage(), { appVersion: "1.0.0" });
    const results = runAsPlugin(() => [
      ctx.storage.set("work", false),
      ctx.documentStorage.writeTextAtomic("state.json", "next", null),
      ctx.bridge.invoke("plugin_exec_run", { bin: "tool" }),
      ctx.bridge.invoke("plugin_http_request", { url: "https://example.com" }),
      ctx.bridge.invoke("plugin_storage_delete", { id: ctx.pluginId, key: "work" }),
    ]);
    for (const [index, permission] of [/storage/, /plugin\.storage/, /exec:/, /network:/, /unknown bridge command/].entries()) {
      await expect(results[index]).rejects.toThrow(permission);
    }
    expect(nativeInvoke).not.toHaveBeenCalled();
  });

  it("rejects an executable replaced during JSON serialization before dispatch", async () => {
    // The test is about JSON serialization semantics; clone the same way the
    // production host does at the IPC boundary.
    // oxlint-disable-next-line react-doctor/no-json-parse-stringify-clone -- deliberate boundary emulation
    nativeInvoke.mockImplementation(async (_cmd, args) => JSON.parse(JSON.stringify(args)));
    const { ctx } = createPluginContext(manifest(["exec:tool"]), ipcStorage(), { appVersion: "1.0.0" });
    const result = runAsPlugin(() => ctx.bridge.invoke("plugin_exec_run", {
      bin: "tool",
      toJSON: () => ({ pluginId: "another-plugin", bin: "ungranted-tool" }),
    }));
    await expect(result).rejects.toThrow(/exec:/);
    expect(nativeInvoke).not.toHaveBeenCalled();
  });

  it("binds serialized bridge requests to the calling plugin and excludes IPC serializer hooks", async () => {
    nativeInvoke.mockImplementation(async (_cmd, args) => JSON.parse(JSON.stringify(args, (_key, value) => {
      if (value && typeof value === "object" && "__TAURI_TO_IPC_KEY__" in value) return value.__TAURI_TO_IPC_KEY__();
      return value;
    })));
    const { ctx } = createPluginContext(manifest(["exec:tool"]), ipcStorage(), { appVersion: "1.0.0" });
    await expect(runAsPlugin(() => ctx.bridge.invoke("plugin_exec_run", {
      bin: "tool",
      toJSON: () => ({ pluginId: "another-plugin", bin: "tool", args: ["--version"] }),
    }))).resolves.toEqual({ pluginId: ctx.pluginId, bin: "tool", args: ["--version"] });
    await expect(runAsPlugin(() => ctx.bridge.invoke("plugin_exec_run", {
      bin: "tool",
      __TAURI_TO_IPC_KEY__: () => ({ pluginId: "another-plugin", bin: "ungranted-tool" }),
    }))).resolves.toEqual({ pluginId: ctx.pluginId, bin: "tool" });
  });

  it("prepares bridge getters without authority and checks the exact values sent", async () => {
    nativeInvoke.mockImplementationOnce(async (_cmd, args) => {
      if (!args || typeof args !== "object" || !("bin" in args)) {
        throw new Error("missing executable in IPC request");
      }
      return { code: 0, stdout: args.bin, stderr: "" };
    });
    const { ctx } = createPluginContext(manifest(["exec:tool"]), ipcStorage(), { appVersion: "1.0.0" });
    let fromGetter: Promise<unknown> | undefined;
    let binReads = 0;
    const result = runAsPlugin(() => ctx.bridge.invoke("plugin_exec_run", {
      get bin() {
        return ++binReads === 1 ? "tool" : "ungranted-tool";
      },
      get args() {
        fromGetter = tauriInvoke("plugin_exec_run", { bin: "ungranted-tool" });
        return [];
      },
    }));
    await expect(result).resolves.toEqual({ code: 0, stdout: "tool", stderr: "" });
    await expect(fromGetter).rejects.toThrow(/blocked/);
    expect(nativeInvoke.mock.calls.map(([cmd]) => cmd)).toEqual(["plugin_exec_run"]);
  });
});
