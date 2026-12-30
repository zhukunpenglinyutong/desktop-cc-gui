import { useCallback, useLayoutEffect, useMemo, useRef, useState, type Dispatch, type SetStateAction } from "react";
import { useTranslation } from "react-i18next";
import { ipc } from "@/lib/ipc";
import { parse as parseToml } from "smol-toml";
import { isChatModelId, normalizeModelIds, providerModel, type EngineId } from "./providers";
import type { ProviderFormValue } from "./ProviderDialog";
import {
  CLAUDE_MODEL_SLOTS,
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

type ChangeValue = Dispatch<SetStateAction<ProviderFormValue>>;
type ModelSlots = Record<ClaudeModelSlot, string>;

function objectValue(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === "object" && !Array.isArray(value);
}

function readClaudeSettings(text: string) {
  try {
    const settings: unknown = JSON.parse(text);
    if (!objectValue(settings)) return null;
    const env = settings.env === undefined ? {} : settings.env;
    if (!objectValue(env)) return null;
    return { settings, env };
  } catch {
    return null;
  }
}

function modelSlots(env: Record<string, unknown>): ModelSlots {
  const slots = { ...EMPTY_SLOTS };
  for (const { slot, envKey } of CLAUDE_MODEL_SLOTS) {
    const model = env[envKey];
    if (typeof model === "string") slots[slot] = model;
  }
  return slots;
}

function withClaudeEnv(value: ProviderFormValue, key: string, text: string): ProviderFormValue {
  const parsed = readClaudeSettings(value.settingsJson);
  if (!parsed) return value;
  const env = { ...parsed.env };
  if (text.trim()) env[key] = text;
  else delete env[key];
  const settings = { ...parsed.settings };
  if (Object.keys(env).length) settings.env = env;
  else delete settings.env;
  return { ...value, settingsJson: JSON.stringify(settings, null, 2) };
}

function useClaudeFields(
  isClaude: boolean,
  initial: ProviderFormValue | undefined,
  value: ProviderFormValue,
  setValue: ChangeValue,
) {
  const { t } = useTranslation();
  const [slots, setSlots] = useState<ModelSlots>(() =>
    modelSlots(isClaude && initial?.settingsJson ? readClaudeSettings(initial.settingsJson)?.env ?? {} : {}),
  );
  const [jsonError, setJsonError] = useState("");
  const jsonValid = useMemo(
    () => !isClaude || readClaudeSettings(value.settingsJson) !== null,
    [isClaude, value.settingsJson],
  );

  const updateClaudeEnv = (key: string, val: string) => {
    // Multiple changes can share a render. Merge against the latest JSON,
    // leaving malformed text exactly as the user typed it.
    setValue((current) => withClaudeEnv(current, key, val));
  };

  const onJsonChange = (text: string) => {
    const parsed = readClaudeSettings(text);
    if (!parsed) {
      setValue((current) => ({ ...current, settingsJson: text }));
      setJsonError(t("settings.cliJsonError"));
      return;
    }
    const { env } = parsed;
    const read = (key: string) => typeof env[key] === "string" ? env[key] : "";
    setSlots(modelSlots(env));
    setValue((current) => ({
      ...current,
      settingsJson: text,
      baseUrl: read("ANTHROPIC_BASE_URL"),
      apiKey: read("ANTHROPIC_AUTH_TOKEN") || read("ANTHROPIC_API_KEY"),
    }));
    setJsonError("");
  };

  const handleFormatJson = () => {
    const parsed = readClaudeSettings(value.settingsJson);
    if (!parsed) {
      setJsonError(t("settings.cliJsonError"));
      return;
    }
    setValue((current) => ({ ...current, settingsJson: JSON.stringify(parsed.settings, null, 2) }));
    setJsonError("");
  };

  return { slots, setSlots, jsonError, setJsonError, jsonValid, updateClaudeEnv, onJsonChange, handleFormatJson };
}

function usePresetSelection(
  engine: EngineId,
  setValue: ChangeValue,
  { setSlots, setJsonError }: ReturnType<typeof useClaudeFields>,
  resetFetch: () => void,
) {
  const isClaude = engine === "claude";
  const isCodex = engine === "codex";
  const patch = (p: Partial<ProviderFormValue>) => setValue((v) => ({ ...v, ...p }));

  const selectPreset = (preset: ProviderPreset) => {
    if (isClaude) {
      const slotEnv = preset.env ?? {};
      setSlots(modelSlots(slotEnv));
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
  return { selectPreset, selectOfficial, selectCustom };
}

function useModelFetch(baseUrl: string, apiKey: string) {
  const { t } = useTranslation();
  const [fetchedModels, setFetchedModels] = useState<string[]>([]);
  const [fetching, setFetching] = useState(false);
  const [fetchError, setFetchError] = useState("");
  const request = useRef(0);
  const resetFetch = useCallback(() => {
    request.current++;
    setFetchedModels([]);
    setFetchError("");
    setFetching(false);
  }, []);

  useLayoutEffect(() => {
    resetFetch();
    return () => { request.current++; };
  }, [baseUrl, apiKey, resetFetch]);

  const handleFetchModels = async () => {
    if (!baseUrl) return;
    const id = ++request.current;
    setFetching(true);
    setFetchError("");
    try {
      const result = await ipc.fetchProviderModels(baseUrl, apiKey);
      if (id !== request.current) return;
      const ids = normalizeModelIds(result.models);
      setFetchedModels(ids);
      if (ids.length === 0) setFetchError(t("settings.cliFetchModelsEmpty"));
    } catch (e) {
      if (id !== request.current) return;
      const message = e instanceof Error ? e.message : String(e);
      setFetchError(message || t("settings.cliFetchModelsError"));
    } finally {
      if (id === request.current) setFetching(false);
    }
  };
  return { fetchedModels, fetching, fetchError, resetFetch, handleFetchModels };
}

function canParseJson(text: string) {
  try {
    JSON.parse(text);
    return true;
  } catch {
    return false;
  }
}

function submissionValue(isCodex: boolean, value: ProviderFormValue): ProviderFormValue {
  if (!isCodex) return value;
  // Mirror the visible Codex fields without reserializing either native file.
  return {
    ...value,
    baseUrl: tomlBaseUrl(value.configToml),
    apiKey: authJsonApiKey(value.authJson),
    model: tomlModel(value.configToml),
  };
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
}) {
  const { t } = useTranslation();
  const isClaude = engine === "claude";
  const isCodex = engine === "codex";
  const [value, setValue] = useState<ProviderFormValue>(() => initialForm(engine, initial));
  const [authError, setAuthError] = useState("");
  const [tomlError, setTomlError] = useState("");
  const presets = PRESETS[engine] ?? [];
  const patch = (p: Partial<ProviderFormValue>) => {
    if (p.configToml !== undefined) setTomlError("");
    setValue((v) => ({ ...v, ...p }));
  };
  const baseUrl = isCodex ? tomlBaseUrl(value.configToml) : value.baseUrl;
  const { resetFetch, ...models } = useModelFetch(
    isCodex ? baseUrl : baseUrl.trim(),
    isCodex ? authJsonApiKey(value.authJson) : value.apiKey,
  );
  const claude = useClaudeFields(isClaude, initial, value, setValue);
  const { slots, setSlots, jsonError, jsonValid, updateClaudeEnv, onJsonChange, handleFormatJson } = claude;
  const selection = usePresetSelection(engine, setValue, claude, resetFetch);

  const handleFormatAuthJson = () => {
    try {
      patch({ authJson: JSON.stringify(JSON.parse(value.authJson), null, 2) });
      setAuthError("");
    } catch {
      setAuthError(t("settings.cliAuthJsonError"));
    }
  };

  const official = isClaude
    ? value.baseUrl === OFFICIAL_BASE_URL
    : isCodex
      ? baseUrl === OFFICIAL_CODEX_BASE_URL
      : false;
  const matchedPreset = findMatchedPreset(presets, baseUrl);

  const authValid = !isCodex || !value.authJson.trim() || canParseJson(value.authJson);
  const defaultModel = isClaude
    ? jsonValid ? providerModel(engine, { settingsConfig: JSON.parse(value.settingsJson || "{}") }) : ""
    : isCodex ? tomlModel(value.configToml) : value.model.trim();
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

  const valid =
    value.name.trim() !== "" &&
    (isCodex ? value.configToml.trim() !== "" : value.baseUrl.trim() !== "") &&
    jsonValid &&
    authValid;

  const submit = () => {
    if (!valid) return;
    const selected = value.models === undefined && !models.fetchedModels.length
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
    }
    onSubmit(submissionValue(isCodex, { ...value, models: selected }));
  };

  return {
    value,
    patch,
    slots,
    setSlots,
    jsonError,
    authError,
    setAuthError,
    ...models,
    tomlError,
    modelChoices: normalizeModelIds([...(initial?.models ?? []), ...models.fetchedModels]),
    defaultModel,
    canFetchModels: Boolean(baseUrl.trim()) && jsonValid && authValid,
    setDefaultModel,
    ...selection,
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
    submit,
  };
}

/** State + handler bundle returned by useProviderForm; the section
 *  components take it as a single `form` prop. */
export type ProviderForm = ReturnType<typeof useProviderForm>;
