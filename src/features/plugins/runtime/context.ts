import * as React from "react";
import i18n from "@/lib/i18n";
import { isWeb } from "@/lib/transport";
import { SDK_VERSION } from "@ccgui/plugin-sdk";
import type {
  Disposer,
  PluginAgentCatalogEntry,
  PluginEngineCatalog,
  PluginEngineInfo,
  PluginModelCatalogResult,
  PluginWindowBounds,
  PluginWindowSnapshot,
  PluginWechatWindow,
  PluginContext,
  PluginManifest,
  WorkspaceMetadata,
} from "@ccgui/plugin-sdk";
import { assertPluginEmitTopic, pluginBus } from "./events";
import { runAsPlugin } from "./hardening";
import { createUsageCaps, type UsageBackend } from "./usage-bridge";
import {
  createPanelRegistrations,
  createStatusAndOverlay,
  createCommandsAndRenderers,
  createNavigation,
} from "./context-ui";
import { createDocumentStorage, createAssets, createPersistence } from "./context-storage";
import { createLifecycle, createWorkspaceActions, createSessions } from "./context-sessions";
import {
  createWindow,
  createModels,
  createAgentTools,
  createBridge,
} from "./context-host";

/** Storage transport the context talks to; the loader binds the IPC-backed
 *  implementation, tests bind fakes. */
export interface PluginStorageBackend {
  get(id: string, key: string): Promise<unknown>;
  set(id: string, key: string, value: unknown): Promise<void>;
  delete(id: string, key: string): Promise<void>;
}

export type DocumentStorageLocationResponse = {
  kind: "data" | "program" | "custom";
  displayPath: string;
  writable: boolean;
};

export type DocumentStorageWriteResponse =
  | { status: "written"; version: string }
  | { status: "conflict"; currentVersion: string | null };

export type DocumentStorageRemoveResponse =
  | { status: "removed" }
  | { status: "conflict"; currentVersion: string | null };

/** Full backend seam the context needs. Every method accepts pluginId first;
 * the loader binds these calls to IPC and tests bind minimal fakes. */
export interface PluginContextBackend extends PluginStorageBackend, UsageBackend {
  agentCatalog?(workspacePath: string): Promise<PluginAgentCatalogEntry[]>;
  windowGetState?(id: string): Promise<PluginWindowSnapshot>;
  windowSetNormalBounds?(id: string, bounds: PluginWindowBounds): Promise<PluginWindowSnapshot>;
  windowSampleWechat?(id: string): Promise<PluginWechatWindow>;
  modelListEngines?(id: string): Promise<PluginEngineInfo[]>;
  modelListEngineModels?(id: string, engine: string, workspace?: string): Promise<PluginEngineCatalog>;
  modelCatalog?(
    id: string,
    options?: { workspace?: string; refreshProviders?: boolean },
  ): Promise<PluginModelCatalogResult>;
  bridgeInvoke(command: string, args: Record<string, unknown>): Promise<unknown>;
  workspaceMetadata(id: string): Promise<WorkspaceMetadata>;
  pickDirectory(title?: string): Promise<string | null>;
  pickFile(title: string, filters: { name: string; extensions: string[] }[]): Promise<string | null>;
  documentStorageGetLocation(id: string): Promise<DocumentStorageLocationResponse>;
  documentStorageSelectLocation(
    id: string,
    kind: "data" | "program" | "custom",
    customPath: string | null,
  ): Promise<DocumentStorageLocationResponse>;
  documentStorageReadText(
    id: string,
    relativePath: string,
  ): Promise<{ content: string; version: string } | null>;
  documentStorageWriteTextAtomic(
    id: string,
    relativePath: string,
    content: string,
    expectedVersion: string | null,
  ): Promise<DocumentStorageWriteResponse>;
  documentStorageRemove(
    id: string,
    relativePath: string,
    expectedVersion: string | null,
  ): Promise<DocumentStorageRemoveResponse>;
  documentStorageList(id: string, prefix?: string): Promise<string[]>;
}

export interface PluginHandle {
  manifest: PluginManifest;
  ctx: PluginContext;
  /** Registrations made through the context, in registration order. Unload
   *  order (loader): the activate-returned cleanup first, then this stack
   *  reversed — outermost effects unwind before the registrations they were
   *  built on. */
  disposers: Disposer[];
  /** Internal to this instance. Re-enabling the same id creates a new handle. */
  disposed: boolean;
}

/** Shared per-instance dependencies. Registrations must use both the
 * permission guard and the disposer stack owned by this exact load. */
export interface ContextScope {
  id: string;
  manifest: PluginManifest;
  backend: PluginContextBackend;
  requirePermission: (capability: string, action?: "register") => void;
  track: (disposer: Disposer) => Disposer;
  hostIsWeb: boolean;
}

export { DocumentStorageConflictError } from "./context-storage";

const REMOTE_CSS = /@import|url\(\s*['"]?https?:/i;

/** Shared stylesheet mount: tagged `<style data-plugin=id>` in <head>,
 *  disposer removes it. Remote references rejected (plan §8 gate rule).
 *
 *  `layered` wraps the css in `@layer ccgui-plugins` — declared between
 *  Tailwind's base and components layers in index.css (after base, so
 *  preflight resets can't erase plugin borders/paddings/backgrounds) — so
 *  host component and utility rules still win every specificity tie
 *  against bundle CSS. Without it, a bundle that
 *  accidentally ships its own Tailwind build lands after the host
 *  stylesheet, and its later, equal-specificity `.w-full`/`.hidden` defeat
 *  host responsive variants like `md:w-[254px]` (the settings modal once
 *  collapsed to a full-width nav rail with no content pane this way).
 *  Theme-API CSS stays unlayered on purpose: token overrides must beat the
 *  host's unlayered :root/.dark token definitions.
 */
function mountPluginCss(id: string, css: string, opts?: { layered?: boolean }): Disposer {
  if (REMOTE_CSS.test(css)) {
    throw new Error(`[plugins] "${id}" css references remote resources (@import/url http)`);
  }
  const style = document.createElement("style");
  style.dataset.plugin = id;
  style.textContent = opts?.layered ? `@layer ccgui-plugins {\n${css}\n}` : css;
  document.head.appendChild(style);
  return () => style.remove();
}

/**
 * Inject a bundle's `styles.css` at load time (Obsidian convention: the
 * stylesheet is one of the three bundle files, reviewed at install). This is
 * host behavior, not a plugin API call, so it bypasses the `theme`
 * permission gate — that gate exists for runtime-arbitrary CSS, not for the
 * shipped artifact. The remote-reference rule still applies.
 */
export function injectBundleCss(handle: PluginHandle, css: string): void {
  handle.disposers.push(mountPluginCss(handle.manifest.id, css, { layered: true }));
}

function tokenBlock(selector: string, tokens: Record<string, string> | undefined): string {
  if (!tokens) return "";
  const lines = Object.entries(tokens).map(([k, v]) => {
    if (!k.startsWith("--")) throw new Error(`[plugins] token key "${k}" must start with --`);
    return `${k}: ${v};`;
  });
  return lines.length ? `${selector} { ${lines.join(" ")} }` : "";
}

function createLocalization({ requirePermission, track }: ContextScope): Pick<PluginContext, "i18n"> {
  return {
    i18n: {
      addBundle(lang, ns, resources) {
        requirePermission("i18n", "register");
        i18n.addResourceBundle(lang, ns, resources, true, true);
        let removed = false;
        return track(() => {
          // The next instance may already own this language and namespace.
          if (removed) return;
          removed = true;
          // i18next ≥19.10; absence means the bundle stays until reload —
          // acceptable residual state, logged rather than thrown.
          if (typeof i18n.removeResourceBundle === "function") i18n.removeResourceBundle(lang, ns);
        });
      },
    },
  };
}

/**
 * Builds the host implementation of the SDK's PluginContext contract
 * (@ccgui/plugin-sdk). Every registration returns a Disposer and is also
 * pushed onto the plugin's disposer stack, so unload reverses everything
 * even when the plugin forgot to return its own cleanup. Capability groups
 * are trimmed by the manifest's declared permissions (门面裁剪).
 */
export function createPluginContext(
  manifest: PluginManifest,
  backend: PluginContextBackend,
  hostInfo: { appVersion: string; isWeb?: boolean },
): PluginHandle {
  const disposers: Disposer[] = [];
  const id = manifest.id;
  const hostIsWeb = hostInfo.isWeb ?? isWeb;

  /** Missing-permission failures throw: a plugin probing beyond its manifest
   *  is a bug the developer should see, not a silent no-op. Unknown
   *  permissions never reach here — validateManifest rejects them at load. */
  const requirePermission = (capability: string, action?: "register") => {
    if (!manifest.permissions.includes(capability)) {
      throw new Error(`[plugins] "${id}" used ${capability} without declaring it in permissions`);
    }
    // Check before an upsert so a stale instance cannot evict its successor.
    if (action === "register" && handle.disposed) {
      throw new Error(`[plugins] "${id}" instance has been unloaded`);
    }
  };
  const track = (d: Disposer): Disposer => {
    // A synchronous registry notification may itself have unloaded us.
    if (handle.disposed) {
      d();
      throw new Error(`[plugins] "${id}" instance has been unloaded`);
    }
    disposers.push(d);
    return d;
  };

  const scope: ContextScope = { id, manifest, backend, requirePermission, track, hostIsWeb };
  const ctx: PluginContext = {
    pluginId: id,
    version: manifest.version,
    react: React,
    ...createLifecycle(scope),
    ...createDocumentStorage(scope),
    ...createAssets(scope),
    ui: {
      ...createPanelRegistrations(scope),
      ...createStatusAndOverlay(scope),
      ...createCommandsAndRenderers(scope),
      ...createNavigation(scope),
    },
    theme: {
      injectCss(css) {
        requirePermission("theme", "register");
        return track(mountPluginCss(id, css));
      },
      setTokens(tokens) {
        const css = `${tokenBlock(":root", tokens.light)}\n${tokenBlock(".dark", tokens.dark)}`;
        return ctx.theme.injectCss(css);
      },
    },
    ...createLocalization(scope),
    ...createPersistence(scope),
    events: {
      on(topic, cb) {
        requirePermission("events", "register");
        return track(pluginBus.on(topic, (data) => {
          if (!handle.disposed) runAsPlugin(() => cb(data));
        }));
      },
      emit(topic, data) {
        requirePermission("events");
        assertPluginEmitTopic(id, topic);
        pluginBus.emit(topic, data);
      },
    },
    ...createWorkspaceActions(scope),
    ...createSessions(scope),
    ...createWindow(scope),
    ...createModels(scope),
    ...createUsageCaps(id, backend, requirePermission, track),
    ...createAgentTools(scope),
    ...createBridge(scope),
    host: {
      appVersion: hostInfo.appVersion,
      sdkVersion: SDK_VERSION,
      isWeb: hostIsWeb,
      get locale() {
        return i18n.language;
      },
    },
  };

  const handle = { manifest, ctx, disposers, disposed: false };
  return handle;
}
