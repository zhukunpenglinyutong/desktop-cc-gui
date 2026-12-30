import { describe, expect, it } from "vitest";
import { parse } from "smol-toml";
import {
  PRESETS,
  codexEndpoint,
  OFFICIAL_CODEX_BASE_URL,
  tomlBaseUrl,
  tomlModel,
  setTomlModel,
  buildCodexConfigToml,
  claudeTemplateJson,
  findMatchedPreset,
} from "./providerPresets";

describe("API Route preset configuration", () => {
  it("writes Claude's root endpoint and overrides the template's tier models", () => {
    const preset = PRESETS.claude!.find((p) => p.name === "API Route")!;
    const settings = JSON.parse(claudeTemplateJson(preset.baseUrl, "test-key", preset.env));
    expect(new URL("/v1/messages", settings.env.ANTHROPIC_BASE_URL).href).toBe(
      "https://global.api-route.com/v1/messages",
    );
    expect(settings.env.ANTHROPIC_AUTH_TOKEN).toBe("test-key");
    expect(settings.env.ANTHROPIC_DEFAULT_FABLE_MODEL).toBe("claude-fable-5-1");
    expect(settings.env.ANTHROPIC_DEFAULT_HAIKU_MODEL).toBe("claude-haiku-4-5");
    expect(settings.env.ANTHROPIC_DEFAULT_SONNET_MODEL).toBe("claude-sonnet-5");
    expect(settings.env.ANTHROPIC_DEFAULT_OPUS_MODEL).toBe("claude-opus-5");
    expect(findMatchedPreset(PRESETS.claude!, settings.env.ANTHROPIC_BASE_URL)).toBe(preset);
  });

  it("generates a Codex Responses configuration rather than the chat fallback", () => {
    const preset = PRESETS.codex!.find((p) => p.name === "API Route")!;
    const config = buildCodexConfigToml(preset.name, preset.baseUrl, preset.model, preset.wireApi ?? "chat");
    expect(config).toContain('base_url = "https://global.api-route.com/v1"');
    expect(config).toContain('model = "gpt-6.1-sol"');
    expect(config).toContain('wire_api = "responses"');
    expect(config).toContain("requires_openai_auth = true");
    expect(config).not.toContain("disable_response_storage");
    expect(findMatchedPreset(PRESETS.codex!, preset.baseUrl)).toBe(preset);
  });
});

it("resolves inline provider tables by the selected key regardless of order, and refuses ambiguity", () => {
  for (const entries of [
    'backup = { base_url = "https://backup.example" }, main = { base_url = "https://main.example" }',
    'main = { base_url = "https://main.example" }, backup = { base_url = "https://backup.example" }',
  ]) {
    expect(tomlBaseUrl(`model_provider = "main"\nmodel_providers = { ${entries} }`)).toBe("https://main.example");
    expect(tomlBaseUrl(`model_providers = { ${entries} }`)).toBe("");
    expect(tomlBaseUrl(`model_provider = "missing"\nmodel_providers = { ${entries} }`)).toBe("");
  }
});

it("distinguishes absent Codex endpoints, invalid selections and syntax errors", () => {
  expect(codexEndpoint("model = 'test-placeholder'").kind).toBe("absent");
  expect(codexEndpoint("[test-placeholder").kind).toBe("invalid-toml");
  for (const text of [
    "model_provider = ''",
    "model_provider = '   '",
    "model_provider = 1",
    "model_providers = []",
    "model_providers = {}",
    "model_providers.endpoint-a.name = 'endpoint-a'",
    "model_providers.endpoint-a.base_url = 1",
    "model_providers.endpoint-a.base_url = '  '",
    "model_provider = 'openai'\nmodel_providers.openai.base_url = ''",
  ]) {
    expect(codexEndpoint(text)).toEqual({ kind: "selection-required", baseUrl: "" });
  }
  expect(tomlBaseUrl("model_provider = 'openai'")).toBe(OFFICIAL_CODEX_BASE_URL);
  const endpoint = "http://127.0.0.1:4100/v1";
  expect(tomlBaseUrl("model_providers.endpoint-a.base_url = '" + endpoint + "'")).toBe(endpoint);
});

it("updates only the Codex top-level model while preserving valid TOML and its comments", () => {
  const source = [
    "# user defaults",
    "model = 'old-model' # retain this comment",
    "model_provider = \"relay\"",
    "[model_providers.relay]",
    "name = \"Relay\"",
    "base_url = \"https://relay.example/v1\"",
    "",
  ].join("\n");
  const updated = setTomlModel(source, 'relay/next-\"model');

  expect(tomlModel(updated)).toBe('relay/next-\"model');
  expect(updated).toContain('# retain this comment');
  expect(updated).toContain('[model_providers.relay]');
  expect(tomlBaseUrl(updated)).toBe('https://relay.example/v1');
  expect(parse(updated)).toEqual({ ...parse(source), model: 'relay/next-\"model' });
});

it.each([
  'model = "old"',
  "'model' = 'old'",
  '"model" = """old\ncontinued"""',
  "model = '''old\ncontinued'''",
])("replaces the complete root TOML value: %s", (assignment) => {
  const source = `# header\r\n${assignment} # keep\r\nmodel_provider = "relay"\r\n[profiles.review]\r\nmodel = "nested"\r\n`;
  const model = 'next"\\model\nline';
  const updated = setTomlModel(source, model);
  expect(parse(updated)).toEqual({ ...parse(source), model });
  expect(updated).toBe(source.replace(assignment, assignment.slice(0, assignment.indexOf("=") + 1) + " " + JSON.stringify(model)));
  expect(tomlModel(updated)).toBe(model);
});

it("ignores fake assignments and tables inside strings, arrays, dotted and nested fields", () => {
  const source = [
    'notes = """', '[not_a_table]', 'model = "fake"', '"""',
    'items = [', '  "# model", # keep array comment', '  "[table]",', ']',
    'profiles.work.model = "nested"', 'model = "old" # real model',
    '[model_providers.relay]', 'model = "provider-model"',
  ].join("\n");
  const updated = setTomlModel(source, "new");
  expect(parse(updated)).toEqual({ ...parse(source), model: "new" });
  expect(updated).toBe(source.replace('model = "old"', 'model = "new"'));
});

it("inserts a missing root model before tables and preserves CRLF", () => {
  const source = '# comment\r\n[profiles.default]\r\nmodel = "nested"\r\n';
  const updated = setTomlModel(source, "root");
  expect(parse(updated)).toEqual({ ...parse(source), model: "root" });
  expect(updated).toBe('model = "root"\r\n' + source);
});

it("refuses invalid TOML instead of masking duplicate model keys", () => {
  expect(() => setTomlModel('model = "a"\nmodel = "b"', "c")).toThrow();
});
