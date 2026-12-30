/** Shared provider model for the CLI config section. */

import type { ProviderSection } from "@/lib/ipc";
import { authJsonApiKey, codexEndpoint, tomlModel } from "./providerPresets";

export const ENGINE_IDS = [
  "claude",
  "kimi",
  "grok",
  "codex",
  "pi",
  "omp",
  "dsh",
  "agy",
  "opencode",
  "qoder",
  "qoder-cn",
  "minimax",
  "codebuddy",
] as const;
export type EngineId = (typeof ENGINE_IDS)[number];
/** Official docs per engine — the CLI 管理 header "官方文档" link. */
export const ENGINE_DOCS_URLS: Record<EngineId, string> = {
  claude: "https://code.claude.com/docs/en/cli-reference",
  kimi: "https://www.kimi.com/code/docs/en/",
  grok: "https://x.ai/cli",
  codex: "https://learn.chatgpt.com/docs/codex/cli",
  pi: "https://pi.dev/docs/latest/usage",
  omp: "https://omp.sh",
  dsh: "https://github.com/deepseek-ai/dsh",
  agy: "https://www.antigravity.google/docs/cli/headless/",
  opencode: "https://opencode.ai/docs/",
  qoder: "https://docs.qoder.com/en/cli/using-cli",
  "qoder-cn": "https://docs.qoder.com/zh/cli/using-cli",
  minimax: "https://agent.minimax.cn/docs/cli/quick-start",
  codebuddy: "https://copilot.tencent.com/",
};

export const PSEUDO_LOCAL = "__local_settings_json__";
export const PSEUDO_DISABLED = "__disabled__";
/** Pseudo providers pinned at the top of every engine's list. */
export const PSEUDO_PROVIDER_IDS = [PSEUDO_LOCAL, PSEUDO_DISABLED] as const;
export type PseudoProviderId = (typeof PSEUDO_PROVIDER_IDS)[number];

export const isPseudoProvider = (id: string): id is PseudoProviderId =>
  (PSEUDO_PROVIDER_IDS as readonly string[]).includes(id);

export const isOfficialProvider = (id: string): boolean =>
  !id || id === PSEUDO_LOCAL || id === "__local_config_toml__";

const asString = (v: unknown): string => (typeof v === "string" ? v : "");

// Match task names on the model portion of a qualified id. Vision/input
// capable chat models still belong in the picker.
const NON_CHAT_MODEL = /(?:^|[^a-z0-9])(?:embeddings?|embed|bge|rerank(?:er|ing)?|moderation|tts|stt|audio|speech|whisper|transcrib(?:e|er)|transcription|gpt[-_. ]image|image[-_. ]gen(?:eration)?|dall[-_. ]?e|imagen|stable[-_. ]diffusion|flux|midjourney|seedream|text[-_. ]to[-_. ](?:image|video)|sora|video[-_. ]gen(?:eration)?)(?:$|[^a-z0-9])/i;

export function isChatModelId(id: string): boolean {
  const model = id.slice(id.lastIndexOf("/") + 1).trim();
  return Boolean(model) && !NON_CHAT_MODEL.test(model);
}

export function normalizeModelIds(models: unknown[]): string[] {
  return [...new Set(models.map((model) => asString(model).trim()).filter(isChatModelId))];
}

/** The channel's env record; settingsConfig.env wins over the flat env —
 *  the backend lets raw env override flat fields, so the more specific shape
 *  is the authoritative one. */
function channelEnv(raw: unknown): Record<string, unknown> {
  const o = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const flat = o.env && typeof o.env === "object" ? (o.env as Record<string, unknown>) : {};
  const settings = (o.settingsConfig as Record<string, unknown> | undefined)?.env;
  const nested =
    settings && typeof settings === "object" ? (settings as Record<string, unknown>) : {};
  return { ...flat, ...nested };
}

/** Claude family-alias env keys follow one CLI contract — the same shape the
 *  backend's FAMILY_ENV_KEYS (engine/models/claude.rs) matches:
 *  ANTHROPIC_DEFAULT_<FAMILY>_MODEL remaps that alias family. Derived from
 *  the key pattern instead of a mirrored literal table, so a new family
 *  (ANTHROPIC_DEFAULT_<NEW>_MODEL) is picked up on both sides without a
 *  frontend edit. */
const FAMILY_ENV_PATTERN = /^ANTHROPIC_DEFAULT_([A-Z]+)_MODEL$/;

/** The alias id a family env key remaps ("ANTHROPIC_DEFAULT_OPUS_MODEL" →
 *  "opus"). */
export function familyAliasOfEnvKey(key: string): string | null {
  const match = FAMILY_ENV_PATTERN.exec(key);
  return match ? match[1].toLowerCase() : null;
}

/** Family-alias remaps a channel defines: family → concrete model id. This
 *  is what a pick of that alias runs while the channel is selected (spawn
 *  injects the channel's env), so the picker names it instead of the id the
 *  CLI's own settings would resolve. */
export function providerFamilyModels(engine: string, raw: unknown): Record<string, string> {
  if (engine !== "claude") return {};
  const env = channelEnv(raw);
  const result: Record<string, string> = {};
  for (const [key, value] of Object.entries(env)) {
    const family = familyAliasOfEnvKey(key);
    if (!family) continue;
    const id = asString(value).trim();
    if (id) result[family] = id;
  }
  return result;
}

/** Per-engine model env var, mirroring the backend provider_files::env_mapping() table. */
const ENV_MODEL_KEY: Partial<Record<EngineId, string>> = {
  claude: "ANTHROPIC_MODEL",
  kimi: "KIMI_MODEL_NAME",
  grok: "GROK_MODEL",
  codebuddy: "CODEBUDDY_MODEL",
};

/**
 * Model id for the picker, including defaults from imported CLI settings.
 */
export function providerModel(engine: EngineId, raw: unknown): string {
  const o = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const flat = asString(o.model).trim();
  const settings = o.settingsConfig as Record<string, unknown> | undefined;
  const key = ENV_MODEL_KEY[engine];
  const env = key ? asString(channelEnv(raw)[key]).trim() : "";
  if (engine === "claude") return env || flat || asString(settings?.model).trim();
  if (engine === "codex") return tomlModel(codexConfigToml(raw)) || flat;
  return env || flat;
}

/**
 * Per-engine env keys backing the flat baseUrl/apiKey/model fields, mirroring
 * the backend provider_files::env_mapping() table. Legacy imported channels (ccswitch shape)
 * carry these inside settingsConfig.env/env, and the backend lets raw env win
 * over flat fields — so an edit must strip them or the new values are dead.
 */
const ENV_CONVENTION_KEYS: Partial<Record<EngineId, string[]>> = {
  claude: ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_MODEL"],
  kimi: ["KIMI_BASE_URL", "KIMI_API_KEY", "KIMI_MODEL_NAME"],
  grok: ["GROK_BASE_URL", "GROK_API_KEY", "GROK_MODEL"],
  codex: ["OPENAI_BASE_URL", "OPENAI_API_KEY"],
  // CODEBUDDY_INTERNET_ENVIRONMENT is deliberately NOT here: the channel form
  // has no 网络环境 field, so stripping it would permanently delete the key
  // from cc-switch-imported cloudhosted/selfhosted channels on any edit.
  codebuddy: ["CODEBUDDY_BASE_URL", "CODEBUDDY_API_KEY", "CODEBUDDY_MODEL"],
};

/** Copy `raw` with the convention env keys removed (empty maps/objects
 *  dropped), so edited flat fields take effect. Unknown keys are preserved. */
export function stripConventionEnv(engine: EngineId, raw: unknown): Record<string, unknown> {
  const keys = ENV_CONVENTION_KEYS[engine];
  const o = raw && typeof raw === "object" ? { ...(raw as Record<string, unknown>) } : {};
  if (!keys) return o;
  const keySet = new Set(keys);
  const strip = (env: unknown): Record<string, unknown> | undefined => {
    if (!env || typeof env !== "object") return undefined;
    const rest = Object.fromEntries(
      Object.entries(env as Record<string, unknown>).filter(([k]) => !keySet.has(k)),
    );
    return Object.keys(rest).length > 0 ? rest : undefined;
  };
  const env = strip(o.env);
  if (env) o.env = env;
  else delete o.env;
  if (o.settingsConfig && typeof o.settingsConfig === "object") {
    const sc = { ...(o.settingsConfig as Record<string, unknown>) };
    const scEnv = strip(sc.env);
    if (scEnv) sc.env = scEnv;
    else delete sc.env;
    if (Object.keys(sc).length > 0) o.settingsConfig = sc;
    else delete o.settingsConfig;
  }
  return o;
}

/** claude edit-dialog seed: the channel's settings.json text — its
 *  settingsConfig, or the flat env escape hatch wrapped in an object.
 *  "" when neither exists (the dialog falls back to the default template). */
export function claudeSettingsJson(raw: unknown): string {
  const o = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const sc = o.settingsConfig;
  if (sc && typeof sc === "object" && Object.keys(sc).length > 0) {
    return JSON.stringify(sc, null, 2);
  }
  const env = o.env;
  if (env && typeof env === "object" && Object.keys(env).length > 0) {
    return JSON.stringify({ env }, null, 2);
  }
  return "";
}

function codexConfigValue(raw: unknown): unknown {
  const o = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const sc = o.settingsConfig as Record<string, unknown> | undefined;
  return sc?.config;
}

/** Keep the imported text intact, including invalid documents awaiting repair. */
export function codexConfigToml(raw: unknown): string {
  return asString(codexConfigValue(raw));
}

/** codex edit-dialog seed: the channel's auth.json text
 *  (settingsConfig.auth pretty-printed), "" when absent. */
export function codexAuthJson(raw: unknown): string {
  const o = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
  const sc = o.settingsConfig as Record<string, unknown> | undefined;
  const auth = sc?.auth;
  if (auth && typeof auth === "object" && Object.keys(auth).length > 0) {
    return JSON.stringify(auth, null, 2);
  }
  return "";
}

/** One channel row of an engine's provider map, flattened for the UI. */
export interface ProviderEntry {
  /** Map key — the id `set_current_provider` expects. */
  id: string;
  name: string;
  remark: string;
  baseUrl: string;
  apiKey: string;
  model: string;
  /** Undefined for legacy channels. An empty list keeps only configured models. */
  models?: string[];
  /** Untouched stored record, merged back on save so unknown fields survive. */
  raw: unknown;
}

/** Display-ready channel list: pseudo ids are never stored in the map, so no
 *  filtering is needed; display name falls back to the id. */
export function providerEntries(
  engine: EngineId,
  section: ProviderSection | undefined,
): ProviderEntry[] {
  if (!section) return [];
  return Object.entries(section.providers).map(([id, raw]) => {
    const o = (raw && typeof raw === "object" ? raw : {}) as Record<string, unknown>;
    return {
      id,
      name: asString(o.name).trim() || id,
      remark: asString(o.remark),
      baseUrl: asString(o.baseUrl),
      apiKey: asString(o.apiKey),
      model: providerModel(engine, raw),
      models: Array.isArray(o.models) ? normalizeModelIds(o.models) : undefined,
      raw,
    };
  });
}

/** The endpoint and key used by channel model discovery, including legacy imports. */
export function providerModelConnection(engine: EngineId, entry: ProviderEntry) {
  const env = channelEnv(entry.raw);
  const [urlKey, apiKeyKey] = ENV_CONVENTION_KEYS[engine] ?? [];
  if (engine === "codex") {
    const config = codexConfigValue(entry.raw);
    const flat = config === undefined || (typeof config === "string" && !config.trim());
    return {
      baseUrl: flat
        ? asString(env[urlKey]).trim() || entry.baseUrl.trim()
        : typeof config === "string" ? codexEndpoint(config).baseUrl : "",
      apiKey: authJsonApiKey(codexAuthJson(entry.raw)).trim() || entry.apiKey.trim() || asString(env[apiKeyKey]).trim(),
    };
  }
  return {
    baseUrl: asString(env[urlKey]).trim() || entry.baseUrl.trim(),
    apiKey: asString(env[apiKeyKey]).trim() || entry.apiKey.trim() ||
      (engine === "claude" ? asString(env.ANTHROPIC_API_KEY).trim() : ""),
  };
}

export const DSH_HOST_CHANGED_EVENT = "ccgui:dsh-host-changed";
/** 冷启动通知沿用布尔值。设置页首次看到在线时只重查，不代表宿主已更换。 */
export type DshHostChange = boolean | { origin: string; running: boolean; recheck: boolean };

/**
 * Window event fired after any CLI config mutation so the chat tree
 * (ChatConversation's model picker) refetches — it caches getCliConfig on
 * mount and never re-reads otherwise.
 */
export const CLI_CONFIG_CHANGED_EVENT = "ccgui:cli-config-changed";

export function notifyCliConfigChanged() {
  window.dispatchEvent(new Event(CLI_CONFIG_CHANGED_EVENT));
}

/** Per-engine default channel (`section.current`). Unset / empty → 官方配置. */
export function engineCurrents(
  config: Pick<Record<EngineId, ProviderSection | undefined>, EngineId>,
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const id of ENGINE_IDS) {
    const current = config[id]?.current?.trim();
    out[id] = current && current !== PSEUDO_DISABLED ? current : PSEUDO_LOCAL;
  }
  return out;
}
