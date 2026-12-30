export interface AppMetrics {
  /** Resident memory of the app process, bytes. */
  memoryBytes: number;
  /** CPU usage since the previous poll, percent of one core. */
  cpuPercent: number;
}
/** The outbound relay: the phone reaches the app through a Worker. */
export interface RelayInfo {
  /** Address to open on the phone (key already in the path). */
  url: string;
  agentUrl: string;
  connected: boolean;
  error: string | null;
}

/** Outcome of a one-click relay deploy (mirrors Rust `RelayDeployResult`). */
export interface RelayDeployResult {
  /** `https://ccgui-relay.<subdomain>.workers.dev` — a suggestion, not a lock:
   *  the URL field stays editable so a custom domain can replace it. */
  url: string;
  /** The relay key that was uploaded with the Worker. */
  key: string;
  accountId: string;
  accountName: string;
}

/** A browser that reached the LAN bridge; approved devices may use it. */
export interface WebDevice {
  id: string;
  userAgent: string;
  createdAt: number;
  lastSeenAt: number;
  approvedAt: number | null;
  /** Name the user gave it; empty falls back to the user-agent summary. */
  name: string | null;
}

export interface LanIpEntry {
  ip: string;
  label: string;
  interfaceName?: string | null;
}

export interface WebAccessInfo {
  /** Full URL including the auth token — shareable as-is or as a QR code. */
  url: string;
  port: number;
  token: string;
  lanIp: string;
  availableIps?: LanIpEntry[];
}

/** An app that connected to the MCP server (its MCP clientInfo). */
export interface McpServerClient {
  name: string;
  version: string;
  lastSeenAt: number;
}

/** 设置 → MCP 服务 (`mcp_server_status`): desktop only. */
/** A tool a plugin offers through the MCP server (`ctx.mcp.registerTool`). */
export interface McpServerPluginTool {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
}

export interface McpServerInfo {
  enabled: boolean;
  running: boolean;
  url: string;
  /** Empty until the server is first switched on. */
  token: string;
  clients: McpServerClient[];
  /** Why the launch-time start failed, if it did. */
  startError: string | null;
}

// ---- DeepSeek Harness local host ----

/** Snapshot of the DSH local host + CLI probe (`dsh_host_status`,
 *  `dsh_host_start`). Never spawns on its own; `dsh_host_start` does. */
export interface DshHostStatus {
  installed: boolean;
  version: string | null;
  host: string;
  port: number;
  origin: string;
  autoStart: boolean;
  running: boolean;
  /** "spawned" = we launched it (and will kill it); "adopted" = pre-existing
   *  listener we attached to and never kill implicitly. */
  ownership: "spawned" | "adopted" | null;
  /** Normalized describe view (provider/model from the host's
   *  agent-default-model namespace; 0.1.2 removed raw host.describe). */
  describe: {
    provider?: string | null;
    model?: string | null;
  } | null;
  /** Web UI entry carrying the persisted launch token (BrowserAuth gates
   *  the web UI like every RPC); fall back to origin when null. */
  webUrl: string | null;
  /** Probe error, set only when the host is down. */
  error: string | null;
}

/** Managed-CLI local version + npm registry latest (`cli_version_status`). */
export interface CliVersionStatus {
  engine: string;
  /** Native host OS. Older hosts may omit it. */
  platform?: string;
  /** Local CLI executable selected for this probe. */
  executablePath?: string | null;
  bundled?: boolean;
  probeError?: "notFound" | "launchFailed" | "versionFailed" | null;
  installed: boolean;
  localVersion: string | null;
  latestVersion: string | null;
  updateAvailable: boolean;
  /** How install/update acts: npm, supported native installer, manual guidance, or none. */
  updateKind: UpdateKind | null;
}
export interface InstallTab {
  id: string;
  instanceId: string;
}

export type UpdateKind = "npm" | "native" | "manual" | "none";

export interface ExpectedUpdate {
  kind: UpdateKind;
  action: "install" | "update";
  selectedPath: string | null;
  targetVersion: string | null;
  willStopIdle: boolean;
  command: string[];
}

export interface UpdateResult {
  ok: true;
  version: string;
  executablePath: string;
}

/** Confirm-dialog execution plan for a one-click install/update. */
export interface CliUpdatePlan extends ExpectedUpdate {
  engine: string;
  /** Copy-paste fallback for a manual run. */
  manualCommand: string;
  /** Preview only. The backend binds its own argv to the reserved installer PTY. */
  terminalCommand: string | null;
  canRun: boolean;
  blockers: string[];
  platform: string;
}
