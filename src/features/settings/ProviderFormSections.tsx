import { useState } from "react";
import { useTranslation } from "react-i18next";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import Cloud from "lucide-react/dist/esm/icons/cloud";
import Eye from "lucide-react/dist/esm/icons/eye";
import EyeOff from "lucide-react/dist/esm/icons/eye-off";
import Globe from "lucide-react/dist/esm/icons/globe";
import { Input } from "@/components/base/input/input";
import { TextArea } from "@/components/base/input/textarea";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { cx } from "@/utils/cx";
import type { AgyWireProtocol, EngineId } from "./providers";
import {
  CLAUDE_MODEL_SLOTS,
  isOfficialAnthropicEndpoint,
  type ClaudeModelSlot,
  type ProviderPreset,
} from "./providerPresets";
import type { ProviderForm } from "./useProviderForm";

type SectionProps = { engine: EngineId; form: ProviderForm };

const FETCH_DATALIST_ID = "cli-provider-fetched-models";

const slotLabelKey = (slot: ClaudeModelSlot) =>
  `settings.cli${slot.charAt(0).toUpperCase()}${slot.slice(1)}Model`;

/** Brand mark for a preset button: explicit per-preset assets keep relay
 *  providers distinct from the model they happen to serve by default. */
function PresetIcon({ preset }: { preset: ProviderPreset }) {
  return (
    <img
      src={preset.iconSrc}
      alt=""
      className={cx("size-3.5 object-contain", preset.iconClassName)}
      aria-hidden
    />
  );
}

/** Official direct-connection card (claude/codex); selecting it pins the
 *  channel to the vendor's own endpoint. */
function OfficialPresetSection({ engine, form }: SectionProps) {
  const { official, selectOfficial } = form;
  const { t } = useTranslation();
  const isClaude = engine === "claude";
  return (
    <div className="flex flex-col gap-2">
      <p className="text-body-2-medium text-text-secondary">
        {t("settings.cliOfficialSection")}
      </p>
      <button
        type="button"
        aria-pressed={official}
        onClick={selectOfficial}
        className={cx(
          "flex w-full cursor-pointer items-center gap-3 rounded-2lg border p-3 text-left transition-colors",
          official
            ? "border-border-focus-ring bg-background-secondary-default"
            : "border-border-button-default hover:bg-background-secondary-hover",
        )}
      >
        <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-background-tertiary-default text-foreground-icon-primary">
          <EngineIcon engine={engine} size={16} />
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="text-body-medium text-text-primary">
            {isClaude ? t("settings.cliOfficialPreset") : t("settings.cliCodexOfficialPreset")}
          </span>
          <span className="text-body-2-regular text-text-secondary">
            {isClaude
              ? t("settings.cliOfficialPresetDesc")
              : t("settings.cliCodexOfficialPresetDesc")}
          </span>
        </span>
      </button>
    </div>
  );
}

/** Third-party relay preset grid, plus the 自定义配置 escape hatch that
 *  unlocks the URL without prefilling anything. */
function ProxyPresetSection({ engine, form }: SectionProps) {
  const { official, presets, matchedPreset, selectCustom, selectPreset } = form;
  const { t } = useTranslation();
  return (
    <div className="flex flex-col gap-2">
      <p className="text-body-2-medium text-text-secondary">
        {t("settings.cliProxySection")}
      </p>
      <div className="grid grid-cols-3 gap-2">
        {/* Custom unlocks the URL without prefilling a preset. */}
        {[null, ...presets].map((preset) => {
          const selected = preset ? matchedPreset?.name === preset.name : !official && !matchedPreset;
          return (
            <button
              key={preset?.name ?? "custom"}
              type="button"
              aria-pressed={selected}
              onClick={preset ? () => selectPreset(preset) : selectCustom}
              className={cx(
                "flex cursor-pointer items-center gap-1.5 rounded-lg border px-2.5 py-2 text-body-2-regular transition-colors",
                selected
                  ? "border-border-focus-ring bg-background-secondary-default text-text-primary"
                  : "border-border-button-default text-text-secondary hover:bg-background-secondary-hover",
              )}
            >
              {preset ? (
                <span className="shrink-0 text-foreground-icon-secondary">
                  <PresetIcon preset={preset} />
                </span>
              ) : (
                <Globe className="size-3.5 shrink-0" aria-hidden />
              )}
              <span className="truncate">{preset?.name ?? t("settings.cliPresetCustom")}</span>
            </button>
          );
        })}
      </div>
      {engine === "claude" && (
        <p className="text-body-2-regular text-text-tertiary">
          {t("settings.cliProxyHint")}
        </p>
      )}
    </div>
  );
}

/** 拉取模型 button plus its result/error readout; the fetched ids feed the
 *  shared datalist behind the model inputs. */
function FetchModelsControl({ form }: { form: ProviderForm }) {
  const { fetching, fetchError: error, fetchedModels, fetchSource } = form;
  const count = fetchedModels.length;
  const savedCount = form.value.models?.length ?? 0;
  const { t } = useTranslation();
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-center gap-2">
        <button
          type="button"
          onClick={() => void form.handleFetchModels()}
          disabled={fetching || !form.value.baseUrl.trim()}
          className="shrink-0 rounded-lg border border-border-button-default px-2 py-0.5 text-body-2-medium text-text-secondary transition-colors hover:bg-background-secondary-hover disabled:opacity-50"
        >
          {fetching ? t("settings.cliFetchModelsLoading") : t("settings.cliFetchModels")}
        </button>
        {error ? (
          <span className="text-body-2-regular text-text-error-primary">{error}</span>
        ) : count > 0 ? (
          <span className="text-body-2-regular text-text-tertiary">
            {t("settings.cliFetchModelsCount", { count })}
            {fetchSource === "cli" ? ` · ${t("settings.cliFetchModelsCliVerified")}` : ""}
          </span>
        ) : savedCount > 0 ? (
          <span className="text-body-2-regular text-text-tertiary">
            {t("settings.cliSavedModelsCount", { count: savedCount })}
          </span>
        ) : null}
      </div>
      {!fetching && !error && count > 0 && fetchSource === "http_fallback" && (
        <p
          role="status"
          className="rounded-lg border border-border-button-default bg-background-tertiary-warning px-2.5 py-1.5 text-body-2-regular text-text-warning-primary"
        >
          {t("settings.cliFetchModelsHttpFallback")}
        </p>
      )}
    </div>
  );
}

function ModelOptions({ form }: { form: ProviderForm }) {
  return (
    <datalist id={FETCH_DATALIST_ID}>
      {form.availableModels.map((model) => (
        <option key={model} value={model} />
      ))}
    </datalist>
  );
}

/** Choose the editor once. Inactive editors neither mount nor subscribe. */
export function ProviderFormSections(props: SectionProps) {
  const { engine, form } = props;
  const Editor = engine === "claude" ? ClaudeFormSections
    : engine === "codex" ? CodexFormSections
    : engine === "agy" ? AgyFormSections
    : FlatModelSection;
  return (
    <>
      {(engine === "claude" || engine === "codex") && <OfficialPresetSection {...props} />}
      {form.presets.length > 0 && <ProxyPresetSection {...props} />}
      <ProviderBasicFields {...props} />
      <Editor form={form} />
    </>
  );
}

/** name/remark plus the flat URL/key pair (hidden for codex, which edits
 *  config.toml/auth.json instead). The claude fields mirror every keystroke
 *  into the JSON editor's env. */
function ProviderBasicFields({ engine, form }: SectionProps) {
  const { t } = useTranslation();
  const isClaude = engine === "claude";
  const isCodex = engine === "codex";
  const [showKey, setShowKey] = useState(false);
  const { value, patch } = form;
  return (
    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
      <Input
        label={t("settings.cliName")}
        isRequired
        size="small"
        placeholder={t("settings.cliNamePlaceholder")}
        value={value.name}
        onChange={(name) => patch({ name })}
        autoFocus
      />
      <Input
        label={t("settings.cliRemark")}
        size="small"
        placeholder={t("settings.cliRemarkPlaceholder")}
        value={value.remark}
        onChange={(remark) => patch({ remark })}
      />
      {!isCodex && (
        <Input
          label={t("settings.cliBaseUrl")}
          isRequired
          size="small"
          placeholder="https://…"
          value={value.baseUrl}
          onChange={(baseUrl) => {
            patch({ baseUrl });
            if (isClaude) form.updateClaudeEnv("ANTHROPIC_BASE_URL", baseUrl);
          }}
          isDisabled={form.official}
        />
      )}
      {!isCodex && (
        <div className="relative">
          <Input
            label={t("settings.cliApiKey")}
            isRequired
            size="small"
            type={showKey ? "text" : "password"}
            placeholder={isClaude ? "sk-ant-..." : "…"}
            value={value.apiKey}
            onChange={(apiKey) => {
              patch({ apiKey });
              if (isClaude) form.updateClaudeEnv("ANTHROPIC_AUTH_TOKEN", apiKey);
            }}
            fieldClassName="pr-8"
          />
          <button
            type="button"
            aria-label={t("settings.cliApiKey")}
            onClick={() => setShowKey((s) => !s)}
            className="absolute right-2 bottom-1.5 flex size-5 items-center justify-center rounded text-foreground-icon-tertiary hover:text-foreground-icon-primary"
          >
            {showKey ? (
              <EyeOff className="size-4" aria-hidden />
            ) : (
              <Eye className="size-4" aria-hidden />
            )}
          </button>
        </div>
      )}
    </div>
  );
}

/** Claude-only blocks: relay warning, 模型映射 slot inputs, and the
 *  collapsible JSON 配置 editor. */
function ClaudeFormSections({ form }: { form: ProviderForm }) {
  const { t } = useTranslation();
  const { value } = form;
  return (
    <>
      {!isOfficialAnthropicEndpoint(value.baseUrl) && (
        <div className="flex items-center gap-1.5 rounded-lg border border-border-button-default bg-background-secondary-default px-3 py-2 text-body-2-regular text-text-secondary">
          <Cloud className="size-3.5 shrink-0" aria-hidden />
          <span>{t("settings.cliProxyWarning")}</span>
        </div>
      )}

      <ClaudeModelMapping form={form} />
      <ClaudeJsonEditor form={form} />
    </>
  );
}

function ClaudeModelMapping({ form }: { form: ProviderForm }) {
  const { t } = useTranslation();
  const { slots, setSlots } = form;
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center justify-between gap-2">
        <p className="text-body-medium text-text-primary">
          {t("settings.cliModelMapping")}
        </p>
        <FetchModelsControl form={form} />
      </div>
      <ModelOptions form={form} />
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        {CLAUDE_MODEL_SLOTS.map(({ slot, envKey }) => (
          <Input
            key={slot}
            label={t(slotLabelKey(slot))}
            size="small"
            list={FETCH_DATALIST_ID}
            placeholder={t(`${slotLabelKey(slot)}Placeholder`)}
            value={slots[slot]}
            onChange={(model) => {
              setSlots((s) => ({ ...s, [slot]: model }));
              form.updateClaudeEnv(envKey, model);
            }}
          />
        ))}
      </div>
      <p className="text-body-2-regular text-text-tertiary">
        {t("settings.cliModelMappingHint")}
      </p>
    </div>
  );
}

function ClaudeJsonEditor({ form }: { form: ProviderForm }) {
  const { t } = useTranslation();
  const { value } = form;
  const [jsonOpen, setJsonOpen] = useState(true);
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center justify-between gap-2">
        <button
          type="button"
          aria-expanded={jsonOpen}
          onClick={() => setJsonOpen((o) => !o)}
          className="flex items-center gap-1 text-body-medium text-text-primary"
        >
          <ChevronDown
            className={cx("size-3.5 transition-transform", !jsonOpen && "-rotate-90")}
            aria-hidden
          />
          {t("settings.cliJsonConfig")}
        </button>
        <button
          type="button"
          onClick={form.handleFormatJson}
          className="rounded-lg border border-border-button-default px-2 py-0.5 text-body-2-medium text-text-secondary transition-colors hover:bg-background-secondary-hover"
        >
          {t("settings.cliFormatJson")}
        </button>
      </div>
      {jsonOpen && (
        <>
          <p className="text-body-2-regular text-text-tertiary">
            {t("settings.cliJsonConfigDesc")}
          </p>
          <TextArea
            mono
            rows={14}
            spellCheck={false}
            aria-label={t("settings.cliJsonConfig")}
            value={value.settingsJson}
            onChange={form.onJsonChange}
            isInvalid={!form.jsonValid}
            hint={form.jsonError || undefined}
            inputClassName="whitespace-pre"
          />
        </>
      )}
    </div>
  );
}

const AGY_PROTOCOLS: readonly {
  value: AgyWireProtocol;
  labelKey: "settings.cliWireProtocolGenai" | "settings.cliWireProtocolOpenai";
  descKey: "settings.cliWireProtocolGenaiDesc" | "settings.cliWireProtocolOpenaiDesc";
}[] = [
  {
    value: "genai",
    labelKey: "settings.cliWireProtocolGenai",
    descKey: "settings.cliWireProtocolGenaiDesc",
  },
  {
    value: "openai",
    labelKey: "settings.cliWireProtocolOpenai",
    descKey: "settings.cliWireProtocolOpenaiDesc",
  },
];

/** Antigravity (agy) gateway section: wire protocol selector + 拉取模型 + model input. */
function AgyFormSections({ form }: { form: ProviderForm }) {
  const { t } = useTranslation();
  const current = form.value.wireProtocol ?? "genai";
  return (
    <>
      <div className="flex flex-col gap-2">
        <p className="text-body-2-medium text-text-secondary">
          {t("settings.cliWireProtocol")}
        </p>
        <div className="grid grid-cols-2 gap-2">
          {AGY_PROTOCOLS.map((option) => {
            const selected = current === option.value;
            return (
              <button
                key={option.value}
                type="button"
                aria-pressed={selected}
                onClick={() => form.patch({ wireProtocol: option.value })}
                className={cx(
                  "flex cursor-pointer flex-col items-start gap-0.5 rounded-lg border px-3 py-2 text-left transition-colors",
                  selected
                    ? "border-border-focus-ring bg-background-secondary-default text-text-primary"
                    : "border-border-button-default text-text-secondary hover:bg-background-secondary-hover",
                )}
              >
                <span className="text-body-2-medium text-text-primary">
                  {t(option.labelKey)}
                </span>
                <span className="text-[11px] text-text-tertiary">
                  {t(option.descKey)}
                </span>
              </button>
            );
          })}
        </div>
        <p className="text-body-2-regular text-text-tertiary">
          {t("settings.cliWireProtocolHint")}
        </p>
      </div>
      <FlatModelSection form={form} />
    </>
  );
}

/** Flat engines (kimi/grok/pi/omp/dsh): 拉取模型 plus the model input fed by
 *  the shared datalist. */
function FlatModelSection({ form }: { form: ProviderForm }) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-col gap-2">
      <FetchModelsControl form={form} />
      <ModelOptions form={form} />
      <Input
        label={t("settings.cliModel")}
        size="small"
        list={FETCH_DATALIST_ID}
        value={form.value.model}
        onChange={(model) => form.patch({ model })}
      />
    </div>
  );
}

/** Codex-only editors: config.toml plus auth.json with its format button. */
function CodexFormSections({ form }: { form: ProviderForm }) {
  const { t } = useTranslation();
  const { value, patch } = form;
  return (
    <>
      <TextArea
        mono
        rows={10}
        spellCheck={false}
        label={t("settings.cliConfigToml")}
        hint={t("settings.cliConfigTomlHint")}
        value={value.configToml}
        onChange={(configToml) => patch({ configToml })}
        inputClassName="whitespace-pre"
      />
      <div className="flex flex-col gap-2">
        <div className="flex items-center justify-between gap-2">
          <p className="text-body-medium text-text-primary">
            {t("settings.cliAuthJson")}
          </p>
          <button
            type="button"
            onClick={form.handleFormatAuthJson}
            className="rounded-lg border border-border-button-default px-2 py-0.5 text-body-2-medium text-text-secondary transition-colors hover:bg-background-secondary-hover"
          >
            {t("settings.cliFormatJson")}
          </button>
        </div>
        <TextArea
          mono
          rows={4}
          spellCheck={false}
          aria-label={t("settings.cliAuthJson")}
          value={value.authJson}
          onChange={(authJson) => {
            patch({ authJson });
            form.setAuthError("");
          }}
          isInvalid={!form.authValid}
          hint={form.authError || t("settings.cliAuthJsonHint")}
          inputClassName="whitespace-pre"
        />
      </div>
    </>
  );
}
