import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import type { EngineId } from "./providers";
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
    expect(fetchModels).toHaveBeenLastCalledWith(form.value.baseUrl, form.value.apiKey, "claude");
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
      configToml: 'model = "model-1"\nbase_url = "https://fixture.invalid"\n# preserved',
      authJson: '{"OPENAI_API_KEY":"fake","extra":42}',
    };
    act(() => root.render(<Probe engine="codex" initial={initial} />));
    act(() => form.submit());
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith({
      ...initial, model: "model-1", baseUrl: "https://fixture.invalid", apiKey: "fake",
    });
  });

  it("handles agy wireProtocol, persists fetched models, and clears stale models on protocol change", async () => {
    fetchModels.mockResolvedValueOnce({ models: ["gemini-2.5-pro", "claude-sonnet-4-6"], endpoint: "agy models (genai)" });
    act(() => root.render(<Probe engine="agy" />));
    expect(form.value.wireProtocol).toBe("genai");
    act(() => form.patch({ name: "My GW", baseUrl: "https://gw.example", apiKey: "sk-agy" }));
    await act(async () => { await form.handleFetchModels(); });
    expect(fetchModels).toHaveBeenCalledWith("https://gw.example", "sk-agy", "agy", "genai");
    expect(form.value.models).toEqual(["gemini-2.5-pro", "claude-sonnet-4-6"]);
    expect(form.availableModels).toEqual(["gemini-2.5-pro", "claude-sonnet-4-6"]);

    // Switching wireProtocol clears previously fetched models and sends the new protocol.
    fetchModels.mockResolvedValueOnce({ models: ["deepseek-r1"], endpoint: "agy models (openai)" });
    act(() => form.patch({ wireProtocol: "openai" }));
    expect(form.value.models).toEqual([]);
    await act(async () => { await form.handleFetchModels(); });
    expect(fetchModels).toHaveBeenLastCalledWith("https://gw.example", "sk-agy", "agy", "openai");
    expect(form.value.models).toEqual(["deepseek-r1"]);
  });

  it("preserves initial saved agy models on edit mount", () => {
    const initial: ProviderFormValue = {
      name: "Saved GW",
      remark: "",
      baseUrl: "https://gw.example",
      apiKey: "sk-agy",
      model: "deepseek-r1",
      settingsJson: "",
      configToml: "",
      authJson: "",
      wireProtocol: "openai",
      models: ["deepseek-r1", "qwen3-coder"],
    };
    act(() => root.render(<Probe engine="agy" initial={initial} />));
    expect(form.value.wireProtocol).toBe("openai");
    expect(form.value.models).toEqual(["deepseek-r1", "qwen3-coder"]);
    expect(form.availableModels).toEqual(["deepseek-r1", "qwen3-coder"]);
  });

  it("clears agy models on apiKey change, records fetchSource, and blocks submit while fetching", async () => {
    const pending = Promise.withResolvers<{
      models: string[];
      endpoint: string;
      source?: "cli" | "http_fallback";
    }>();
    fetchModels
      .mockResolvedValueOnce({
        models: ["gemini-2.5-pro"],
        endpoint: "http://gw/v1beta/models",
        source: "http_fallback",
      })
      .mockReturnValueOnce(pending.promise);

    act(() => root.render(<Probe engine="agy" />));
    act(() => form.patch({ name: "My GW", baseUrl: "https://gw.example", apiKey: "sk-1" }));
    await act(async () => { await form.handleFetchModels(); });
    expect(form.value.models).toEqual(["gemini-2.5-pro"]);
    expect(form.fetchSource).toBe("http_fallback");

    // Changing apiKey invalidates persisted models and fetchSource.
    act(() => form.patch({ apiKey: "sk-2" }));
    expect(form.value.models).toEqual([]);
    expect(form.fetchSource).toBeNull();

    // While a fetch is in flight, submit must be blocked so an empty models[]
    // cannot be committed prematurely.
    act(() => { void form.handleFetchModels(); });
    expect(form.fetching).toBe(true);
    act(() => form.submit());
    expect(onSubmit).not.toHaveBeenCalled();

    await act(async () => {
      pending.resolve({
        models: ["deepseek-r1"],
        endpoint: "agy models (genai)",
        source: "cli",
      });
    });
    expect(form.fetching).toBe(false);
    expect(form.fetchSource).toBe("cli");
    act(() => form.submit());
    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit.mock.calls[0][0].models).toEqual(["deepseek-r1"]);
  });
});
