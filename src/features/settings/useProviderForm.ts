import { useRef, useState, type Dispatch, type SetStateAction } from "react";
import { useTranslation } from "react-i18next";
import { parse as parseToml } from "smol-toml";
import { ipc } from "@/lib/ipc";
import { isChatModelId, normalizeModelIds, providerModel, type EngineId } from "./providers";
import type { ProviderFormValue } from "./ProviderDialog";
import {
  DEFAULT_CODEX_AUTH_JSON,
  OFFICIAL_BASE_URL,
  OFFICIAL_CODEX_BASE_URL,
  OFFICIAL_CODEX_CONFIG_TOML,
  PRESETS,
  authJsonApiKey,
  buildCodexConfigToml,
  claudeTemplateJson,
  findMatchedPreset,
  setTomlModel,
  tomlBaseUrl,
  tomlModel,
  type ClaudeModelSlot,
  type ProviderPreset,
} from "./providerPresets";

const EMPTY_FORM: ProviderFormValue = {
  name: "",
  remark: "",
  baseUrl: "",
  apiKey: "",
  model: "",
  settingsJson: "",
  configToml: "",
  authJson: "",
};

const EMPTY_SLOTS: Record<ClaudeModelSlot, string> = { fable: "", sonnet: "", opus: "", haiku: "" };

/** Initial form state per engine. Claude seeds the JSON editor from the
 *  stored settingsConfig (edit), the flat fields (legacy channels), or the
 *  official-direct template (add); codex seeds config.toml/auth.json the
 *  same way. */
function initialForm(engine: EngineId, initial?: ProviderFormValue): ProviderFormValue {
  const base: ProviderFormValue = { ...EMPTY_FORM, ...initial };
  if (base.models) base.models = normalizeModelIds(base.models);
  if (engine === "claude") {
    if (base.settingsJson.trim()) return base;
    if (initial) {
      // Legacy flat channel: migrate its fields into the default template.
      const extra: Record<string, string> = {};
      if (base.model.trim()) extra.ANTHROPIC_MODEL = base.model.trim();
      return {
        ...base,
        settingsJson: claudeTemplateJson(base.baseUrl.trim(), base.apiKey.trim(), extra),
      };
    }
    // New channel: official direct selected, matching the reference dialog.
    return {
      ...base,
      baseUrl: OFFICIAL_BASE_URL,
      settingsJson: claudeTemplateJson(OFFICIAL_BASE_URL, ""),
    };
  }
  if (engine === "codex") {
    return {
      ...base,
      configToml: base.configToml.trim()
        ? base.configToml
        : initial
          ? buildCodexConfigToml(
              "ccgui",
              base.baseUrl.trim() || "https://api.example.com/v1",
              base.model.trim() || "gpt-5.1-codex",
              "chat",
            )
          : OFFICIAL_CODEX_CONFIG_TOML,
      authJson: base.authJson.trim()
        ? base.authJson
        : base.apiKey
          ? JSON.stringify({ OPENAI_API_KEY: base.apiKey }, null, 2)
          : DEFAULT_CODEX_AUTH_JSON,
    };
  }
  return base;
}

/** Claude model-slot values parsed out of a settings.json text. */
function slotsFromJson(settingsJson: string): Record<ClaudeModelSlot, string> {
  try {
    const parsed: unknown = JSON.parse(settingsJson);
    const env = (parsed as Record<string, unknown> | null)?.env;
    if (!env || typeof env !== "object") return { ...EMPTY_SLOTS };
    const read = (key: string) => {
      const v = (env as Record<string, unknown>)[key];
      return typeof v === "string" ? v : "";
    };
    return {
      fable: read("ANTHROPIC_DEFAULT_FABLE_MODEL"),
      sonnet: read("ANTHROPIC_DEFAULT_SONNET_MODEL"),
      opus: read("ANTHROPIC_DEFAULT_OPUS_MODEL"),
      haiku: read("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
    };
  } catch {
    return { ...EMPTY_SLOTS };
  }
}

/**
 * Form state + mutations for ProviderDialog: the flat ProviderFormValue, the
 * claude model slots mirrored into the JSON editor both ways, preset
 * selection, 拉取模型, and the per-engine validity/submit mapping. The dialog
 * component itself only wires these into the section components.
 */
export function useProviderForm({
  engine,
  initial,
  onSubmit,
}: {
  engine: EngineId;
  initial?: ProviderFormValue;
  onSubmit: (value: ProviderFormValue) => void;
}): ProviderForm {
  const { t } = useTranslation();
  const isClaude = engine === "claude";
  const isCodex = engine === "codex";
  const [value, setValue] = useState<ProviderFormValue>(() => initialForm(engine, initial));
  // Model slots start empty on add (the template's env carries the defaults,
  // same as the reference); on edit they mirror the stored settings.json.
  const [slots, setSlots] = useState<Record<ClaudeModelSlot, string>>(() =>
    isClaude && initial?.settingsJson ? slotsFromJson(initial.settingsJson) : { ...EMPTY_SLOTS },
  );
  const [jsonError, setJsonError] = useState("");
  const [authError, setAuthError] = useState("");
  const [tomlError, setTomlError] = useState("");
  const baseUrl = isCodex ? tomlBaseUrl(value.configToml) : value.baseUrl.trim();
  const apiKey = isCodex ? authJsonApiKey(value.authJson) : value.apiKey.trim();
  const connection = JSON.stringify([baseUrl, apiKey]);
  const [fetch, setFetch] = useState<{
    connection: string;
    models: string[];
    loading?: boolean;
    error?: string;
  }>();
  const requestId = useRef(0);
  const currentFetch = fetch?.connection === connection ? fetch : undefined;

  const presets = PRESETS[engine] ?? [];
  const patch = (p: Partial<ProviderFormValue>) => {
    if (p.configToml !== undefined) setTomlError("");
    setValue((v) => ({ ...v, ...p }));
  };

  // ── claude JSON <-> field sync ────────────────────────────────────────────

  /** Write one env key into the JSON editor's text. A text the user broke
   *  (invalid JSON) is left untouched — the editor error is already shown. */
  const updateClaudeEnv = (key: string, val: string) => {
    let parsed: Record<string, unknown>;
    try {
      parsed = value.settingsJson ? (JSON.parse(value.settingsJson) as Record<string, unknown>) : {};
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return;
    } catch {
      return;
    }
    const prevEnv = (parsed.env ?? {}) as Record<string, unknown>;
    const nextEnv = { ...prevEnv };
    if (val.trim()) nextEnv[key] = val;
    else delete nextEnv[key];
    const next =
      Object.keys(nextEnv).length > 0
        ? { ...parsed, env: nextEnv }
        : Object.fromEntries(Object.entries(parsed).filter(([k]) => k !== "env"));
    patch({ settingsJson: JSON.stringify(next, null, 2) });
    setJsonError("");
  };

  const onJsonChange = (text: string) => {
    try {
      const parsed = JSON.parse(text) as Record<string, unknown>;
      const env = (parsed.env ?? {}) as Record<string, unknown>;
      const read = (key: string) => {
        const v = env[key];
        return typeof v === "string" ? v : "";
      };
      setSlots({
        fable: read("ANTHROPIC_DEFAULT_FABLE_MODEL"),
        sonnet: read("ANTHROPIC_DEFAULT_SONNET_MODEL"),
        opus: read("ANTHROPIC_DEFAULT_OPUS_MODEL"),
        haiku: read("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
      });
      setValue((v) => ({
        ...v,
        settingsJson: text,
        baseUrl: read("ANTHROPIC_BASE_URL"),
        apiKey: read("ANTHROPIC_AUTH_TOKEN") || read("ANTHROPIC_API_KEY"),
      }));
      setJsonError("");
    } catch {
      setValue((v) => ({ ...v, settingsJson: text }));
      setJsonError(t("settings.cliJsonError"));
    }
  };

  const handleFormatJson = () => {
    try {
      patch({ settingsJson: JSON.stringify(JSON.parse(value.settingsJson), null, 2) });
      setJsonError("");
    } catch {
      setJsonError(t("settings.cliJsonError"));
    }
  };

  const handleFormatAuthJson = () => {
    try {
      patch({ authJson: JSON.stringify(JSON.parse(value.authJson), null, 2) });
      setAuthError("");
    } catch {
      setAuthError(t("settings.cliAuthJsonError"));
    }
  };

  // ── presets ───────────────────────────────────────────────────────────────

  const selectPreset = (preset: ProviderPreset) => {
    if (isClaude) {
      const slotEnv = preset.env ?? {};
      setSlots({
        fable: slotEnv.ANTHROPIC_DEFAULT_FABLE_MODEL ?? "",
        sonnet: slotEnv.ANTHROPIC_DEFAULT_SONNET_MODEL ?? "",
        opus: slotEnv.ANTHROPIC_DEFAULT_OPUS_MODEL ?? "",
        haiku: slotEnv.ANTHROPIC_DEFAULT_HAIKU_MODEL ?? "",
      });
      setValue((v) => ({
        ...v,
        name: preset.name,
        baseUrl: preset.baseUrl,
        settingsJson: claudeTemplateJson(preset.baseUrl, v.apiKey.trim(), slotEnv),
      }));
      setJsonError("");
    } else if (isCodex) {
      setValue((v) => ({
        ...v,
        name: preset.name,
        configToml: buildCodexConfigToml(
          preset.name,
          preset.baseUrl,
          preset.model || "gpt-5.1-codex",
          preset.wireApi ?? "chat",
        ),
      }));
    } else {
      setValue((v) => ({ ...v, name: preset.name, baseUrl: preset.baseUrl, model: preset.model }));
    }
    resetFetch();
  };

  const selectOfficial = () => {
    if (isClaude) {
      setSlots({ ...EMPTY_SLOTS });
      setValue((v) => ({
        ...v,
        baseUrl: OFFICIAL_BASE_URL,
        settingsJson: claudeTemplateJson(OFFICIAL_BASE_URL, v.apiKey.trim()),
      }));
      setJsonError("");
    } else if (isCodex) {
      patch({ configToml: OFFICIAL_CODEX_CONFIG_TOML });
    }
    resetFetch();
  };

  const selectCustom = () => {
    if (isClaude) {
      setSlots({ ...EMPTY_SLOTS });
      setValue((v) => ({
        ...v,
        baseUrl: "",
        settingsJson: claudeTemplateJson("", v.apiKey.trim()),
      }));
      setJsonError("");
    } else if (isCodex) {
      patch({
        configToml: buildCodexConfigToml(
          "custom",
          "https://api.example.com/v1",
          "gpt-5.1-codex",
          "responses",
        ),
      });
    } else {
      patch({ baseUrl: "" });
    }
    resetFetch();
  };

  // ── fetch models ──────────────────────────────────────────────────────────

  function resetFetch() {
    requestId.current++;
    setFetch(undefined);
  }

  const handleFetchModels = async () => {
    if (!baseUrl) return;
    const id = ++requestId.current;
    const previous = currentFetch?.models ?? [];
    setFetch({ connection, models: previous, loading: true });
    try {
      const result = await ipc.fetchProviderModels(baseUrl, apiKey);
      if (id !== requestId.current) return;
      const models = normalizeModelIds(result.models);
      setFetch({
        connection,
        models,
        error: models.length === 0 ? t("settings.cliFetchModelsEmpty") : undefined,
      });
    } catch (e) {
      if (id !== requestId.current) return;
      const message = e instanceof Error ? e.message : String(e);
      setFetch({ connection, models: previous, error: message || t("settings.cliFetchModelsError") });
    }
  };

  const setDefaultModel = (model: string) => {
    if (!isChatModelId(model)) return;
    if (isClaude) updateClaudeEnv("ANTHROPIC_MODEL", model);
    else if (isCodex) {
      try {
        patch({ configToml: setTomlModel(value.configToml, model) });
      } catch (error) {
        setTomlError(error instanceof Error ? error.message : String(error));
        return;
      }
    }
    else patch({ model });
    setValue((v) => ({ ...v, models: normalizeModelIds([...(v.models ?? []), model]) }));
  };

  // ── validity & submit ─────────────────────────────────────────────────────

  const official = isClaude
    ? value.baseUrl === OFFICIAL_BASE_URL
    : isCodex
      ? tomlBaseUrl(value.configToml) === OFFICIAL_CODEX_BASE_URL
      : false;
  const matchedPreset = findMatchedPreset(
    presets,
    isCodex ? tomlBaseUrl(value.configToml) : value.baseUrl,
  );

  const jsonValid = (() => {
    if (!isClaude) return true;
    try {
      const parsed: unknown = JSON.parse(value.settingsJson || "{}");
      return !!parsed && typeof parsed === "object" && !Array.isArray(parsed);
    } catch {
      return false;
    }
  })();
  const authValid = (() => {
    if (!isCodex || !value.authJson.trim()) return true;
    try {
      JSON.parse(value.authJson);
      return true;
    } catch {
      return false;
    }
  })();
  const defaultModel = isClaude
    ? jsonValid ? providerModel(engine, { settingsConfig: JSON.parse(value.settingsJson || "{}") }) : ""
    : isCodex ? tomlModel(value.configToml) : value.model.trim();
  const valid =
    value.name.trim() !== "" &&
    (isCodex ? value.configToml.trim() !== "" : value.baseUrl.trim() !== "") &&
    jsonValid &&
    authValid;

  const submit = () => {
    if (!valid) return;
    const models = value.models === undefined && !currentFetch?.models.length
      ? undefined
      : normalizeModelIds(value.models ?? []);
    if (isCodex) {
      try {
        parseToml(value.configToml);
        setTomlError("");
      } catch (error) {
        setTomlError(error instanceof Error ? error.message : String(error));
        return;
      }
      // Flat mirrors for the row display and model picker; the backend
      // applies the TOML/auth.json themselves.
      onSubmit({
        ...value,
        models,
        baseUrl: tomlBaseUrl(value.configToml),
        apiKey: authJsonApiKey(value.authJson),
        model: tomlModel(value.configToml),
      });
      return;
    }
    onSubmit({ ...value, models });
  };

  return {
    value,
    patch,
    slots,
    setSlots,
    jsonError,
    tomlError,
    authError,
    setAuthError,
    modelChoices: normalizeModelIds([...(initial?.models ?? []), ...(currentFetch?.models ?? [])]),
    defaultModel,
    fetching: currentFetch?.loading ?? false,
    fetchError: currentFetch?.error ?? "",
    canFetchModels: Boolean(baseUrl) && jsonValid && authValid,
    setDefaultModel,
    presets,
    official,
    matchedPreset,
    jsonValid,
    authValid,
    valid,
    updateClaudeEnv,
    onJsonChange,
    handleFormatJson,
    handleFormatAuthJson,
    selectPreset,
    selectOfficial,
    selectCustom,
    handleFetchModels,
    submit,
  };
}

/** State + handler bundle returned by useProviderForm; the section
 *  components take it as a single `form` prop. */
export interface ProviderForm {
  value: ProviderFormValue;
  patch: (p: Partial<ProviderFormValue>) => void;
  slots: Record<ClaudeModelSlot, string>;
  setSlots: Dispatch<SetStateAction<Record<ClaudeModelSlot, string>>>;
  jsonError: string;
  tomlError: string;
  authError: string;
  setAuthError: Dispatch<SetStateAction<string>>;
  modelChoices: string[];
  defaultModel: string;
  fetching: boolean;
  fetchError: string;
  canFetchModels: boolean;
  setDefaultModel: (model: string) => void;
  presets: ProviderPreset[];
  official: boolean;
  matchedPreset: ProviderPreset | undefined;
  jsonValid: boolean;
  authValid: boolean;
  valid: boolean;
  updateClaudeEnv: (key: string, val: string) => void;
  onJsonChange: (text: string) => void;
  handleFormatJson: () => void;
  handleFormatAuthJson: () => void;
  selectPreset: (preset: ProviderPreset) => void;
  selectOfficial: () => void;
  selectCustom: () => void;
  handleFetchModels: () => Promise<void>;
  submit: () => void;
}
