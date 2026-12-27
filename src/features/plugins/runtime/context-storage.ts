import i18n from "@/lib/i18n";
import { networkGrantAllows } from "@ccgui/plugin-sdk";
import type { AssetDirectoryGrant, AssetFileGrant, PluginContext } from "@ccgui/plugin-sdk";
import { directoryAssetUrl, fileAssetUrl, remoteAssetUrl } from "./asset-url";
import { withAuthorizedHostInvoke } from "./hardening";
import type { ContextScope, DocumentStorageLocationResponse } from "./context";

export class DocumentStorageConflictError extends Error {
  readonly code = "DOCUMENT_STORAGE_CONFLICT";

  constructor(readonly currentVersion: string | null) {
    super(
      `document storage version conflict (current: ${currentVersion ?? "missing"})`,
    );
    this.name = "DocumentStorageConflictError";
  }
}

function sdkLocation(location: DocumentStorageLocationResponse) {
  return { kind: location.kind, path: location.displayPath };
}

export function createDocumentStorage({ id, backend, requirePermission }: ContextScope): Pick<PluginContext, "documentStorage"> {
  return {
    documentStorage: {
      async getLocation() {
        requirePermission("plugin.storage");
        return sdkLocation(await withAuthorizedHostInvoke(() => backend.documentStorageGetLocation(id)));
      },
      async selectLocation(kind) {
        requirePermission("plugin.storage");
        let customPath: string | null = null;
        if (kind === "custom") {
          customPath = await withAuthorizedHostInvoke(() => backend.pickDirectory());
          if (customPath === null) throw new Error("document storage directory selection cancelled");
        }
        return sdkLocation(await withAuthorizedHostInvoke(() =>
          backend.documentStorageSelectLocation(id, kind, customPath),
        ));
      },
      async readText(relativePath) {
        requirePermission("plugin.storage");
        return withAuthorizedHostInvoke(() => backend.documentStorageReadText(id, relativePath));
      },
      async writeTextAtomic(relativePath, content, expectedVersion) {
        requirePermission("plugin.storage");
        const result = await withAuthorizedHostInvoke(() => backend.documentStorageWriteTextAtomic(
          id,
          relativePath,
          content,
          expectedVersion,
        ));
        if (result.status === "conflict") {
          throw new DocumentStorageConflictError(result.currentVersion);
        }
        return { version: result.version };
      },
      async remove(relativePath, expectedVersion) {
        requirePermission("plugin.storage");
        const result = await withAuthorizedHostInvoke(() => backend.documentStorageRemove(
          id,
          relativePath,
          expectedVersion ?? null,
        ));
        if (result.status === "conflict") {
          throw new DocumentStorageConflictError(result.currentVersion);
        }
      },
      async list(prefix) {
        requirePermission("plugin.storage");
        return withAuthorizedHostInvoke(() => backend.documentStorageList(id, prefix));
      },
    },
  };
}

export function createAssets({ id, manifest, backend, requirePermission }: ContextScope): Pick<PluginContext, "assets" | "shell"> {
  return {
    assets: {
      bundleUrl(relativePath) {
        requirePermission("assets:bundle");
        return fileAssetUrl(id, "bundle", relativePath);
      },
      documentUrl(relativePath) {
        requirePermission("plugin.storage");
        return fileAssetUrl(id, "doc", relativePath);
      },
      remoteUrl(url) {
        if (typeof url !== "string") throw new Error("asset URL must be an HTTP(S) string");
        const parsed = new URL(url);
        if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
          throw new Error("asset URL must use HTTP or HTTPS");
        }
        if (parsed.username || parsed.password) {
          throw new Error("asset URL credentials are not allowed");
        }
        if (!networkGrantAllows(manifest.permissions, parsed.href)) {
          throw new Error(`[plugins] "${id}" asset request matches no declared network: grant`);
        }
        return remoteAssetUrl(id, parsed);
      },
      async grantDirectory() {
        requirePermission("assets:directory");
        const title = i18n.t("plugins.assetPickTitle");
        const path = await withAuthorizedHostInvoke(() => backend.pickDirectory(title));
        if (path === null) throw new Error("asset directory selection cancelled");
        return withAuthorizedHostInvoke(() => backend.bridgeInvoke(
          "plugin_asset_grant_directory", { pluginId: id, path },
        )) as Promise<AssetDirectoryGrant>;
      },
      async grantFile(options) {
        requirePermission("assets:directory");
        const title = options?.title ?? i18n.t("plugins.assetFilePickTitle");
        const filters = options?.filters ?? [];
        const path = await withAuthorizedHostInvoke(() => backend.pickFile(title, filters));
        if (path === null) return null;
        return withAuthorizedHostInvoke(() => backend.bridgeInvoke(
          "plugin_asset_grant_file", { pluginId: id, path },
        )) as Promise<AssetFileGrant>;
      },
      async listDirectories() {
        requirePermission("assets:directory");
        return withAuthorizedHostInvoke(() => backend.bridgeInvoke(
          "plugin_asset_list_directories", { pluginId: id },
        )) as Promise<AssetDirectoryGrant[]>;
      },
      async revokeDirectory(grantId) {
        requirePermission("assets:directory");
        if (typeof grantId !== "string") throw new Error("asset grant id must be a string");
        await withAuthorizedHostInvoke(() => backend.bridgeInvoke(
          "plugin_asset_revoke_directory", { pluginId: id, grantId },
        ));
      },
      directoryUrl(grantId, relativePath) {
        requirePermission("assets:directory");
        return directoryAssetUrl(id, grantId, relativePath);
      },
    },
    shell: {
      async revealPath(path) {
        if (!manifest.permissions.includes("plugin.storage") && !manifest.permissions.includes("assets:directory")) {
          throw new Error(`[plugins] "${id}" revealPath requires plugin.storage or assets:directory`);
        }
        if (typeof path !== "string") throw new Error("reveal path must be a string");
        await withAuthorizedHostInvoke(() => backend.bridgeInvoke(
          "plugin_reveal_path", { pluginId: id, path },
        ));
      },
    },
  };
}

export function createPersistence({ id, backend, requirePermission }: ContextScope): Pick<PluginContext, "storage"> {
  return {
    storage: {
      async get<T>(key: string): Promise<T | null> {
        requirePermission("storage");
        const value = await withAuthorizedHostInvoke(() => backend.get(id, key));
        return (value ?? null) as T | null;
      },
      async set(key, value) {
        requirePermission("storage");
        await withAuthorizedHostInvoke(() => backend.set(id, key, value));
      },
      async delete(key) {
        requirePermission("storage");
        await withAuthorizedHostInvoke(() => backend.delete(id, key));
      },
    },
  };
}
