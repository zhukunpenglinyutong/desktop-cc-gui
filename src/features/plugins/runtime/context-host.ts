import { execGrantAllows, networkGrantAllows, mcpToolRegistry } from "@ccgui/plugin-sdk";
import type { PluginContext } from "@ccgui/plugin-sdk";
import { withAuthorizedHostInvoke } from "./hardening";
import { mcpToolEntry } from "./mcp-tools";
import type { ContextScope } from "./context";

export function createWindow({ id, backend, requirePermission, hostIsWeb }: ContextScope): Pick<PluginContext, "window"> {
  return {
    window: {
      async getState() {
        requirePermission("host:window");
        if (hostIsWeb) {
          throw new Error("Unsupported: main-window access is unavailable on remote web hosts");
        }
        if (!backend.windowGetState) {
          throw new Error("Unsupported: main-window access is unavailable on this host");
        }
        return backend.windowGetState(id);
      },
      async setNormalBounds(bounds) {
        requirePermission("host:window");
        if (
          !Number.isInteger(bounds?.x) ||
          !Number.isInteger(bounds?.y) ||
          !Number.isInteger(bounds?.width) ||
          !Number.isInteger(bounds?.height) ||
          bounds.width < 640 ||
          bounds.height < 480 ||
          bounds.width > 32768 ||
          bounds.height > 32768
        ) {
          throw new Error("Invalid window bounds: integer x/y and size 640x480..32768x32768 required");
        }
        if (hostIsWeb) {
          throw new Error("Unsupported: main-window access is unavailable on remote web hosts");
        }
        if (!backend.windowSetNormalBounds) {
          throw new Error("Unsupported: main-window access is unavailable on this host");
        }
        return backend.windowSetNormalBounds(id, bounds);
      },
      async sampleWechat() {
        requirePermission("host:window");
        if (hostIsWeb) {
          throw new Error("Unsupported: WeChat window sampling is unavailable on remote web hosts");
        }
        if (!backend.windowSampleWechat) {
          throw new Error("Unsupported: WeChat window sampling is unavailable on this host");
        }
        return backend.windowSampleWechat(id);
      },
    },
  };
}

export function createModels({ id, backend, requirePermission }: ContextScope): Pick<PluginContext, "models"> {
  return {
    models: {
      async listEngines() {
        requirePermission("host:models");
        if (!backend.modelListEngines) {
          throw new Error("Plugin model catalog is unavailable on this host");
        }
        return backend.modelListEngines(id);
      },
      async listEngineModels(engine, workspace) {
        requirePermission("host:models");
        if (typeof engine !== "string" || !engine.trim()) {
          throw new Error("engine must be a non-empty string");
        }
        if (!backend.modelListEngineModels) {
          throw new Error("Plugin model catalog is unavailable on this host");
        }
        return backend.modelListEngineModels(id, engine, workspace);
      },
      async catalog(options) {
        requirePermission("host:models");
        if (options !== undefined && (typeof options !== "object" || options === null || Array.isArray(options))) {
          throw new Error("options must be an object");
        }
        if (options?.workspace !== undefined && typeof options.workspace !== "string") {
          throw new Error("workspace must be a string");
        }
        if (
          options?.refreshProviders !== undefined &&
          typeof options.refreshProviders !== "boolean"
        ) {
          throw new Error("refreshProviders must be a boolean");
        }
        if (!backend.modelCatalog) {
          throw new Error("Plugin model catalog is unavailable on this host");
        }
        return backend.modelCatalog(id, options);
      },
    },
  };
}

export function createAgentTools({ id, manifest, backend, requirePermission, track }: ContextScope): Pick<PluginContext, "agent" | "mcp"> {
  return {
    agent: {
      async catalog(workspacePath) {
        requirePermission("agent");
        if (!backend.agentCatalog) throw new Error("Plugin agent catalog is unavailable on this host");
        return backend.agentCatalog(workspacePath);
      },
      start(def) {
        requirePermission("agent");
        if (def.requestId !== undefined && !/^[a-fA-F0-9]{32}$/.test(def.requestId)) {
          throw new Error("Plugin agent requestId must contain exactly 32 hexadecimal characters");
        }
        return withAuthorizedHostInvoke(() => backend.bridgeInvoke("plugin_agent_start", {
          pluginId: id,
          engine: def.engine,
          prompt: def.prompt,
          workspacePath: def.workspacePath,
          model: def.model ?? null,
          providerId: def.providerId ?? null,
          sessionId: def.sessionId ?? null,
          readOnly: def.readOnly ?? false,
          requestId: def.requestId ?? null,
        })) as Promise<{ runId: string; sessionId: string | null }>;
      },
      async interrupt(runId) {
        requirePermission("agent");
        return await withAuthorizedHostInvoke(() => backend.bridgeInvoke("plugin_agent_interrupt", { pluginId: id, runId })) as boolean;
      },
    },
    mcp: {
      registerTool(def) {
        requirePermission("mcp:tool", "register");
        return track(mcpToolRegistry.register(mcpToolEntry(manifest, def)));
      },
    },
  };
}

export function createBridge({ id, manifest, backend }: ContextScope): Pick<PluginContext, "bridge"> {
  return {
    bridge: {
      invoke<T>(command: string, args: Record<string, unknown> = {}): Promise<T> {
        // JS 侧预检（DX；真边界是 Rust 侧的服务端强制）：授权未命中即
        // reject，不打 IPC。通过后注入 pluginId 再 invoke。
        // Serialize before granting authority: getters/toJSON cannot change the
        // checked payload or carry executable Tauri serialization hooks onward.
        // JSON (not structuredClone) is the point: it snapshots getters and
        // drops toJSON/executable hooks exactly like the IPC boundary does.
        // oxlint-disable-next-line react-doctor/no-json-parse-stringify-clone -- deliberate security serialization
        const hostArgs: Record<string, unknown> = { ...JSON.parse(JSON.stringify(args)), pluginId: id };
        if (command === "plugin_http_request") {
          const url = typeof hostArgs.url === "string" ? hostArgs.url : "";
          if (!networkGrantAllows(manifest.permissions, url)) {
            return Promise.reject(
              new Error(
                `[plugins] "${id}" http request to ${url || "(invalid url)"} matches no declared network: grant`,
              ),
            );
          }
        } else if (command === "plugin_exec_run" || command === "plugin_exec_spawn") {
          const bin = typeof hostArgs.bin === "string" ? hostArgs.bin : "";
          if (!execGrantAllows(manifest.permissions, bin)) {
            return Promise.reject(
              new Error(
                `[plugins] "${id}" exec of "${bin || "(invalid bin)"}" matches no declared exec: grant`,
              ),
            );
          }
        } else if (command === "plugin_exec_kill") {
          // Kills only this plugin's own tracked children; requiring some
          // exec: grant keeps the capability auditable in the manifest.
          if (!manifest.permissions.some((p) => p.startsWith("exec:"))) {
            return Promise.reject(
              new Error(`[plugins] "${id}" used plugin_exec_kill without any exec: grant`),
            );
          }
        } else if (command === "plugin_agent_start" || command === "plugin_agent_interrupt") {
          // 通用出口与 ctx.agent 同一能力：引擎管线走宿主（渠道/注册表/
          // 事件流）；run id 的属主前缀在 Rust 侧强制。
          if (!manifest.permissions.includes("agent")) {
            return Promise.reject(
              new Error(`[plugins] "${id}" used ${command} without declaring "agent" in permissions`),
            );
          }
        } else {
          return Promise.reject(
            new Error(
              `[plugins] unknown bridge command "${command}" (available: plugin_http_request / plugin_exec_run / plugin_exec_spawn / plugin_exec_kill / plugin_agent_start / plugin_agent_interrupt)`,
            ),
          );
        }
        return withAuthorizedHostInvoke(() => backend.bridgeInvoke(command, hostArgs)) as Promise<T>;
      },
    },
  };
}
