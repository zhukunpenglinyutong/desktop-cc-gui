import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliConfig, EngineCatalog, EngineInfo, ProviderSection } from "@/lib/ipc";
import { ipc } from "@/lib/ipc";
import "@/lib/i18n";
import i18n from "@/lib/i18n";
import { notifyCliConfigChanged } from "@/features/settings/providers";
import { useEngineModels, type EngineModelsState } from "./use-engine-models";

vi.mock("@/lib/ipc", () => ({
  ipc: {
    getCliConfig: vi.fn(async () => ({})),
    getAppSettings: vi.fn(async () => ({})),
    listEngineModels: vi.fn(async () => ({ models: [], authoritative: false })),
    fetchProviderModels: vi.fn(async () => ({ models: [], endpoint: "" })),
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

// \u6a21\u5757\u7ea7\uff0c\u4ee5\u4fbf\u6240\u6709 describe \u5757\u5171\u7528\uff08\u539f\u6765\u53ea\u5728\u7b2c\u4e00\u4e2a describe \u91cc\uff09\u3002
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
  vi.mocked(ipc.fetchProviderModels).mockReset();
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

  it("自定义渠道探测自己的完整模型列表，不再只显示配置的单个模型", async () => {
    // 报告的问题：CLI 管理里配置了多渠道，但每个渠道在对话里只能选到一个模型
    // （渠道自己 settingsConfig.model 里存的那一个）——渠道的中继端点明明能
    // 列出一整份模型清单，却从未被探测过。
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: null,
        providers: {
          relay1: {
            name: "relay-one",
            baseUrl: "https://relay-one.example/api",
            apiKey: "key-1",
            model: "saved-default",
          },
        },
      }),
    );
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: ["relay-model-a", "relay-model-b", "relay-model-c"],
      endpoint: "https://relay-one.example/api/v1/models",
    });

    await show([engineInfo("claude", true)], undefined, { claude: "relay1" });
    expect(ipc.fetchProviderModels).toHaveBeenCalledWith(
      "https://relay-one.example/api",
      "key-1",
    );
    const ids = latest.modelsByEngine.claude?.map((m) => m.id) ?? [];
    expect(ids).toEqual(
      expect.arrayContaining(["saved-default", "relay-model-a", "relay-model-b", "relay-model-c"]),
    );
  });

  it("切换渠道后只展示该渠道自己探测到的模型，不残留上一个渠道的列表", async () => {
    // 报告的问题：主页新对话里选中了渠道 B，模型列表却还是渠道 A 的——
    // 探测结果此前只按引擎缓存，从不区分渠道。
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: null,
        providers: {
          relayA: { name: "A", baseUrl: "https://a.example", apiKey: "ka" },
          relayB: { name: "B", baseUrl: "https://b.example", apiKey: "kb" },
        },
      }),
    );
    vi.mocked(ipc.fetchProviderModels).mockImplementation(async (baseUrl: string) => ({
      models: baseUrl === "https://a.example" ? ["a-model-1"] : ["b-model-1", "b-model-2"],
      endpoint: baseUrl,
    }));

    await show([engineInfo("claude", true)], undefined, { claude: "relayA" });
    expect(latest.modelsByEngine.claude?.map((m) => m.id)).toEqual(
      expect.arrayContaining(["a-model-1"]),
    );
    expect(latest.modelsByEngine.claude?.map((m) => m.id)).not.toEqual(
      expect.arrayContaining(["b-model-1"]),
    );

    await show(null, undefined, { claude: "relayB" });
    const idsForB = latest.modelsByEngine.claude?.map((m) => m.id) ?? [];
    expect(idsForB).toEqual(expect.arrayContaining(["b-model-1", "b-model-2"]));
    expect(idsForB).not.toContain("a-model-1");
  });

  it("渠道探测到的裸模型 id 与目录的 provider/model 复合 id 合并为一行，不再重复（issue 5 回归）", async () => {
    // 维护者反馈：渠道探测返回的是裸 id（如 deepseek-v4-pro），没有经过
    // resolveCompositeId，会跟 DSH catalog 的 provider/model 复合 id 重复
    // 成两行——这正是已有用例在修过的回归问题，这次探测结果又带回来了。
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...cliConfigWith(EMPTY_SECTION),
      dsh: {
        current: "ch1",
        providers: { ch1: { name: "Deepseek", baseUrl: "https://dsh.example", apiKey: "k" } },
      },
    });
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "deepseek-official/deepseek-v4-pro", name: "DeepSeek-V4-Pro", provider: "deepseek-official" }],
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: ["deepseek-v4-pro"],
      endpoint: "https://dsh.example",
    });

    await show([engineInfo("dsh", true)], undefined, { dsh: "ch1" });
    const ids = latest.modelsByEngine.dsh?.map((m) => m.id) ?? [];
    expect(ids.filter((id) => id === "deepseek-official/deepseek-v4-pro")).toHaveLength(1);
    expect(ids).not.toContain("deepseek-v4-pro");
  });
});

describe("useEngineModels pin effect", () => {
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

  it("渠道探测到的模型被选中后，不会被 pin effect 改回渠道配置的单个模型（issue 1 阻塞项回归）", async () => {
    // 维护者复现：claude catalog 是 authoritative 的 [default, opus]，渠道
    // relay1 自己的 model 字段是 saved-default，探测返回 [relay-model-a]；
    // 把 models.claude 设为 relay-model-a 后，之前会立刻收到
    // pinModels({ claude: "saved-default" })，把用户刚选的模型改回去。
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: "relay1",
        providers: {
          relay1: { name: "relay-one", baseUrl: "https://relay-one.example", apiKey: "key-1", model: "saved-default" },
        },
      }),
    );
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "default", name: "Default" }, { id: "opus", name: "Opus" }],
      authoritative: true,
    } as unknown as EngineCatalog);
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: ["relay-model-a"],
      endpoint: "https://relay-one.example",
    });

    const pinModels = vi.fn(async () => {});
    await show([engineInfo("claude", true)], undefined, { claude: "relay1" });
    await render({ models: { claude: "relay-model-a" }, pinModels, providers: { claude: "relay1" } });
    await settle();
    expect(pinModels).not.toHaveBeenCalled();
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

describe("useEngineModels channel probe safety", () => {
  it("停用的引擎即使配置了渠道，也不会被自动联网探测模型（issue 3 回归）", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: "relay1",
        providers: { relay1: { name: "r", baseUrl: "https://x.example", apiKey: "k" } },
      }),
    );
    await show([engineInfo("claude", true, false)], undefined, { claude: "relay1" });
    expect(ipc.fetchProviderModels).not.toHaveBeenCalled();
  });

  it("渠道地址变更（notifyCliConfigChanged）后会重新探测，不再残留旧地址的结果（issue 4 回归）", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: "relay1",
        providers: { relay1: { name: "r", baseUrl: "https://a.example", apiKey: "k" } },
      }),
    );
    vi.mocked(ipc.fetchProviderModels).mockResolvedValueOnce({
      models: ["a-model"],
      endpoint: "https://a.example",
    });
    await show([engineInfo("claude", true)], undefined, { claude: "relay1" });
    expect(latest.modelsByEngine.claude?.map((m) => m.id)).toEqual(
      expect.arrayContaining(["a-model"]),
    );

    // 在渠道编辑弹窗里把地址改成了 b.example。
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: "relay1",
        providers: { relay1: { name: "r", baseUrl: "https://b.example", apiKey: "k" } },
      }),
    );
    vi.mocked(ipc.fetchProviderModels).mockResolvedValueOnce({
      models: ["b-model"],
      endpoint: "https://b.example",
    });
    await act(async () => {
      notifyCliConfigChanged();
      await Promise.resolve();
      await Promise.resolve();
    });
    await settle();
    expect(ipc.fetchProviderModels).toHaveBeenLastCalledWith("https://b.example", "k");
    expect(latest.modelsByEngine.claude?.map((m) => m.id)).toEqual(
      expect.arrayContaining(["b-model"]),
    );
  });

  it("探测失败一次后，配置变更事件会让它重新探测，而不是永久停在失败状态（issue 4 回归）", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: "relay1",
        providers: { relay1: { name: "r", baseUrl: "https://down.example", apiKey: "k" } },
      }),
    );
    vi.mocked(ipc.fetchProviderModels).mockRejectedValueOnce(new Error("down"));
    await show([engineInfo("claude", true)], undefined, { claude: "relay1" });
    expect(ipc.fetchProviderModels).toHaveBeenCalledTimes(1);

    // 真实后端每次应答都是新反序列化出来的对象，不会是同一个引用；这里重新
    // mock 一份内容相同但引用不同的新对象，否则 React 的 setState 会因为
    // 引用相等直接跳过重渲染，探测 effect 也就不会重新跑。
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: "relay1",
        providers: { relay1: { name: "r", baseUrl: "https://down.example", apiKey: "k" } },
      }),
    );
    vi.mocked(ipc.fetchProviderModels).mockResolvedValueOnce({
      models: ["now-up"],
      endpoint: "https://down.example",
    });
    await act(async () => {
      notifyCliConfigChanged();
      await Promise.resolve();
    });
    await settle();
    expect(ipc.fetchProviderModels).toHaveBeenCalledTimes(2);
  });
});
