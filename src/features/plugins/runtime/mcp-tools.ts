import {
  scopedPluginId,
  type McpToolEntry,
  type PluginManifest,
  type PluginMcpToolDef,
} from "@ccgui/plugin-sdk";
import { runAsPlugin } from "./hardening";

/** MCP tool names allow [A-Za-z0-9_.-]; plugin ids never contain `_`, so the
 *  `__` between id and key is unambiguous. */
const KEY = /^[a-z][a-z0-9_]{0,39}$/;
const MAX_DESCRIPTION_CHARS = 2000;

/**
 * Checks a plugin's `ctx.mcp.registerTool` def and turns it into the entry the
 * MCP server lists as `<pluginId>__<key>` (设置 → MCP 服务).
 */
export function mcpToolEntry(manifest: PluginManifest, def: PluginMcpToolDef): McpToolEntry {
  const fail = (why: string) => new Error(`[plugins] "${manifest.id}" mcp tool ${why}`);
  if (typeof def.key !== "string" || !KEY.test(def.key)) {
    throw fail(`key "${String(def.key)}" must start with a-z and use only a-z, 0-9 and _ (40 at most)`);
  }
  const description = typeof def.description === "string" ? def.description.trim() : "";
  if (!description || description.length > MAX_DESCRIPTION_CHARS) {
    throw fail(`"${def.key}" needs a description of 1 to ${MAX_DESCRIPTION_CHARS} characters`);
  }
  const inputSchema = def.inputSchema ?? { type: "object", properties: {} };
  if (inputSchema.type !== "object") {
    throw fail(`"${def.key}" inputSchema must be { type: "object", ... }`);
  }
  if (typeof def.run !== "function") throw fail(`"${def.key}" needs a run function`);
  const run = def.run;
  return {
    id: scopedPluginId(manifest.id, def.key),
    name: `${manifest.id}__${def.key}`,
    pluginName: manifest.name,
    description,
    // A snapshot: what the server lists can't change behind the registration.
    inputSchema: JSON.parse(JSON.stringify(inputSchema)),
    run: async (args) => runAsPlugin(() => run(args)),
  };
}
