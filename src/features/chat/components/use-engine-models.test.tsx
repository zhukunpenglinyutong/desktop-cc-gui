import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  AppSettings,
  CliConfig,
  EngineCatalog,
  EngineInfo,
  ProviderSection,
} from "@/lib/ipc";
import { ipc } from "@/lib/ipc";
import "@/lib/i18n";
import i18n from "@/lib/i18n";
import { useEngineModels, type EngineModelsState } from "./use-engine-models";
import { CLI_CONFIG_CHANGED_EVENT } from "@/features/settings/providers";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    getCliConfig: vi.fn(async () => ({})),
    getAppSettings: vi.fn(async () => ({})),
    listEngineModels: vi.fn(async () => ({ models: [], authoritative: false })),
  },
}));

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const ENGINE = { id: "omp", enabled: true, available: true } as EngineInfo;
// 模块级稳定引用:与应用内 zustand 提供的 engines 同形。探针记录存在 ref
// 里,数组身份抖动不再引发重复探测(见 use-engine-models 的探针 effect)。
const ENGINES = [ENGINE];
const WS_REMOTE = "//wsl$/Ubuntu/home/u/proj";

let container: HTMLDivElement;
let root: Root;
// 当前 render 的 engines(默认稳定引用;探针类用例按需替换)。
let engines: EngineInfo[] = ENGINES;
let latest: EngineModelsState;

const engineInfo = (id: string, available: boolean, enabled = true): EngineInfo => ({
  id,
  available,
  enabled,
  supportsImages: false,
  permissions: [],
});

const noopPin = async () => {};

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  engines = ENGINES;
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.mocked(ipc.listEngineModels).mockReset();
});

function Harness({
  models,
  pinModels,
  workspacePath,
  providers = {},
}: {
  models: Record<string, string>;
  pinModels: (updates: Record<string, string>, persist?: boolean) => Promise<void>;
  workspacePath?: string;
  /** Session-resolved channel per engine (what the picker refreshes on). */
  providers?: Record<string, string>;
}) {
  latest = useEngineModels(engines, models, pinModels, providers, workspacePath);
  return null;
}

async function render(props: Parameters<typeof Harness>[0]) {
  await act(async () => {
    root.render(<Harness {...props} />);
    // 探针 promise 落地 + catalog 入 store 后的二次 effect 都跑完。
    await Promise.resolve();
    await Promise.resolve();
  });
}

/** 让队列中的 promise 回调与随后的 re-render 全部落定:失控的探针循环
 *  会在这么长的窗口里打出成百上千次调用。 */
const settle = () =>
  act(async () => {
    const { promise, resolve } = Promise.withResolvers<void>();
    setTimeout(resolve, 80);
    await promise;
  });

/** 探针类用例的渲染入口:可换 engines,渲染后等窗口落定。 */
async function show(
  next: EngineInfo[] | null,
  workspacePath?: string,
  providers?: Record<string, string>,
) {
  if (next) engines = next;
  await render({ models: {}, pinModels: noopPin, workspacePath, providers });
  await settle();
}

describe("useEngineModels channel models", () => {
  const EMPTY_SECTION: ProviderSection = { providers: {}, current: null };
  const cliConfigWith = (claude: ProviderSection): CliConfig => ({
    claude,
    kimi: EMPTY_SECTION,
    grok: EMPTY_SECTION,
    codex: EMPTY_SECTION,
    pi: EMPTY_SECTION,
    omp: EMPTY_SECTION,
    dsh: EMPTY_SECTION,
    agy: EMPTY_SECTION,
    opencode: EMPTY_SECTION,
    qoder: EMPTY_SECTION,
    "qoder-cn": EMPTY_SECTION,
    minimax: EMPTY_SECTION,
    codebuddy: EMPTY_SECTION,
  });

  it("切换渠道后别名行改指该渠道映射的模型", async () => {
    // 报告的问题:选中渠道 ss2a 后模型列表仍是官方 settings.json 解析出的行
    // （后端 catalog 只认 CLI 自己的配置）。渠道自己的 ANTHROPIC_DEFAULT_*_MODEL
    // 才是这次选择真正会跑的 id，切渠道必须让别名行跟着换。
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: "c1",
        providers: {
          c1: {
            name: "one",
            settingsConfig: { env: { ANTHROPIC_DEFAULT_OPUS_MODEL: "one-opus" } },
          },
          c2: {
            name: "two",
            settingsConfig: { env: { ANTHROPIC_DEFAULT_OPUS_MODEL: "two-opus" } },
          },
        },
      }),
    );
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: "default", name: "Default", description: "Use the default model" },
        { id: "opus", name: "official-opus", description: "Custom Opus model" },
      ],
      authoritative: true,
    } as unknown as EngineCatalog);

    await show([engineInfo("claude", true)], undefined, { claude: "c1" });
    const opusLabel = () =>
      latest.modelsByEngine.claude?.find((model) => model.id === "opus")?.label;
    expect(opusLabel()).toBe("one-opus");
    // The remapped row carries the CLI menu's own subtitle, translated.
    expect(
      latest.modelsByEngine.claude?.find((model) => model.id === "opus")?.description,
    ).toBe(i18n.t("chat.customFamilyModel", { family: "Opus" }));

    await show(null, undefined, { claude: "c2" });
    expect(opusLabel()).toBe("two-opus");
  });

  it("CodeBuddy 动态返回真实模型且渠道配置模型置顶", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...cliConfigWith(EMPTY_SECTION),
      codebuddy: {
        current: "cb1",
        providers: {
          cb1: {
            name: "guomo",
            model: "glm-5.3",
          },
        },
      },
    });
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: "custom:kimi-k3", name: "Kimi K3" },
        { id: "hy4-preview", name: "Hunyuan 4 Preview" },
        { id: "deepseek-v4-pro", name: "DeepSeek V4 Pro" },
      ],
      authoritative: true,
    } as unknown as EngineCatalog);

    await show([engineInfo("codebuddy", true)], undefined, { codebuddy: "cb1" });
    const ids = latest.modelsByEngine.codebuddy?.map((m) => m.id);
    expect(ids).toEqual(["glm-5.3", "custom:kimi-k3", "hy4-preview", "deepseek-v4-pro"]);
  });

  it("DSH 渠道裸模型 id 与目录的 provider/model 复合 id 合并为一行", async () => {
    // 报告的问题:DSH 选择器里 deepseek-v4-pro(渠道配置的裸 id)与
    // DeepSeek-V4-Pro(catalog 的 deepseek-official/deepseek-v4-pro)重复出现。
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...cliConfigWith(EMPTY_SECTION),
      dsh: {
        current: "ch1",
        providers: { ch1: { name: "Deepseek", model: "deepseek-v4-pro" } },
      },
    });
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        {
          id: "deepseek-official/deepseek-v4-pro",
          name: "DeepSeek-V4-Pro",
          description: "Stronger agentic coding",
          provider: "deepseek-official",
        },
        {
          id: "deepseek-official/deepseek-flash",
          name: "DeepSeek-V41-Flash",
          provider: "deepseek-official",
        },
      ],
      authoritative: true,
    } as unknown as EngineCatalog);

    await show([engineInfo("dsh", true)]);
    const rows = latest.modelsByEngine.dsh ?? [];
    expect(rows).toHaveLength(2);
    expect(rows[0]?.id).toBe("deepseek-official/deepseek-v4-pro");
    expect(rows[0]?.label).toBe("DeepSeek-V4-Pro");
    expect(rows[0]?.description).toBe("Stronger agentic coding");
  });

  it("旧式渠道模型优先匹配自有行，缺显示名时回退完整 slug", async () => {
    const SEP = "\u001f";
    const config = cliConfigWith(EMPTY_SECTION);
    config.codex = {
      current: "chan-a",
      providers: {
        "chan-a": { name: "A", model: "flash" },
      },
    };
    vi.mocked(ipc.getCliConfig).mockResolvedValue(config);
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: "flash", name: "Official Flash", provider: "codex" },
        { id: `chan-a${SEP}flash`, name: "Channel Flash", provider: "A" },
        { id: `chan-a${SEP}org/model-a`, name: null, provider: "A" },
      ],
      sources: {
        [`chan-a${SEP}flash`]: "chan-a",
        [`chan-a${SEP}org/model-a`]: "chan-a",
      },
      authoritative: true,
    } as unknown as EngineCatalog);

    await show([engineInfo("codex", true)], undefined, { codex: "chan-a" });

    expect(latest.modelsByEngine.codex?.[0]?.id).toBe(`chan-a${SEP}flash`);
    const unnamed = latest.modelsByEngine.codex?.find(
      (row) => row.id === `chan-a${SEP}org/model-a`,
    );
    expect(unnamed?.label).toBe("org/model-a");
    expect(unnamed?.label).not.toContain(SEP);
  });
});

describe("useEngineModels pin effect", () => {
  const SEP = "\u001f";

  const codexConfig = (
    current: string | null,
    providers: Record<string, unknown>,
  ) =>
    ({
      codex: { current, providers },
    }) as unknown as CliConfig;

  it("按稳定渠道 id 保留官方/中转同名模型，并使用实时渠道名与去重后缀", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: "openai/gpt-5", name: "official gpt-5", provider: "codex" },
        {
          id: `chan-a${SEP}deepseek-flash`,
          name: "flash",
          provider: "DeepSeek from Lab",
        },
        { id: `chan-b${SEP}common`, name: "common", provider: "Same" },
        { id: `chan-c${SEP}common`, name: "common", provider: "Same" },
      ],
      sources: {
        [`chan-a${SEP}deepseek-flash`]: "chan-a",
        [`chan-b${SEP}common`]: "chan-b",
        [`chan-c${SEP}common`]: "chan-c",
      },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("chan-a", {
        "chan-a": { name: "DeepSeek from Lab" },
        "chan-b": { name: "Same" },
        "chan-c": { name: "Same" },
      }),
    );

    await show([engineInfo("codex", true)], undefined, { codex: "chan-a" });
    const rows = latest.modelsByEngine.codex ?? [];
    const official = rows.find((row) => row.id === "openai/gpt-5");
    expect(official?.channel).toBe("__local_settings_json__");
    expect(official?.provider).toBe("codex");
    const relay = rows.find(
      (row) => row.id === `chan-a${SEP}deepseek-flash`,
    );
    expect(relay?.channel).toBe("chan-a");
    expect(relay?.provider).toBe("DeepSeek from Lab");
    // Same display name: the stable id suffix keeps them distinguishable.
    expect(
      rows.find((row) => row.id === `chan-b${SEP}common`)?.provider,
    ).toBe("Same (b)");
    expect(
      rows.find((row) => row.id === `chan-c${SEP}common`)?.provider,
    ).toBe("Same (c)");

    // Rename in settings: the title follows the live config while the group
    // key stays the stable channel id.
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("chan-a", {
        "chan-a": { name: "New Label" },
        "chan-b": { name: "Same" },
        "chan-c": { name: "Same" },
      }),
    );
    await act(async () => {
      window.dispatchEvent(new Event(CLI_CONFIG_CHANGED_EVENT));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(
      latest.modelsByEngine.codex?.find((row) => row.channel === "chan-a")
        ?.provider,
    ).toBe("New Label");
  });

  it("迁移已保存的 <渠道>/<模型> 选择，而不是把它重置成目录首项", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: "native", name: "Native", provider: "codex" },
        {
          id: `chan-a${SEP}flash`,
          name: "flash",
          provider: "Relay",
        },
      ],
      sources: { [`chan-a${SEP}flash`]: "chan-a" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("chan-a", { "chan-a": { name: "Relay" } }),
    );
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: { codex: "chan-a/flash" }, pinModels: pin });
    await settle();
    expect(pin).toHaveBeenCalledWith({ codex: `chan-a${SEP}flash` });
  });

  it("官方配置未显式指定模型时，把原生目录首项钉为新会话默认值", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: "native-first", name: "Native First", provider: "codex" },
        {
          id: `backup${SEP}relay-model`,
          name: "Relay Model",
          provider: "Backup",
        },
      ],
      sources: { [`backup${SEP}relay-model`]: "backup" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig(null, { backup: { name: "Backup" } }),
    );
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: {}, pinModels: pin });
    await settle();
    expect(pin).toHaveBeenCalledWith({ codex: "native-first" });
  });

  it("切换默认渠道后，把上一个渠道的已存模型换成新渠道的模型", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `chan-a${SEP}flash-a`, name: "Flash A", provider: "A" },
        { id: `chan-b${SEP}flash-b`, name: "Flash B", provider: "B" },
      ],
      sources: {
        [`chan-a${SEP}flash-a`]: "chan-a",
        [`chan-b${SEP}flash-b`]: "chan-b",
      },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("chan-b", {
        "chan-a": { name: "A", model: "flash-a" },
        "chan-b": { name: "B", model: "flash-b" },
      }),
    );
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: { codex: `chan-a${SEP}flash-a` }, pinModels: pin });
    await settle();
    // A's row is still in the catalogue, but the default channel is B now:
    // keeping A's pick would make the next send fail the backend ownership
    // check (or, worse before that check, reach A).
    expect(pin).toHaveBeenCalledWith({ codex: `chan-b${SEP}flash-b` });
  });

  it("配置尚未加载时不把已存的渠道模型当成官方选择清掉", async () => {
    vi.mocked(ipc.getCliConfig).mockImplementation(
      () => new Promise<CliConfig>(() => {}),
    );
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `chan-a${SEP}flash`, name: "Flash", provider: "A" },
      ],
      sources: { [`chan-a${SEP}flash`]: "chan-a" },
      authoritative: true,
    } as unknown as EngineCatalog);
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: { codex: `chan-a${SEP}flash` }, pinModels: pin });
    await settle();
    expect(pin).not.toHaveBeenCalled();
  });

  it("官方配置没有模型且原生目录不可用时，不把备用中转首项钉成默认", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `backup${SEP}relay-model`, name: "Relay Model", provider: "Backup" },
      ],
      sources: { [`backup${SEP}relay-model`]: "backup" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig(null, { backup: { name: "Backup" } }),
    );
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: {}, pinModels: pin });
    await settle();
    // No native row: leave the model unset so the CLI keeps deciding it.
    expect(pin).not.toHaveBeenCalled();
  });

  it("默认渠道切回官方、原生目录不可用时清掉旧的中转模型选择", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `backup${SEP}relay-model`, name: "Relay Model", provider: "Backup" },
      ],
      sources: { [`backup${SEP}relay-model`]: "backup" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig(null, { backup: { name: "Backup" } }),
    );
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({
      models: { codex: `backup${SEP}relay-model` },
      pinModels: pin,
    });
    await settle();
    expect(pin).toHaveBeenCalledWith({ codex: "" });
  });

  it("手填的带斜杠模型名原样保留，不按旧渠道格式迁移", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `openai${SEP}gpt-5`, name: "GPT-5", provider: "Relay" },
      ],
      sources: { [`openai${SEP}gpt-5`]: "openai" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("openai", { openai: { name: "Relay", model: "gpt-5" } }),
    );
    vi.mocked(ipc.getAppSettings).mockResolvedValue({
      customModels: { codex: ["openai/gpt-5"] },
    } as never);
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: { codex: "openai/gpt-5" }, pinModels: pin });
    await settle();
    expect(pin).not.toHaveBeenCalled();
    expect(
      latest.modelsByEngine.codex?.some((row) => row.id === "openai/gpt-5"),
    ).toBe(true);
  });

  it("自定义模型列表尚未加载时不迁移带斜杠的手填模型", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `openai${SEP}gpt-5`, name: "GPT-5", provider: "Relay" },
      ],
      sources: { [`openai${SEP}gpt-5`]: "openai" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("openai", { openai: { name: "Relay", model: "gpt-5" } }),
    );
    let resolveSettings!: (settings: AppSettings) => void;
    vi.mocked(ipc.getAppSettings).mockImplementationOnce(
      () => new Promise((resolve) => {
        resolveSettings = resolve;
      }),
    );
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: { codex: "openai/gpt-5" }, pinModels: pin });
    await settle();
    expect(pin).not.toHaveBeenCalled();

    await act(async () => {
      resolveSettings({
        customModels: { codex: ["openai/gpt-5"] },
      } as unknown as AppSettings);
      await Promise.resolve();
    });
    await settle();
    expect(pin).not.toHaveBeenCalled();
    expect(
      latest.modelsByEngine.codex?.some((row) => row.id === "openai/gpt-5"),
    ).toBe(true);
  });

  it("同名渠道按稳定 id 的共同前缀之后的部分区分", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `custom_101${SEP}flash`, name: "Flash", provider: "Relay" },
        { id: `custom_202${SEP}flash`, name: "Flash", provider: "Relay" },
      ],
      sources: {
        [`custom_101${SEP}flash`]: "custom_101",
        [`custom_202${SEP}flash`]: "custom_202",
      },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("custom_101", {
        custom_101: { name: "Relay" },
        custom_202: { name: "Relay" },
      }),
    );
    engines = [engineInfo("codex", true)];
    await render({ models: {}, pinModels: noopPin });
    await settle();
    const labels = latest.modelsByEngine.codex?.map((row) => row.provider);
    expect(labels?.[0]).toBe("Relay (101)");
    expect(labels?.[1]).toBe("Relay (202)");
    expect(latest.channelsByEngine.codex?.map((row) => row.label)).toEqual([
      i18n.t("settings.cliOfficial"),
      "Relay (101)",
      "Relay (202)",
    ]);
  });

  it("远端(remote)catalog 只做展示:永不触发 pin,不污染全局 models / persisted 默认", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "remote-m1", name: "Remote M1" }],
      authoritative: true,
      remote: true,
    } as unknown as EngineCatalog);
    const pinModels = vi.fn(async () => {});
    // stored 与远端 catalog 不相交 —— 修复前这里会 volatile pin,进而在
    // 切回本地工作区时被 persisted pin 覆盖用户保存的默认模型。
    await render({ models: { omp: "user-pick" }, pinModels, workspacePath: WS_REMOTE });
    expect(pinModels).not.toHaveBeenCalled();
  });

  it("本地 authoritative catalog 仍重置过期 stored pick(persist 默认值不变)", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "m1", name: "M1" }],
      authoritative: true,
    } as unknown as EngineCatalog);
    const pinModels = vi.fn(async () => {});
    await render({ models: { omp: "stale-id" }, pinModels });
    expect(pinModels).toHaveBeenCalledWith({ omp: "m1" });
  });

  it("自定义模型列表首次失败不迁移手填模型，后续成功也保留原名", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `openai${SEP}gpt-5`, name: "GPT-5", provider: "Relay" },
      ],
      sources: { [`openai${SEP}gpt-5`]: "openai" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("openai", { openai: { name: "Relay", model: "gpt-5" } }),
    );
    vi.mocked(ipc.getAppSettings)
      .mockRejectedValueOnce(new Error("transient read failure"))
      .mockResolvedValue({
        customModels: { codex: ["openai/gpt-5"] },
      } as never);
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: { codex: "openai/gpt-5" }, pinModels: pin });
    await settle();
    expect(pin).not.toHaveBeenCalled();
    expect(
      latest.modelsByEngine.codex?.some((row) => row.id === "openai/gpt-5"),
    ).toBe(true);

    await act(async () => {
      await latest.refresh();
    });
    await settle();
    expect(pin).not.toHaveBeenCalled();
    expect(
      latest.modelsByEngine.codex?.some((row) => row.id === "openai/gpt-5"),
    ).toBe(true);
  });

  it("较晚返回的旧配置不会按旧默认渠道重写新选择", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `chan-a${SEP}flash-a`, name: "Flash A", provider: "A" },
        { id: `chan-b${SEP}fast-b`, name: "Fast B", provider: "B" },
      ],
      sources: {
        [`chan-a${SEP}flash-a`]: "chan-a",
        [`chan-b${SEP}fast-b`]: "chan-b",
      },
      authoritative: true,
    } as unknown as EngineCatalog);
    let resolveOld!: (config: CliConfig) => void;
    let resolveNew!: (config: CliConfig) => void;
    vi.mocked(ipc.getCliConfig)
      .mockImplementationOnce(
        () =>
          new Promise<CliConfig>((resolve) => {
            resolveOld = resolve;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<CliConfig>((resolve) => {
            resolveNew = resolve;
          }),
      );
    vi.mocked(ipc.getAppSettings).mockResolvedValue({ customModels: {} } as never);
    const pin = vi.fn(async () => {});
    engines = [engineInfo("codex", true)];
    await render({ models: { codex: `chan-b${SEP}fast-b` }, pinModels: pin });

    await act(async () => {
      window.dispatchEvent(new Event(CLI_CONFIG_CHANGED_EVENT));
      await Promise.resolve();
      resolveNew(
        codexConfig("chan-b", {
          "chan-a": { name: "A", model: "flash-a" },
          "chan-b": { name: "B", model: "fast-b" },
        }),
      );
      await Promise.resolve();
    });
    await settle();
    expect(pin).not.toHaveBeenCalled();

    await act(async () => {
      resolveOld(
        codexConfig("chan-a", {
          "chan-a": { name: "A", model: "flash-a" },
          "chan-b": { name: "B", model: "fast-b" },
        }),
      );
      await Promise.resolve();
    });
    await settle();
    expect(pin).not.toHaveBeenCalled();
  });

  it("渠道配置变更会强制刷新目录，旧模型不再可选", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `chan-a${SEP}flash`, name: "Flash", provider: "A" },
      ],
      sources: { [`chan-a${SEP}flash`]: "chan-a" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("chan-a", { "chan-a": { name: "A", model: "flash" } }),
    );
    vi.mocked(ipc.getAppSettings).mockResolvedValue({ customModels: {} } as never);
    engines = [engineInfo("codex", true)];
    await render({ models: {}, pinModels: noopPin });
    await settle();
    expect(latest.modelsByEngine.codex?.map((row) => row.id)).toContain(
      `chan-a${SEP}flash`,
    );

    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [
        { id: `chan-a${SEP}sonic`, name: "Sonic", provider: "A" },
      ],
      sources: { [`chan-a${SEP}sonic`]: "chan-a" },
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      codexConfig("chan-a", { "chan-a": { name: "A", model: "sonic" } }),
    );
    await act(async () => {
      window.dispatchEvent(new Event(CLI_CONFIG_CHANGED_EVENT));
      await Promise.resolve();
    });
    await settle();

    expect(
      vi.mocked(ipc.listEngineModels).mock.calls.some((call) => call[2] === true),
    ).toBe(true);
    const ids = latest.modelsByEngine.codex?.map((row) => row.id) ?? [];
    expect(ids).toContain(`chan-a${SEP}sonic`);
    expect(ids).not.toContain(`chan-a${SEP}flash`);
  });
});

describe("useEngineModels probe dispatch", () => {
  it("探针失败只派发一次:不会被 pending 抖动反复重发", async () => {
    vi.mocked(ipc.listEngineModels).mockRejectedValue(new Error("DSH host 未运行"));
    await show([engineInfo("dsh", true)]);
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
    expect(latest.pendingEngines).toEqual({});
  });

  it("另一引擎的 catalog 落地不会连带重试失败引擎", async () => {
    vi.mocked(ipc.listEngineModels).mockImplementation(async (id: string) => {
      if (id === "dsh") throw new Error("DSH host 未运行");
      return { models: [{ id: "pi/m1", provider: "pi" }], authoritative: true };
    });
    await show([engineInfo("dsh", true), engineInfo("pi", true)]);
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
    expect(latest.catalogs.pi?.models[0]?.id).toBe("pi/m1");
    await settle();
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
  });

  it("refresh 重探所有引擎(失败者也算)", async () => {
    vi.mocked(ipc.listEngineModels).mockRejectedValue(new Error("down"));
    await show([engineInfo("dsh", true)]);
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "deepseek/x", provider: "deepseek" }],
      authoritative: true,
    });
    await act(async () => {
      await latest.refresh();
    });
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
    expect(latest.catalogs.dsh?.models[0]?.id).toBe("deepseek/x");
  });

  it("引擎可用性翻转后允许再探一次", async () => {
    vi.mocked(ipc.listEngineModels).mockRejectedValue(new Error("missing CLI"));
    await show([engineInfo("dsh", false)]);
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
    await show([engineInfo("dsh", true)]);
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
  });

  it("停用引擎不探测（其 CLI 不被拉起），重新启用后补探", async () => {
    // 报告的问题:停用 opencode 后每次启动应用仍会跑一次 `opencode models`
    // ——探针按引擎全集派发,没看 enable 开关。停用只该挡住发消息,不该还去
    // 拉一个用户明确关掉的 CLI。
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "opencode/big-pickle", provider: "opencode" }],
      authoritative: true,
    });
    await show([engineInfo("opencode", true, false)]);
    expect(ipc.listEngineModels).not.toHaveBeenCalled();

    // 手动刷新也只覆盖启用的引擎。
    await act(async () => {
      await latest.refresh();
    });
    expect(ipc.listEngineModels).not.toHaveBeenCalled();

    // 重新启用后补探一次,并拿到目录。
    await show([engineInfo("opencode", true)]);
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
    expect(latest.catalogs.opencode?.models[0]?.id).toBe("opencode/big-pickle");
  });

  it("探针记录按工作区隔离", async () => {
    vi.mocked(ipc.listEngineModels).mockRejectedValue(new Error("down"));
    await show([engineInfo("dsh", true)], "/ws-a");
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
    await show(null, "/ws-b");
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
    expect(vi.mocked(ipc.listEngineModels).mock.calls.map((call) => call[1])).toEqual([
      "/ws-a",
      "/ws-b",
    ]);
  });
});

describe("useEngineModels refresh scope", () => {
  it("刷新模型全局生效:本地工作区共用一份目录,刷新后切到别的工作区也是新目录", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "stale-m", provider: "pi" }],
      authoritative: true,
    } as unknown as EngineCatalog);
    // 两个本地工作区各探一次(靠首次应答认定是本地上下文),之后共用同一份目录。
    await show([engineInfo("omp", true)], "/ws-a");
    await show(null, "/ws-b");
    expect(latest.catalogs.omp?.models[0]?.id).toBe("stale-m");

    vi.mocked(ipc.listEngineModels).mockClear();
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "fresh-m", provider: "pi" }],
      authoritative: true,
    } as unknown as EngineCatalog);
    // 在 /ws-b 刷新 —— 修复前这里只更新当前工作区的桶,/ws-a 会一直停在旧目录。
    await act(async () => {
      await latest.refresh();
    });
    expect(latest.catalogs.omp?.models[0]?.id).toBe("fresh-m");

    // 回到另一个本地工作区读到的也是刷新后的目录。
    await show(null, "/ws-a");
    expect(latest.catalogs.omp?.models[0]?.id).toBe("fresh-m");
  });

  it("远端(发行版)目录独立成桶,刷新时两个上下文一并更新", async () => {
    const catalogFor = (ws?: string): EngineCatalog =>
      ws === WS_REMOTE
        ? ({ models: [{ id: "distro-m", provider: "pi" }], authoritative: true, remote: true } as EngineCatalog)
        : ({ models: [{ id: "local-m", provider: "pi" }], authoritative: true } as EngineCatalog);
    vi.mocked(ipc.listEngineModels).mockImplementation(async (_engine, ws) => catalogFor(ws));
    await show([engineInfo("omp", true)], "/ws-local");
    expect(latest.catalogs.omp?.models[0]?.id).toBe("local-m");

    await show(null, WS_REMOTE);
    expect(latest.catalogs.omp?.models[0]?.id).toBe("distro-m");

    // 刷新:本地上下文 + 已缓存的远端上下文都在范围内。
    vi.mocked(ipc.listEngineModels).mockImplementation(async (_engine, ws) =>
      ws === WS_REMOTE
        ? ({ models: [{ id: "distro-new", provider: "pi" }], authoritative: true, remote: true } as EngineCatalog)
        : ({ models: [{ id: "local-new", provider: "pi" }], authoritative: true } as EngineCatalog),
    );
    await act(async () => {
      await latest.refresh();
    });
    expect(latest.catalogs.omp?.models[0]?.id).toBe("distro-new");

    // 回到本地工作区:本地目录同样刷新过,且没有被发行版目录污染。
    await show(null, "/ws-other");
    expect(latest.catalogs.omp?.models[0]?.id).toBe("local-new");
  });
});
