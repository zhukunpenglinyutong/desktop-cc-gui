import type { NativePerformanceDiagnostics } from "../performance-types";
import { afterSettingsWrite } from "./configuration-commands";
import { invoke } from "../transport";
import type {
  AppMetrics, RelayInfo, RelayDeployResult, WebDevice, LanIpEntry, WebAccessInfo, McpServerPluginTool,
  McpServerInfo, DshHostStatus, CliVersionStatus, CliUpdatePlan, ExpectedUpdate, InstallTab, UpdateResult,
} from "./services";

export const metricsCommands = {
  appMetrics: () => invoke<AppMetrics>("app_metrics"),
  performanceDiagnostics: () => invoke<NativePerformanceDiagnostics>("performance_diagnostics"),
  performanceDiagnosticsEnabled: () => invoke<boolean>("performance_diagnostics_enabled"),
  performanceDiagnosticsSetEnabled: (enabled: boolean) => invoke<boolean>("performance_diagnostics_set_enabled", { enabled }),
};

export const servicesCommands = {
  // usage analytics: the backend sends one page view per launch (desktop-only switch)
  analyticsEnabledGet: () => invoke<boolean>("analytics_enabled_get"),
  analyticsEnabledSet: (enabled: boolean) => afterSettingsWrite(invoke<void>("analytics_enabled_set", { enabled })),
  // web access (start/stop are desktop-only; the bridge answers status too)
  webDevices: () => invoke<WebDevice[]>("web_devices"),
  webDeviceApprove: (id: string) => invoke<boolean>("web_device_approve", { id }),
  webDeviceRevoke: (id: string) => invoke<boolean>("web_device_revoke", { id }),
  webDeviceRename: (id: string, name: string) =>
    invoke<boolean>("web_device_rename", { id, name }),
  webRelayStatus: () => invoke<RelayInfo | null>("web_relay_status"),
  webRelayStart: (url: string, key: string) =>
    afterSettingsWrite(invoke<RelayInfo>("web_relay_start", { url, key })),
  webRelayStop: () => afterSettingsWrite(invoke<void>("web_relay_stop")),
  /** Commit the restart target even if navigation cancels the immediate dial. */
  webRelayUnattended: (enabled: boolean, target?: { url: string; key: string }) =>
    afterSettingsWrite(invoke<void>("web_relay_unattended_set", { enabled, target })),
  /** Is a browser driving this machine through the relay right now? */
  remoteControlActive: () => invoke<boolean>("remote_control_active"),
  /** Replace the pairing key now instead of waiting for the automatic
   *  rotation. Desktop-only — a phone rotating it would lock others out. */
  rotateWebPairKey: () => afterSettingsWrite(invoke<string>("rotate_web_pair_key")),
  /** Write the deploy pack (source + wrangler project + how-to) to `path` as a
   *  STORE-only zip; resolves with the relay key baked into it. */
  relayDeployPack: (path: string, key: string | null) =>
    invoke<string>("relay_deploy_pack", { path, key }),
  /** Deploy the relay Worker into the token's account: creates the Durable
   *  Object class, its binding and a freshly minted key in one upload.
   *  `accountId` is only needed for account-owned tokens (`cfat_…`), which
   *  Cloudflare does not let list their own accounts. The key is never taken
   *  from the caller — it is the only guard on the agent endpoint. */
  relayDeploy: (token: string, accountId: string | null) =>
    invoke<RelayDeployResult>("relay_deploy", { token, accountId }),
  webAccessStart: () => afterSettingsWrite(invoke<WebAccessInfo>("web_access_start")),
  webAccessStop: () => invoke<void>("web_access_stop"),
  webAccessStatus: () => invoke<WebAccessInfo | null>("web_access_status"),
  webAccessAvailableIps: () => invoke<LanIpEntry[]>("web_access_available_ips"),
  webAccessRotateToken: () => afterSettingsWrite(invoke<string>("web_access_rotate_token")),
  mcpServerStatus: () => invoke<McpServerInfo>("mcp_server_status"),
  mcpServerSetEnabled: (enabled: boolean) =>
    invoke<McpServerInfo>("mcp_server_set_enabled", { enabled }),
  mcpServerRotateToken: () => invoke<McpServerInfo>("mcp_server_rotate_token"),
  /** Answers an `mcp-server://request` the desktop window handled. */
  mcpServerReply: (requestId: string, result: unknown, error: string | null) =>
    invoke<void>("mcp_server_reply", { requestId, result, error }),
  /** The tools enabled plugins offer, so tools/list answers without the window. */
  mcpServerSetPluginTools: (tools: McpServerPluginTool[]) =>
    invoke<void>("mcp_server_set_plugin_tools", { tools }),
  // DeepSeek Harness local host (dsh web --host H --port P)
  dshHostStatus: () => invoke<DshHostStatus>("dsh_host_status"),
  dshHostStart: () => invoke<DshHostStatus>("dsh_host_start"),
  dshHostStop: () => invoke<{ ok: boolean }>("dsh_host_stop"),
  // managed-CLI lifecycle (CLI 管理 header: version probe + install/update)
  cliVersionStatus: (engine: string, refreshPaths = false) =>
    invoke<CliVersionStatus>("cli_version_status", { engine, refreshPaths }),
  cliUpdatePlan: (engine: string) =>
    invoke<CliUpdatePlan>("cli_update_plan", { engine }),
  cliUpdate: (engine: string, runId: string, expected: ExpectedUpdate, terminal?: InstallTab) =>
    invoke<UpdateResult>("cli_update", { engine, runId, expected, terminal: terminal ?? null }),
};
