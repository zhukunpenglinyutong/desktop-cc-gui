import { describe, expect, it } from "vitest";
import {
  familyAliasOfEnvKey, providerEntries, providerFamilyModels, providerModelConnection, stripConventionEnv,
} from "./providers";

it("uses the legacy Codex endpoint only for flat channels", () => {
  const baseUrl = "http://127.0.0.1:4100/v1";
  const override = "http://127.0.0.1:4200/v1";
  const raw = { baseUrl, env: { OPENAI_BASE_URL: override } };
  const providers = {
    flat: { baseUrl },
    legacy: raw,
    broken: { ...raw, settingsConfig: { config: "[test-placeholder" } },
    malformed: { ...raw, settingsConfig: { config: 42 } },
    unresolved: { ...raw, settingsConfig: { config: "model_providers.endpoint-a.base_url = ''" } },
  };
  const entries = providerEntries("codex", { current: null, providers });
  expect(entries.map((entry) => providerModelConnection("codex", entry).baseUrl))
    .toEqual([baseUrl, override, "", "", ""]);
});

describe("familyAliasOfEnvKey", () => {
  it("derives the alias id from the CLI's family env key shape", () => {
    expect(familyAliasOfEnvKey("ANTHROPIC_DEFAULT_OPUS_MODEL")).toBe("opus");
    expect(familyAliasOfEnvKey("ANTHROPIC_DEFAULT_FABLE_MODEL")).toBe("fable");
  });

  it("rejects non-family Anthropic keys", () => {
    // SMALL_FAST is a routing key, not a family remap; ANTHROPIC_MODEL is the
    // flat default. Neither names an alias row in the picker.
    expect(familyAliasOfEnvKey("ANTHROPIC_SMALL_FAST_MODEL")).toBeNull();
    expect(familyAliasOfEnvKey("ANTHROPIC_MODEL")).toBeNull();
    expect(familyAliasOfEnvKey("ANTHROPIC_DEFAULT_")).toBeNull();
  });
});

describe("providerFamilyModels", () => {
  const channel = (env: Record<string, string>) => ({
    name: "relay",
    settingsConfig: { env },
  });

  it("picks up a family the frontend never heard of", () => {
    // The mapping is derived from the key pattern, not a mirrored table: a
    // new ANTHROPIC_DEFAULT_<FAMILY>_MODEL ships with the CLI/backend and
    // works here without an edit.
    expect(
      providerFamilyModels("claude", channel({ ANTHROPIC_DEFAULT_NINE_MODEL: "m-9" })),
    ).toEqual({ nine: "m-9" });
  });

  it("reads both the flat env and settingsConfig.env, nested winning", () => {
    expect(
      providerFamilyModels("claude", {
        name: "relay",
        env: { ANTHROPIC_DEFAULT_OPUS_MODEL: "flat-opus" },
        settingsConfig: { env: { ANTHROPIC_DEFAULT_OPUS_MODEL: "nested-opus" } },
      }),
    ).toEqual({ opus: "nested-opus" });
  });

  it("ignores blank values and non-claude engines", () => {
    expect(
      providerFamilyModels("claude", channel({ ANTHROPIC_DEFAULT_OPUS_MODEL: "  " })),
    ).toEqual({});
    expect(
      providerFamilyModels("codex", channel({ ANTHROPIC_DEFAULT_OPUS_MODEL: "x" })),
    ).toEqual({});
  });
});

describe("stripConventionEnv", () => {
  it("keeps CODEBUDDY_INTERNET_ENVIRONMENT when editing an env-configured channel", () => {
    // A hand-edited channel (or a future cc-switch import) carries this key;
    // the channel form has no 网络环境 field, so stripping it would lose the
    // enterprise environment on any edit (the backend cannot derive it for
    // custom domains, and the wrong environment 401s per official docs).
    const stripped = stripConventionEnv("codebuddy", {
      env: { CODEBUDDY_INTERNET_ENVIRONMENT: "cloudhosted" },
      settingsConfig: {
        env: {
          CODEBUDDY_BASE_URL: "https://company.copilot.qq.com",
          CODEBUDDY_API_KEY: "sk-x",
          CODEBUDDY_INTERNET_ENVIRONMENT: "cloudhosted",
        },
      },
    });
    expect(stripped.env).toEqual({ CODEBUDDY_INTERNET_ENVIRONMENT: "cloudhosted" });
    expect(stripped.settingsConfig).toEqual({
      env: { CODEBUDDY_INTERNET_ENVIRONMENT: "cloudhosted" },
    });
  });
});
