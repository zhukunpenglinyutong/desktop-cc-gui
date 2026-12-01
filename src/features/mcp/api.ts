/**
 * MCP transport: `mcp_inventory` / `mcp_set_enabled` with normalized errors.
 * Both commands are desktop-only (the web bridge does not dispatch them), so
 * the page shows a local-management notice under `isWeb`.
 */
import { invoke } from "@/lib/transport";
import type {
  McpConfigEntry,
  McpConfigSource,
  McpErrorCode,
  McpInventory,
  McpLaunchMode,
  McpProbePlan,
  McpProbeResult,
  McpServerInput,
} from "./types";

export class McpHubError extends Error {
  readonly code: McpErrorCode;
  constructor(code: McpErrorCode, message: string) {
    super(message);
    this.name = "McpHubError";
    this.code = code;
  }
}

function normalize(error: unknown): McpHubError {
  if (error instanceof McpHubError) return error;
  if (typeof error === "object" && error !== null) {
    const record = error as { code?: unknown; message?: unknown };
    return new McpHubError(
      typeof record.code === "string" ? (record.code as McpErrorCode) : "internal",
      typeof record.message === "string" ? record.message : String(error),
    );
  }
  return new McpHubError("internal", String(error));
}

/** 增删改按条目版本比对：文件别处被改（如 Claude Code 改写 ~/.claude.json）不算冲突。 */
const crudVersion = (entry: McpConfigEntry) => entry.entryVersion || entry.version;

export const mcpApi = {
  inventory: async (workspace: string | null): Promise<McpInventory> => {
    try {
      return await invoke<McpInventory>("mcp_inventory", { workspace });
    } catch (error) {
      throw normalize(error);
    }
  },
  setEnabled: async (
    entry: McpConfigEntry,
    enabled: boolean,
    workspace: string | null,
  ): Promise<McpConfigEntry> => {
    try {
      return await invoke<McpConfigEntry>("mcp_set_enabled", {
        request: {
          entryId: entry.id,
          enabled,
          version: entry.version,
          workspace,
        },
      });
    } catch (error) {
      throw normalize(error);
    }
  },
  /** 启动方式只写 ccgui 设置（settings.json），不碰 CLI 配置文件。 */
  setLaunchMode: async (
    entry: McpConfigEntry,
    mode: McpLaunchMode,
    workspace: string | null,
  ): Promise<McpConfigEntry> => {
    try {
      return await invoke<McpConfigEntry>("mcp_set_launch_mode", {
        request: { entryId: entry.id, mode, workspace },
      });
    } catch (error) {
      throw normalize(error);
    }
  },
  /** 检测前的确认信息：完整命令 / 地址，env 与请求头只给键名；不执行任何东西。 */
  probePlan: async (
    entry: McpConfigEntry,
    workspace: string | null,
  ): Promise<McpProbePlan> => {
    try {
      return await invoke<McpProbePlan>("mcp_probe_plan", {
        request: { entryId: entry.id, workspace },
      });
    } catch (error) {
      throw normalize(error);
    }
  },
  /** 显式连接检测：后端按配置里的真实命令/地址启动或连接一次并握手。 */
  probe: async (
    entry: McpConfigEntry,
    workspace: string | null,
    planFingerprint?: string,
  ): Promise<McpProbeResult> => {
    try {
      return await invoke<McpProbeResult>("mcp_probe", {
        request: { entryId: entry.id, workspace, planFingerprint },
      });
    } catch (error) {
      throw normalize(error);
    }
  },
  /** 编辑表单回显：读文件里的原始值（env / headers 不脱敏，只在表单里）。 */
  getRawEntry: async (
    entry: McpConfigEntry,
    workspace: string | null,
    confirmedPath: string | null,
  ): Promise<McpServerInput> => {
    try {
      return await invoke<McpServerInput>("mcp_get_raw_entry", {
        request: { entryId: entry.id, version: crudVersion(entry), workspace, confirmedPath },
      });
    } catch (error) {
      throw normalize(error);
    }
  },
  /** 新增一个服务配置。 */
  createEntry: async (
    source: McpConfigSource,
    input: McpServerInput,
    workspace: string | null,
  ): Promise<McpConfigEntry> => {
    try {
      return await invoke<McpConfigEntry>("mcp_create_entry", {
        request: { source, entry: input, workspace },
      });
    } catch (error) {
      throw normalize(error);
    }
  },
  /** 编辑一个服务配置：版本比对 → 原子替换。 */
  updateEntry: async (
    entry: McpConfigEntry,
    input: McpServerInput,
    workspace: string | null,
  ): Promise<McpConfigEntry> => {
    try {
      return await invoke<McpConfigEntry>("mcp_update_entry", {
        request: { entryId: entry.id, version: crudVersion(entry), entry: input, workspace },
      });
    } catch (error) {
      throw normalize(error);
    }
  },
  /** 删除一个服务配置：版本比对 → 原子替换。 */
  deleteEntry: async (
    entry: McpConfigEntry,
    workspace: string | null,
  ): Promise<void> => {
    try {
      await invoke<void>("mcp_delete_entry", {
        request: { entryId: entry.id, version: crudVersion(entry), workspace },
      });
    } catch (error) {
      throw normalize(error);
    }
  },
};
