import { APP_SETTINGS_CHANGED_EVENT, WEB_BRIDGE_RECONNECTED_EVENT } from "../settings-events";
import { invoke, isWeb, listen } from "../transport";
import { invokePersisted } from "./persistence";
import type {
  PiTrustTarget, CcSwitchStatus, CcSwitchImportResult, ProviderModelList, CliConfig, AppSettings,
  PiFamilyAuthListResult, PiFamilyModelsConfigReadResult, OfficialConfigFile,
  OfficialConfigDraft, PetSummary, PetPackage,
} from "./configuration";

function desktopPermission<T = boolean>(key: string, command: string, args?: Record<string, unknown>): Promise<T> {
  if (isWeb) return Promise.reject(new Error("Execution permissions are desktop-only"));
  return invokePersisted<T>(key, command, args);
}

// ==================== Typed invoke wrappers ====================
// Shared in-flight/cached app-settings promise: startup, the settings page
// and the chat store all read the same settings, so fetch once.
let settingsPromise: Promise<AppSettings> | null = null;
// Every persisted settings change broadcasts this event; drop the shared cache
// and notify in-window subscribers (prompt-suggestion cache, open settings UI)
// so a later read-modify-write cannot resurrect pre-write values.
void listen("settings://changed", () => {
  settingsPromise = null;
  if (typeof window !== "undefined") {
    window.dispatchEvent(new Event(APP_SETTINGS_CHANGED_EVENT));
  }
});
// The Web socket may have been down while the desktop persisted settings. A
// reconnect is the browser's first chance to learn about that offline change.
if (isWeb && typeof window !== "undefined") {
  window.addEventListener(WEB_BRIDGE_RECONNECTED_EVENT, () => {
    settingsPromise = null;
    window.dispatchEvent(new Event(APP_SETTINGS_CHANGED_EVENT));
  });
}
// Cold-start DSH autostart finishes asynchronously after the window mounts;
// bridge the backend event onto the DOM event that useEngineModels listens to.
void listen<boolean>("dsh-host://changed", (event) => {
  if (typeof window !== "undefined") {
    window.dispatchEvent(
      new CustomEvent("ccgui:dsh-host-changed", { detail: Boolean(event.payload) }),
    );
  }
});

// A relay change may emit only a relay event. Even when settings events
// follow, the caller can start its next read-modify-write before delivery.
export async function afterSettingsWrite<T>(write: Promise<T>): Promise<T> {
  try {
    return await write;
  } finally {
    // A warning may reject after a sanitized snapshot has been committed.
    // Do not rely on the change event arriving before the next queued edit.
    settingsPromise = null;
  }
}

function fetchAppSettings(): Promise<AppSettings> {
  return settingsPromise ?? fetchLatestAppSettings();
}

/** Initial reads and refreshes share one ordered chain. A superseded read
 * follows the newer wrapped promise, even if that read is superseded too. */
function fetchLatestAppSettings(): Promise<AppSettings> {
  const read: Promise<AppSettings> = invoke<AppSettings>("get_app_settings").then(
    (value) => settingsPromise === read ? value : fetchAppSettings(),
    (error) => {
      if (settingsPromise === read) settingsPromise = null;
      throw error;
    },
  );
  settingsPromise = read;
  return read;
}

export const configurationCommands = {
  // config
  getCliConfig: () => invoke<CliConfig>("get_cli_config"),
  upsertProvider: (engine: string, id: string, json: unknown) =>
    invoke<void>("upsert_provider", { engine, id, json }),
  deleteProvider: (engine: string, id: string) =>
    invoke<void>("delete_provider", { engine, id }),
  setCurrentProvider: (engine: string, id: string) =>
    invoke<void>("set_current_provider", { engine, id }),
  /** Native config files of this engine (官方配置 editor). Empty for
   *  engines whose official state lives in auth stores. */
  providerFilePaths: (engine: string) =>
    invoke<string[]>("provider_file_paths", { engine }),
  /** Editable files of the engine's 官方配置 (pane order); empty for
   *  pi/omp/dsh, whose official state lives in auth stores. */
  officialConfigRead: (engine: string, confirmedPaths: string[]) =>
    invoke<OfficialConfigFile[]>("official_config_read", { engine, confirmedPaths }),
  /** The backend checks the same confirmed paths and each edited file's revision. */
  officialConfigWrite: (engine: string, files: OfficialConfigDraft[], confirmedPaths: string[]) =>
    invoke<void>("official_config_write", { engine, files, confirmedPaths }),
  reorderProviders: (engine: string, ids: string[]) =>
    invoke<void>("reorder_providers", { engine, ids }),
  setEngineEnabled: (engine: string, enabled: boolean) =>
    invoke<void>("set_engine_enabled", { engine, enabled }),
  // pi/omp provider auth (auth.json for pi, agent.db auth_credentials for omp)
  piFamilyAuthList: (engine: string) =>
    invoke<PiFamilyAuthListResult>("pi_family_auth_list", { engine }),
  piFamilyAuthSetApiKey: (engine: string, providerId: string, key: string) =>
    invoke<void>("pi_family_auth_set_api_key", { engine, providerId, key }),
  piFamilyAuthDeleteCredential: (engine: string, providerId: string) =>
    invoke<void>("pi_family_auth_delete_credential", { engine, providerId }),
  // pi/omp custom providers (models.json for pi, models.yml for omp)
  piFamilyModelsConfigRead: (engine: string) =>
    invoke<PiFamilyModelsConfigReadResult>("pi_family_models_config_read", { engine }),
  piFamilyModelsConfigWrite: (engine: string, text: string) =>
    invoke<void>("pi_family_models_config_write", { engine, text }),
  // cc-switch interop
  checkCcSwitch: () => invoke<CcSwitchStatus>("check_cc_switch"),
  dismissCcSwitch: (hash: string) => invoke<void>("dismiss_cc_switch", { hash }),
  importCcSwitch: (engine: string) =>
    invoke<CcSwitchImportResult>("import_cc_switch", { engine }),
  importCcSwitchFromPath: (path: string, engine: string) =>
    invoke<CcSwitchImportResult>("import_cc_switch_from_path", { path, engine }),
  /** 拉取模型: probe the channel's /v1/models endpoint for its model list. */
  fetchProviderModels: (baseUrl: string, apiKey: string) =>
    invoke<ProviderModelList>("fetch_provider_models", { baseUrl, apiKey }),
  // Local execution permissions are independent of the AppSettings cache.
  getPiWorkspaceTrust: (workspaceId: string, workspacePath: string) =>
    desktopPermission(`pi-trust:${workspaceId}`, "get_pi_workspace_trust", { workspaceId, workspacePath }),
  preparePiWorkspaceTrust: (workspaceId: string, workspacePath: string) =>
    desktopPermission<PiTrustTarget>(`pi-trust:${workspaceId}`, "prepare_pi_workspace_trust", { workspaceId, workspacePath }),
  setPiWorkspaceTrust: (workspaceId: string, workspacePath: string, trusted: boolean, expected?: PiTrustTarget) =>
    desktopPermission(`pi-trust:${workspaceId}`, "set_pi_workspace_trust", { workspaceId, workspacePath, trusted, expected }),
  getOmpWorkspaceExtensions: () =>
    desktopPermission("omp-extensions", "get_omp_workspace_extensions"),
  setOmpWorkspaceExtensions: (enabled: boolean) =>
    desktopPermission("omp-extensions", "set_omp_workspace_extensions", { enabled }),
  // settings
  getAppSettings: fetchAppSettings,
  /** De-cached read: settings the backend changed on its own (the pairing key
   *  rotates after a pairing and on a timer) never pass through a write here,
   *  so the cached copy would keep showing the retired code. */
  refreshAppSettings: () => {
    settingsPromise = null;
    return fetchAppSettings();
  },
  setWorkspaceDefaultEngine: async (workspaceId: string, engine: string) => {
    const engines = await invoke<Record<string, string>>("set_workspace_default_engine", { workspaceId, engine });
    settingsPromise = null;
    return engines;
  },
  updateAppSettings: (settings: AppSettings, accessEdit?: "pairing" | "relayTarget") =>
    afterSettingsWrite(invoke<void>("update_app_settings", { settings, accessEdit })),
  setPromptSuggestions: (enabled: boolean) =>
    afterSettingsWrite(invoke<void>("set_prompt_suggestions", { enabled })),
  listPets: () => invoke<PetSummary[]>("pet_list"),
  /** Raw bytes of an uploaded font file, base64-encoded (设置 → 外观): the
   *  webview cannot read the native dialog's file itself. */
  readFontFile: (path: string) => invoke<string>("read_font_file", { path }),
  importPet: (path: string) => invoke<PetSummary>("pet_import", { path }),
  removePet: (id: string) => invoke<void>("pet_remove", { id }),
  getPetPackage: (id: string) => invoke<PetPackage>("pet_get_package", { id }),
  setPetVisible: (visible: boolean) => invoke<void>("pet_set_visible", { visible }),
  setPetScale: async (scale: number) => {
    const applied = await invoke<number>("pet_set_scale", { scale });
    // pet_set_scale persists the value outside update_app_settings; invalidate
    // the shared read cache so reopening Settings cannot show the old scale.
    settingsPromise = null;
    return applied;
  },
  setPetState: (state: {
    sessionKey: string | null;
    sessionName: string | null;
    status: string;
    lookDirection: number;
    activity: "idle" | "thinking" | "tool" | "command" | "waiting" | "failed" | "completed";
    changedAt: number;
  }) =>
    invoke<void>("pet_set_state", { next: state }),
  savePetPosition: async (position: { x: number; y: number }) => {
    await invoke<void>("pet_save_position", { position });
    // pet_save_position persists outside update_app_settings (same bypass as
    // setPetScale above); invalidate this window's shared read cache too.
    settingsPromise = null;
  },
  /** "system" clears the native override so the window follows the OS. */
  setWindowTheme: (theme: "system" | "light" | "dark") =>
    invoke<void>("set_window_theme", { theme }),
  /** 立即重启应用（标题栏样式等需重启生效的设置项用）。 */
  restartApp: () => invoke<void>("restart_app"),
};
