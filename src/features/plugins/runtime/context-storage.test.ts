import { describe, expect, it } from "vitest";
import { fakeStorage, manifest } from "./context-fixtures";
import { createPluginContext, DocumentStorageConflictError } from "./context";

describe("createPluginContext", () => {
  it("denies resource and reveal access without their source permissions", async () => {
    const { ctx } = createPluginContext(manifest([]), fakeStorage(), { appVersion: "1.0.0" });
    expect(() => ctx.assets.bundleUrl("assets/icon.png")).toThrow(/assets:bundle/);
    expect(() => ctx.assets.documentUrl("settings.jsonc")).toThrow(/plugin\.storage/);
    expect(() => ctx.assets.directoryUrl("grant-one", "model.json")).toThrow(/assets:directory/);
    await expect(ctx.assets.grantDirectory()).rejects.toThrow(/assets:directory/);
    await expect(ctx.assets.listDirectories()).rejects.toThrow(/assets:directory/);
    await expect(ctx.assets.revokeDirectory("grant-one")).rejects.toThrow(/assets:directory/);
    await expect(ctx.shell.revealPath("C:/private/file.txt")).rejects.toThrow(
      /plugin\.storage|assets:directory/,
    );
  });

  it("does not grant directory access when the picker is cancelled", async () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["assets:directory"]), backend, {
      appVersion: "1.0.0",
    });
    backend.pickDirectory.mockResolvedValueOnce(null);
    await expect(ctx.assets.grantDirectory()).rejects.toThrow(/cancel/i);
    expect(backend.bridgeInvoke).not.toHaveBeenCalled();
  });

  it("denies file selection before opening the picker without directory permission", async () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest([]), backend, { appVersion: "1.0.0" });
    await expect(ctx.assets.grantFile()).rejects.toThrow(/assets:directory/);
    expect(backend.pickFile).not.toHaveBeenCalled();
    expect(backend.bridgeInvoke).not.toHaveBeenCalled();
  });

  it("returns null without granting access when file selection is cancelled", async () => {
    const backend = fakeStorage();
    backend.pickFile.mockResolvedValueOnce(null);
    const { ctx } = createPluginContext(manifest(["assets:directory"]), backend, {
      appVersion: "1.0.0",
    });
    await expect(ctx.assets.grantFile()).resolves.toBeNull();
    expect(backend.bridgeInvoke).not.toHaveBeenCalled();
  });

  it("rejects the native file picker error without attempting a grant", async () => {
    const backend = fakeStorage();
    const error = new Error("native file picker unavailable");
    backend.pickFile.mockRejectedValueOnce(error);
    const { ctx } = createPluginContext(manifest(["assets:directory"]), backend, {
      appVersion: "1.0.0",
    });
    await expect(ctx.assets.grantFile()).rejects.toBe(error);
    expect(backend.bridgeInvoke).not.toHaveBeenCalled();
  });

  it("rejects a failed parent-directory grant instead of reporting file selection success", async () => {
    const backend = fakeStorage();
    const error = new Error("selected parent directory is denied");
    backend.bridgeInvoke.mockRejectedValueOnce(error);
    const { ctx } = createPluginContext(manifest(["assets:directory"]), backend, {
      appVersion: "1.0.0",
    });
    await expect(ctx.assets.grantFile()).rejects.toBe(error);
  });

  it("keeps remote resource URLs behind exact host and port grants", () => {
    const { ctx } = createPluginContext(
      manifest(["network:assets.example:8443"]),
      fakeStorage(),
      { appVersion: "1.0.0" },
    );
    expect(() => ctx.assets.remoteUrl("https://assets.example/model.json")).toThrow(/network/);
    expect(() => ctx.assets.remoteUrl("https://child.assets.example:8443/model.json")).toThrow(
      /network/,
    );
    expect(() => ctx.assets.remoteUrl("file:///C:/private/model.json")).toThrow(/http/i);
    expect(() =>
      ctx.assets.remoteUrl("https://user:secret@assets.example:8443/model.json"),
    ).toThrow(/credential|user|password/i);
    const proxied = new URL(
      ctx.assets.remoteUrl("https://assets.example:8443/models/a/model.json?revision=2"),
      window.location.origin,
    );
    expect(proxied.hostname).not.toBe("assets.example");
    expect(proxied.pathname).toContain("/test-plugin/remote/");
    expect(new URL("textures/texture.png", proxied).pathname).toBe(
      proxied.pathname.replace("model.json", "textures/texture.png"),
    );
    expect(proxied.search).toBe("?revision=2");
  });

  it("storage round-trips through the backend in the plugin's namespace", async () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["storage"]), backend, { appVersion: "1.0.0" });
    await ctx.storage.set("k", { n: 1 });
    expect(backend.data.get("test-plugin:k")).toEqual({ n: 1 });
    expect(await ctx.storage.get("k")).toEqual({ n: 1 });
    await ctx.storage.delete("k");
    expect(await ctx.storage.get("k")).toBeNull();
  });

  it("routes workspace metadata and document storage through the plugin namespace", async () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(
      manifest(["workspace.metadata.read", "plugin.storage"]),
      backend,
      { appVersion: "1.0.0" },
    );

    await expect(ctx.workspace.getMetadata()).resolves.toEqual({
      id: "workspace-id",
      path: "C:/work",
    });
    expect(backend.workspaceMetadata).toHaveBeenCalledWith("test-plugin");

    await expect(ctx.documentStorage.getLocation()).resolves.toEqual({
      kind: "data",
      path: "C:/data/plugin-data/test-plugin",
    });
    await expect(ctx.documentStorage.readText("state.json")).resolves.toEqual({
      content: "saved",
      version: "v1",
    });
    await expect(ctx.documentStorage.writeTextAtomic("state.json", "next", "v1")).resolves.toEqual({
      version: "v2",
    });
    await ctx.documentStorage.remove("state.json");
    await expect(ctx.documentStorage.list("state")).resolves.toEqual(["one.txt"]);

    expect(backend.documentStorageGetLocation).toHaveBeenCalledWith("test-plugin");
    expect(backend.documentStorageReadText).toHaveBeenCalledWith("test-plugin", "state.json");
    expect(backend.documentStorageWriteTextAtomic).toHaveBeenCalledWith(
      "test-plugin",
      "state.json",
      "next",
      "v1",
    );
    expect(backend.documentStorageRemove).toHaveBeenCalledWith("test-plugin", "state.json", null);
    expect(backend.documentStorageList).toHaveBeenCalledWith("test-plugin", "state");
  });

  it("reports a stale document deletion as a typed storage conflict", async () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["plugin.storage"]), backend, {
      appVersion: "1.0.0",
    });

    backend.documentStorageRemove.mockResolvedValueOnce({
      status: "conflict",
      currentVersion: "v3",
    });
    await expect(ctx.documentStorage.remove("state.json", "v2")).rejects.toMatchObject({
      name: "DocumentStorageConflictError",
      code: "DOCUMENT_STORAGE_CONFLICT",
      currentVersion: "v3",
    });
  });

  it("uses the host chooser only for custom document storage and preserves cancellation", async () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest(["plugin.storage"]), backend, {
      appVersion: "1.0.0",
    });

    await expect(ctx.documentStorage.selectLocation("program")).resolves.toEqual({
      kind: "program",
      path: "C:/data/plugin-data/test-plugin",
    });
    expect(backend.pickDirectory).not.toHaveBeenCalled();
    expect(backend.documentStorageSelectLocation).toHaveBeenLastCalledWith(
      "test-plugin",
      "program",
      null,
    );

    await expect(ctx.documentStorage.selectLocation("custom")).resolves.toEqual({
      kind: "custom",
      path: "C:/chosen/plugin-data/test-plugin",
    });
    expect(backend.pickDirectory).toHaveBeenCalledTimes(1);
    expect(backend.documentStorageSelectLocation).toHaveBeenLastCalledWith(
      "test-plugin",
      "custom",
      "C:/chosen",
    );

    backend.pickDirectory.mockResolvedValueOnce(null);
    await expect(ctx.documentStorage.selectLocation("custom")).rejects.toThrow(/cancelled/i);
    expect(backend.documentStorageSelectLocation).toHaveBeenCalledTimes(2);
  });

  it("rejects structured document CAS conflicts as a typed error", async () => {
    const backend = fakeStorage();
    backend.documentStorageWriteTextAtomic.mockResolvedValueOnce({
      status: "conflict",
      currentVersion: "v2",
    });
    const { ctx } = createPluginContext(manifest(["plugin.storage"]), backend, {
      appVersion: "1.0.0",
    });

    const write = ctx.documentStorage.writeTextAtomic("state.json", "stale", "v1");
    await expect(write).rejects.toBeInstanceOf(DocumentStorageConflictError);
    await expect(write).rejects.toMatchObject({
      name: "DocumentStorageConflictError",
      code: "DOCUMENT_STORAGE_CONFLICT",
      currentVersion: "v2",
    });
  });

  it("rejects workspace and document access before calling the backend when permissions are absent", async () => {
    const backend = fakeStorage();
    const { ctx } = createPluginContext(manifest([]), backend, { appVersion: "1.0.0" });
    await expect(ctx.workspace.getMetadata()).rejects.toThrow(/workspace\.metadata\.read/);
    await expect(ctx.documentStorage.getLocation()).rejects.toThrow(/plugin\.storage/);
    expect(backend.workspaceMetadata).not.toHaveBeenCalled();
    expect(backend.documentStorageGetLocation).not.toHaveBeenCalled();
  });

  describe("bridge.invoke grant prechecks", () => {
    it("rejects plugin_http_request to a url with no matching network: grant, without IPC", async () => {
      const backend = fakeStorage();
      const { ctx } = createPluginContext(manifest([]), backend, { appVersion: "1.0.0" });
      await expect(
        ctx.bridge.invoke("plugin_http_request", {
          method: "GET",
          url: "http://127.0.0.1:7684/functions/tokentracker-user-status",
        }),
      ).rejects.toThrow(/network:/);
      expect(backend.bridgeInvoke).not.toHaveBeenCalled();
    });

    it("rejects plugin_http_request when the port falls outside the granted range", async () => {
      const backend = fakeStorage();
      const { ctx } = createPluginContext(manifest(["network:127.0.0.1:7680-7690"]), backend, {
        appVersion: "1.0.0",
      });
      await expect(
        ctx.bridge.invoke("plugin_http_request", { method: "GET", url: "http://127.0.0.1:8000/" }),
      ).rejects.toThrow(/network:/);
      expect(backend.bridgeInvoke).not.toHaveBeenCalled();
    });

    it("passes a granted http request through and injects pluginId", async () => {
      const backend = fakeStorage();
      backend.bridgeInvoke.mockResolvedValue({ status: 200, body: "{}" });
      const { ctx } = createPluginContext(manifest(["network:127.0.0.1:7680-7690"]), backend, {
        appVersion: "1.0.0",
      });
      const result = await ctx.bridge.invoke("plugin_http_request", {
        method: "GET",
        url: "http://127.0.0.1:7684/functions/tokentracker-user-status",
      });
      expect(result).toEqual({ status: 200, body: "{}" });
      expect(backend.bridgeInvoke).toHaveBeenCalledWith("plugin_http_request", {
        method: "GET",
        url: "http://127.0.0.1:7684/functions/tokentracker-user-status",
        pluginId: "test-plugin",
      });
    });

    it("rejects plugin_exec_run/spawn without a matching exec: grant, without IPC", async () => {
      const backend = fakeStorage();
      const { ctx } = createPluginContext(manifest(["exec:npm"]), backend, {
        appVersion: "1.0.0",
      });
      await expect(
        ctx.bridge.invoke("plugin_exec_run", { bin: "tokentracker", args: ["--version"] }),
      ).rejects.toThrow(/exec:/);
      await expect(
        ctx.bridge.invoke("plugin_exec_spawn", { bin: "tokentracker", args: ["serve"] }),
      ).rejects.toThrow(/exec:/);
      expect(backend.bridgeInvoke).not.toHaveBeenCalled();
    });

    it("passes a granted exec through and injects pluginId", async () => {
      const backend = fakeStorage();
      backend.bridgeInvoke.mockResolvedValue({ code: 0, stdout: "1.0.0", stderr: "" });
      const { ctx } = createPluginContext(manifest(["exec:tokentracker"]), backend, {
        appVersion: "1.0.0",
      });
      const result = await ctx.bridge.invoke("plugin_exec_run", {
        bin: "tokentracker",
        args: ["--version"],
        timeoutMs: 10000,
      });
      expect(result).toEqual({ code: 0, stdout: "1.0.0", stderr: "" });
      expect(backend.bridgeInvoke).toHaveBeenCalledWith("plugin_exec_run", {
        bin: "tokentracker",
        args: ["--version"],
        timeoutMs: 10000,
        pluginId: "test-plugin",
      });
    });

    it("rejects unknown bridge commands (cmd: mechanism is gone)", async () => {
      const backend = fakeStorage();
      const { ctx } = createPluginContext(
        manifest(["network:example.com", "exec:npm"]),
        backend,
        { appVersion: "1.0.0" },
      );
      await expect(ctx.bridge.invoke("tt_proxy", {})).rejects.toThrow(/unknown bridge command/);
      expect(backend.bridgeInvoke).not.toHaveBeenCalled();
    });
  });
});
