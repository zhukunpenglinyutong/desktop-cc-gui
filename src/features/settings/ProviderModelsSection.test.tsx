import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { ipc, type CliConfig } from "@/lib/ipc";
import { CliProviderDialog } from "./CliConfigDialogs";
import type { ProviderFormValue } from "./ProviderDialog";
import { ProviderModelsSection } from "./ProviderFormSections";
import { useCliConfig } from "./useCliConfig";
import { useProviderForm } from "./useProviderForm";
import { parse } from "smol-toml";
import type { EngineId } from "./providers";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

vi.mock("@/lib/ipc", () => ({
  ipc: {
    fetchProviderModels: vi.fn(),
    getCliConfig: vi.fn(),
    checkCcSwitch: vi.fn(async () => ({ installed: false })),
    upsertProvider: vi.fn(async () => {}),
  },
}));

const initial: ProviderFormValue = {
  name: "Relay",
  remark: "",
  baseUrl: "https://relay.example/v1",
  apiKey: "test-key",
  model: "old-default",
  settingsJson: "",
  authJson: "",
  configToml: "",
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

function Harness({ engine, value, onSubmit }: {
  engine: EngineId;
  value: ProviderFormValue;
  onSubmit: (value: ProviderFormValue) => void;
}) {
  const form = useProviderForm({ engine, initial: value, onSubmit });
  return (
    <>
      <ProviderModelsSection form={form} />
      <span data-testid="toml-error">{form.tomlError}</span>
      <pre data-testid="config-toml">{form.value.configToml}</pre>
      <button onClick={() => form.patch({ baseUrl: "https://another.example/v1" })}>
        Change endpoint
      </button>
      <button onClick={form.submit}>Save</button>
    </>
  );
}

it("preserves invalid TOML and surfaces its parser error when assigning a default model", async () => {
  function InvalidTomlProbe() {
    const form = useProviderForm({ engine: "codex", initial: { ...initial, configToml: 'model = "a"\nmodel = "b"' }, onSubmit: () => {} });
    return <>
      <button onClick={() => form.setDefaultModel("new-model")}>Assign model</button>
      <button onClick={() => form.patch({ configToml: 'model = "fixed"' })}>Fix TOML</button>
      <span data-testid="toml-error">{form.tomlError}</span>
      <pre>{form.value.configToml}</pre>
    </>;
  }
  await act(async () => root.render(<InvalidTomlProbe />));
  await clickButton("Assign model");
  expect(container.querySelector("pre")?.textContent).toBe('model = "a"\nmodel = "b"');
  expect(container.querySelector("[data-testid='toml-error']")?.textContent).not.toBe("");
  await clickButton("Fix TOML");
  expect(container.querySelector("[data-testid='toml-error']")?.textContent).toBe("");
});

it("rejects duplicate Codex model keys on direct save without changing the TOML", async () => {
  const configToml = 'model = "old"\nmodel = "dup"';
  const onSubmit = vi.fn();
  await act(async () => root.render(
    <Harness engine="codex" value={{ ...initial, configToml }} onSubmit={onSubmit} />,
  ));

  await clickButton("Save");

  expect(onSubmit).not.toHaveBeenCalled();
  expect(container.querySelector("[data-testid='config-toml']")?.textContent).toBe(configToml);
  expect(container.querySelector("[data-testid='toml-error']")?.textContent).not.toBe("");
});

async function clickButton(label: string) {
  const button = [...document.querySelectorAll("button")].find(
    (item) => item.textContent?.trim() === label || item.getAttribute("aria-label") === label,
  );
  expect(button, label).toBeDefined();
  await act(async () => button!.click());
}

function choices() {
  return [...document.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
}

describe("provider channel model whitelist", () => {

  it("offers only chat models as whitelist entries and defaults", async () => {
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: ["tts-1", "rerank-v3", "whisper-1", "dall-e-3", "text-embedding-3-small", "gpt-4-vision-preview"],
      endpoint: initial.baseUrl,
    });
    const onSubmit = vi.fn();
    await act(async () => root.render(<Harness engine="grok" value={initial} onSubmit={onSubmit} />));
    await clickButton(i18n.t("settings.cliFetchModels"));
    expect(choices()).toHaveLength(1);
    expect(container.textContent).toContain("gpt-4-vision-preview");
    await clickButton(i18n.t("settings.cliChannelModelSetDefault"));
    await clickButton("Save");
    expect(onSubmit).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({
      model: "gpt-4-vision-preview",
      models: ["gpt-4-vision-preview"],
    }));
  });
  it("filters candidates, selects all matches, toggles one row, and clears the saved whitelist", async () => {
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: ["relay-a", "relay-b", "omitted", "relay-a"],
      endpoint: initial.baseUrl,
    });
    const onSubmit = vi.fn();
    await act(async () => root.render(<Harness engine="grok" value={initial} onSubmit={onSubmit} />));
    await clickButton(i18n.t("settings.cliFetchModels"));
    expect(choices().map((input) => input.checked)).toEqual([false, false, false]);

    const search = container.querySelector<HTMLInputElement>('section input:not([type="checkbox"])')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search, "ReLaY");
      search.dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(choices()).toHaveLength(2);
    await clickButton(i18n.t("settings.cliChannelModelsSelectMatches"));
    const first = choices()[0];
    await act(async () => first.click());
    expect(choices().map((input) => input.checked)).toEqual([false, true]);
    expect(container.querySelector('[role="status"]')?.textContent)
      .toBe(i18n.t("settings.cliChannelModelsSelected", { count: 1 }));
    await clickButton("Save");
    expect(onSubmit).toHaveBeenLastCalledWith(expect.objectContaining({ models: ["relay-b"] }));
    await clickButton(i18n.t("settings.cliChannelModelsClear"));
    await clickButton("Save");
    expect(onSubmit).toHaveBeenLastCalledWith(expect.objectContaining({ models: [] }));
  });

  it.each(["claude", "codex", "grok"] as const)(
    "assigns a fetched default for %s and only saves the selected models",
    async (engine) => {
      const model = "relay/model-next";
      vi.mocked(ipc.fetchProviderModels).mockResolvedValue({ models: [model, "omitted"], endpoint: initial.baseUrl });
      const onSubmit = vi.fn<(value: ProviderFormValue) => void>();
      const configToml = `model = 'old-default' # retain me
model_provider = "relay"
[model_providers.other]
base_url = "https://unused.example/v1"
[model_providers.relay]
base_url = "${initial.baseUrl}"
name = "relay"
`;
      await act(async () => root.render(
        <Harness engine={engine} value={{ ...initial, configToml }} onSubmit={onSubmit} />,
      ));
      await clickButton(i18n.t("settings.cliFetchModels"));
      expect(ipc.fetchProviderModels).toHaveBeenCalledWith(initial.baseUrl, "test-key");
      await clickButton(i18n.t("settings.cliChannelModelSetDefaultFor", { model }));
      await clickButton("Save");
      const saved = onSubmit.mock.lastCall![0];
      expect(saved.models).toEqual([model]);
      if (engine === "claude") expect(JSON.parse(saved.settingsJson).env.ANTHROPIC_MODEL).toBe(model);
      else expect(saved.model).toBe(model);
      if (engine === "codex") {
        expect(saved.configToml).toBe(configToml.replace("'old-default'", `"${model}"`));
        expect(parse(saved.configToml)).toEqual({ ...parse(configToml), model });
      }
    },
  );

  it("keeps a legacy form unset and ignores fetch results for the previous endpoint", async () => {
    const result = Promise.withResolvers<{ models: string[]; endpoint: string }>();
    vi.mocked(ipc.fetchProviderModels).mockReturnValueOnce(result.promise);
    const save = vi.fn();
    await act(async () => root.render(<Harness engine="grok" value={initial} onSubmit={save} />));
    await clickButton(i18n.t("settings.cliFetchModels"));
    await clickButton("Change endpoint");
    await act(async () => result.resolve({ models: ["old-endpoint-model"], endpoint: initial.baseUrl }));
    expect(choices()).toHaveLength(0);
    await clickButton("Save");
    expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ models: undefined }));
  });

  it("reopens persisted choices and sends only the remaining checked IDs through upsertProvider", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      grok: {
        current: "relay",
        providers: {
          relay: {
            name: initial.name,
            baseUrl: initial.baseUrl,
            apiKey: initial.apiKey,
            models: ["saved-a", "saved-b"],
            source: "import",
          },
        },
      },
    } as unknown as CliConfig);

    function EditChannel() {
      const cli = useCliConfig("grok");
      return (
        <>
          <button onClick={() => cli.setDialog({ entry: cli.entries[0] })}>Edit relay</button>
          <CliProviderDialog cli={cli} />
        </>
      );
    }
    await act(async () => root.render(<EditChannel />));
    await clickButton("Edit relay");
    expect(choices().map((input) => input.checked)).toEqual([true, true]);
    await act(async () => choices()[0].click());
    expect(choices().map((input) => input.checked)).toEqual([false, true]);
    await clickButton(i18n.t("common.confirm"));
    expect(ipc.upsertProvider).toHaveBeenCalledWith(
      "grok", "relay", expect.objectContaining({ models: ["saved-b"], source: "import" }),
    );
  });
});
