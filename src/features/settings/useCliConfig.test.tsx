import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { CLI_CONFIG_CHANGED_EVENT, type EngineId } from "./providers";
import { useCliConfig, type CliConfigState } from "./useCliConfig";

const ipc = vi.hoisted(() => ({
  getCliConfig: vi.fn(),
  checkCcSwitch: vi.fn(),
  upsertProvider: vi.fn(),
  importCcSwitchFromPath: vi.fn(),
  officialConfigWrite: vi.fn(),
}));
const pickFile = vi.hoisted(() => vi.fn());
vi.mock("@/lib/ipc", () => ({ ipc }));
vi.mock("@/lib/platform", () => ({ pickFile }));
vi.mock("@/lib/id", () => ({ newId: () => "channel" }));

let root: Root;
let cli: CliConfigState;
const notice = vi.fn();
const value = {
  name: "fixture", remark: "", baseUrl: "https://fixture.invalid", apiKey: "", model: "demo",
  configToml: "", authJson: "", settingsJson: '{"env":{"OTHER":"keep"}}',
};

function Probe({ engine }: { engine: EngineId }) {
  cli = useCliConfig(engine);
  return null;
}

async function show(engine: EngineId) {
  await act(async () => root.render(<Probe engine={engine} />));
}

beforeEach(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
  vi.resetAllMocks();
  ipc.getCliConfig.mockResolvedValue({});
  ipc.checkCcSwitch.mockResolvedValue({ installed: false });
  root = createRoot(document.createElement("div"));
  window.addEventListener(CLI_CONFIG_CHANGED_EVENT, notice);
});
afterEach(() => {
  act(() => root.unmount());
  window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, notice);
});

describe("CLI configuration writes", () => {
  it("preserves a failed provider draft and commits one retry", async () => {
    await show("claude");
    act(() => cli.setDialog({}));
    ipc.upsertProvider.mockRejectedValueOnce(new Error("write-failed"));
    await act(async () => { cli.saveProvider(value); });
    expect(cli.dialog).not.toBeNull();
    expect(cli.error).toContain("write-failed");
    expect(notice).not.toHaveBeenCalled();
    await act(async () => {
      cli.saveProvider(value);
      cli.saveProvider(value);
    });
    expect(cli.dialog).toBeNull();
    expect(ipc.upsertProvider).toHaveBeenCalledTimes(2);
    expect(ipc.upsertProvider).toHaveBeenLastCalledWith("claude", "channel", {
      name: "fixture", baseUrl: value.baseUrl, settingsConfig: { env: { OTHER: "keep" } },
    });
    expect(notice).toHaveBeenCalledTimes(1);
  });

  it("keeps an old provider failure out of a newly opened dialog", async () => {
    await show("claude");
    const pending = Promise.withResolvers<void>();
    ipc.upsertProvider.mockReturnValueOnce(pending.promise);
    act(() => cli.setDialog({}));
    act(() => { cli.saveProvider(value); });
    act(() => cli.setDialog(null));
    act(() => cli.setDialog({}));
    const reopened = cli.dialog;
    await act(async () => { pending.reject(new Error("previous write denied")); });
    expect(cli.dialog).toBe(reopened);
    expect(cli.error).toBeNull();
    expect(cli.busy).toBe(false);
    expect(notice).not.toHaveBeenCalled();
  });

  it("never closes a newly opened editor when an earlier write succeeds late", async () => {
    await show("codex");
    act(() => cli.setOfficialEditing(true));
    const pending = Promise.withResolvers<void>();
    ipc.officialConfigWrite.mockReturnValueOnce(pending.promise);
    act(() => { void cli.saveOfficialConfig([{ path: "fixture.toml", content: "", version: "v1" }], ["fixture.toml"]); });
    act(() => cli.setOfficialEditing(false));
    act(() => cli.setOfficialEditing(true));
    await act(async () => { pending.resolve(); });
    expect(cli.officialEditing).toBe(true);
    expect(notice).toHaveBeenCalledTimes(1);
  });

  it("keeps the official editor and suppresses notification on rejection", async () => {
    await show("claude");
    act(() => cli.setOfficialEditing(true));
    ipc.officialConfigWrite.mockRejectedValueOnce(new Error("denied"));
    await act(async () => {
      expect(await cli.saveOfficialConfig([], [])).toContain("denied");
    });
    expect(cli.officialEditing).toBe(true);
    expect(notice).not.toHaveBeenCalled();
  });

  it("does not import a cancelled file or a delayed selection for a departed engine", async () => {
    await show("codex");
    pickFile.mockResolvedValueOnce(null);
    await act(async () => { await cli.importCcSwitchFile(); });
    const pending = Promise.withResolvers<string>();
    pickFile.mockReturnValueOnce(pending.promise);
    act(() => { void cli.importCcSwitchFile(); });
    await show("claude");
    await act(async () => { pending.resolve("fixture.json"); });
    expect(ipc.importCcSwitchFromPath).not.toHaveBeenCalled();
    expect(notice).not.toHaveBeenCalled();
  });

  it("persists agy wireProtocol and cleaned models while stripping legacy gateway env", async () => {
    await show("agy");
    act(() =>
      cli.setDialog({
        entry: {
          id: "gw-1",
          name: "Old",
          remark: "",
          baseUrl: "https://old.example",
          apiKey: "sk-old",
          model: "",
          wireProtocol: "genai",
          raw: {
            env: {
              AGY_LLM_GATEWAY_URL: "https://old.example",
              AGY_LLM_GATEWAY_WIRE_PROTOCOL: "genai",
              CUSTOM_KEEP: "1",
            },
          },
        },
      }),
    );
    await act(async () => {
      cli.saveProvider({
        ...value,
        name: "My Agy GW",
        baseUrl: "https://new.example",
        apiKey: "sk-new",
        model: "deepseek-r1",
        wireProtocol: "openai",
        models: [" deepseek-r1 ", "claude-sonnet-4-6", "deepseek-r1", ""],
      });
    });
    expect(ipc.upsertProvider).toHaveBeenCalledWith("agy", "gw-1", {
      name: "My Agy GW",
      baseUrl: "https://new.example",
      apiKey: "sk-new",
      model: "deepseek-r1",
      wireProtocol: "openai",
      models: ["deepseek-r1", "claude-sonnet-4-6"],
      env: { CUSTOM_KEEP: "1" },
    });
  });

  it("clears removed optional fields when editing an existing agy channel", async () => {
    await show("agy");
    act(() =>
      cli.setDialog({
        entry: {
          id: "gw-1",
          name: "Old",
          remark: "old-remark",
          baseUrl: "https://old.example",
          apiKey: "sk-old",
          model: "stale-model",
          wireProtocol: "openai",
          models: ["stale-model"],
          raw: {
            name: "Old",
            remark: "old-remark",
            baseUrl: "https://old.example",
            apiKey: "sk-old",
            model: "stale-model",
            wireProtocol: "openai",
            models: ["stale-model"],
          },
        },
      }),
    );
    await act(async () => {
      cli.saveProvider({
        ...value,
        name: "Renamed",
        remark: "   ",
        baseUrl: "https://local.example",
        apiKey: "",
        model: "",
        wireProtocol: "genai",
        models: [],
      });
    });
    expect(ipc.upsertProvider).toHaveBeenCalledWith("agy", "gw-1", {
      name: "Renamed",
      baseUrl: "https://local.example",
      wireProtocol: "genai",
    });
  });
});
