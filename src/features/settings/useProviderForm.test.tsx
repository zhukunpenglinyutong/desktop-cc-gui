import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { errorText } from "@/lib/errors";
import { providerEntries, providerModelConnection, type EngineId } from "./providers";
import { OFFICIAL_CODEX_BASE_URL, tomlBaseUrl } from "./providerPresets";
import type { ProviderFormValue } from "./ProviderDialog";
import { useProviderForm, type ProviderForm } from "./useProviderForm";

const fetchModels = vi.hoisted(() => vi.fn());
vi.mock("@/lib/ipc", () => ({ ipc: { fetchProviderModels: fetchModels } }));

let root: Root;
let form: ProviderForm;
const onSubmit = vi.fn();
function Probe({ engine, initial }: { engine: EngineId; initial?: ProviderFormValue }) {
  form = useProviderForm({ engine, initial, onSubmit });
  return null;
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  root = createRoot(document.createElement("div"));
  vi.resetAllMocks();
});
afterEach(() => act(() => root.unmount()));

const endpointA = "http://127.0.0.1:4100/v1";
const endpointB = "http://127.0.0.1:4200/v1";
const a = `endpoint-a = { base_url = ' ${endpointA} ' }`;
const b = `endpoint-b = { base_url = '${endpointB}' }`;
const single = `[model_providers.endpoint-a]\nbase_url = '${endpointA}'`;
const destinations = [`${a}, ${b}`, `${b}, ${a}`].flatMap((entries, index) => {
  const tables = `model_providers = { ${entries} }`;
  return [
    { name: `A order ${index}`, text: `model_provider = 'endpoint-a'\n${tables}`, url: endpointA },
    { name: `B order ${index}`, text: `model_provider = 'endpoint-b'\n${tables}`, url: endpointB },
    { name: `unselected order ${index}`, text: tables, url: "" },
  ];
});

describe("Codex channel destination", () => {
  it.each([
    ...destinations,
    { name: "single", text: single, url: endpointA },
    { name: "missing", text: `model_provider = 'missing'\n${single}`, url: "" },
    { name: "invalid", text: `model_provider = 42\n${single}`, url: "" },
    { name: "official", text: "model_provider = 'openai'", url: OFFICIAL_CODEX_BASE_URL },
    { name: "official with unused table", text: `model_provider = 'openai'\n${single}`, url: OFFICIAL_CODEX_BASE_URL },
    { name: "malformed", text: "[test-placeholder", url: "" },
  ])("keeps the editor, saved mirror and manual refresh consistent for $name", async ({ text, url, name }) => {
    const config = `# test-placeholder\n${text}\n`;
    const raw = {
      baseUrl: "http://127.0.0.1:4300/v1",
      env: { OPENAI_BASE_URL: "http://127.0.0.1:4400/v1" },
      settingsConfig: { config },
    };
    const [entry] = providerEntries("codex", { current: null, providers: { test: raw } });
    const initial = {
      ...providerModelConnection("codex", entry),
      name: "test-placeholder", remark: "", model: "", settingsJson: "",
      configToml: config, authJson: '{"OPENAI_API_KEY":"test-placeholder"}',
    };
    fetchModels.mockResolvedValue({ models: [] });
    act(() => root.render(<Probe engine="codex" initial={initial} />));
    expect(fetchModels).not.toHaveBeenCalled();
    await act(async () => { await form.handleFetchModels(); });
    act(() => form.submit());
    expect(form.value.configToml).toBe(config);
    expect(tomlBaseUrl(config)).toBe(url);
    expect(initial.baseUrl).toBe(url);
    expect(form.valid).toBe(Boolean(url));
    expect(form.canFetchModels).toBe(Boolean(url));
    expect(fetchModels.mock.calls.map(([baseUrl]) => baseUrl)).toEqual(url ? [url] : []);
    expect(onSubmit.mock.calls.map(([value]) => [value.baseUrl, value.configToml])).toEqual(url ? [[url, config]] : []);
    if (!url) {
      expect(form.tomlError).toBeTruthy();
      expect(form.tomlError).not.toContain("test-placeholder");
      if (name !== "malformed") {
        expect(form.tomlError).toContain("model_provider");
        expect(form.tomlError).toBe(errorText("CCGUI_CODEX_PROVIDER_SELECTION_REQUIRED"));
      }
    }
  });

  it("drops late results when a selection is removed and accepts an editor correction", async () => {
    const pending = Promise.withResolvers<{ models: string[] }>();
    fetchModels.mockReturnValueOnce(pending.promise).mockResolvedValue({ models: ["current"] });
    act(() => root.render(<Probe engine="codex" />));
    const tables = `model_providers = { ${a}, ${b} }`;
    act(() => form.patch({ name: "test-placeholder", configToml: `model_provider = 'endpoint-a'\n${tables}` }));
    act(() => { void form.handleFetchModels(); });
    act(() => form.patch({ configToml: tables }));
    await act(async () => { pending.resolve({ models: ["obsolete"] }); });
    expect(form.fetchedModels).toEqual([]);
    expect(form.tomlError).toContain("model_provider");
    await act(async () => { await form.handleFetchModels(); });
    act(() => form.patch({ configToml: `model_provider = 'endpoint-b'\n${tables}` }));
    expect(form.tomlError).toBe("");
    await act(async () => { await form.handleFetchModels(); });
    expect(fetchModels.mock.calls.map(([baseUrl]) => baseUrl)).toEqual([endpointA, endpointB]);
    expect(form.fetchedModels).toEqual(["current"]);
  });
});

describe("provider models", () => {
  it.each(["success", "failure"])("drops a late %s after a preset change", async (outcome) => {
    const pending = Promise.withResolvers<{ models: string[] }>();
    fetchModels.mockReturnValueOnce(pending.promise).mockResolvedValue({ models: ["current"] });
    act(() => root.render(<Probe engine="claude" />));
    act(() => { void form.handleFetchModels(); });
    act(() => form.selectPreset(form.presets[0]));
    await act(async () => { await form.handleFetchModels(); });
    await act(async () => {
      if (outcome === "success") pending.resolve({ models: ["stale"] });
      else pending.reject(new Error("obsolete"));
    });
    expect(form.fetchedModels).toEqual(["current"]);
    expect(form.fetchError).toBe("");
    expect(form.fetching).toBe(false);
  });

  it("keeps two field edits in the same batch", () => {
    act(() => root.render(<Probe engine="claude" />));
    act(() => {
      form.updateClaudeEnv("ANTHROPIC_DEFAULT_FABLE_MODEL", "one");
      form.updateClaudeEnv("ANTHROPIC_DEFAULT_HAIKU_MODEL", "two");
    });
    expect(JSON.parse(form.value.settingsJson).env).toMatchObject({
      ANTHROPIC_DEFAULT_FABLE_MODEL: "one", ANTHROPIC_DEFAULT_HAIKU_MODEL: "two",
    });
  });

  it.each(["{broken", "null", "[1]", '{"env":1}'])("keeps invalid Claude JSON %s untouched", (bad) => {
    act(() => root.render(<Probe engine="claude" />));
    act(() => {
      form.patch({ name: "fixture" });
      form.onJsonChange(bad);
    });
    act(() => form.handleFormatJson());
    act(() => form.updateClaudeEnv("ANTHROPIC_BASE_URL", "https://fixture.invalid"));
    expect(form.value.settingsJson).toBe(bad);
    expect(form.jsonError).toBeTruthy();
    expect(form.valid).toBe(false);
    act(() => form.submit());
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it("mirrors Claude env without dropping unrelated JSON", () => {
    act(() => root.render(<Probe engine="claude" />));
    act(() => form.onJsonChange('{"extra":42,"env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"m","ANTHROPIC_BASE_URL":"https://fixture.invalid"}}'));
    expect(form.value.baseUrl).toBe("https://fixture.invalid");
    expect(form.slots.opus).toBe("m");
    act(() => form.updateClaudeEnv("ANTHROPIC_DEFAULT_OPUS_MODEL", "next"));
    expect(JSON.parse(form.value.settingsJson)).toMatchObject({ extra: 42, env: { ANTHROPIC_DEFAULT_OPUS_MODEL: "next" } });
  });

  it("derives Codex mirrors without rewriting the original files", () => {
    const initial: ProviderFormValue = {
      name: "test", remark: "", model: "old", baseUrl: "", apiKey: "", settingsJson: "",
      configToml: 'model = "model-1"\nmodel_provider = "relay"\n[model_providers.relay]\nbase_url = "https://fixture.invalid"\n# preserved',
      authJson: '{"OPENAI_API_KEY":"fake","extra":42}',
    };
    act(() => root.render(<Probe engine="codex" initial={initial} />));
    act(() => form.submit());
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith({
      ...initial, models: undefined, model: "model-1", baseUrl: "https://fixture.invalid", apiKey: "fake",
    });
  });
});
