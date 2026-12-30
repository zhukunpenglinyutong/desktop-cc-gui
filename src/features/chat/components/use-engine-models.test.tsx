import { act, StrictMode, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AppSettings, CliConfig, EngineCatalog, EngineInfo, ProviderSection } from "@/lib/ipc";
import { ipc } from "@/lib/ipc";
import "@/lib/i18n";
import { notifyCliConfigChanged, PSEUDO_LOCAL } from "@/features/settings/providers";
import { useDshHost } from "@/features/settings/useDshHost";
import { useEngineModels, type EngineModelsState } from "./use-engine-models";

vi.mock("@/features/settings/useCliVersionStatus", () => ({
  useCliVersionStatus: () => ({ updating: false }),
}));
vi.mock("@/features/settings/useCliUpdateFlow", () => ({ useCliUpdateFlow: () => ({}) }));
vi.mock("@/lib/ipc", () => ({
  ipc: {
    getCliConfig: vi.fn(async () => ({})),
    dshHostStatus: vi.fn(),
    dshHostStart: vi.fn(),
    dshHostStop: vi.fn(),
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
  vi.mocked(ipc.getCliConfig).mockReset();
  vi.mocked(ipc.getAppSettings).mockReset();
  vi.mocked(ipc.listEngineModels).mockReset();
  vi.mocked(ipc.fetchProviderModels).mockReset();
  vi.mocked(ipc.dshHostStatus).mockReset();
});

function Harness({
  models,
  pinModels,
  activeEngine = engines[0]?.id,
  workspacePath,
  providers = {},
  displayedModels,
  defaultProviders,
}: {
  models: Record<string, string>;
  pinModels: (updates: Record<string, string>, persist?: boolean) => Promise<void>;
  activeEngine?: string;
  workspacePath?: string;
  /** Session-resolved channel per engine (what the picker refreshes on). */
  providers?: Record<string, string>;
  displayedModels?: Record<string, string>;
  defaultProviders?: Record<string, string>;
}) {
  latest = useEngineModels(engines, models, pinModels, activeEngine, providers, workspacePath, displayedModels, defaultProviders);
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
  it("首次默认值等待渠道配置", async () => {
    const catalog = {
      models: [{ id: "A/one", provider: "A" }, { id: "B/two", provider: "B" }],
      authoritative: true,
    };
    engines = [engineInfo("dsh", true)];
    const config = Promise.withResolvers<CliConfig>();
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(config.promise);
    vi.mocked(ipc.listEngineModels).mockResolvedValue(catalog);
    const pinModels = vi.fn(noopPin);
    await render({ models: {}, pinModels });
    expect(pinModels).not.toHaveBeenCalled();
    await act(async () => config.resolve({
      ...cliConfigWith(EMPTY_SECTION),
      dsh: { current: "ch", providers: { ch: { name: "DSH", model: "two" } } },
    }));
    expect(pinModels).toHaveBeenCalledExactlyOnceWith({ dsh: "B/two" });
  });

  it("手动刷新首次取得目录时，用本次读取的渠道配置选模", async () => {
    engines = [engineInfo("dsh", true)];
    const config = Promise.withResolvers<CliConfig>();
    vi.mocked(ipc.getCliConfig)
      .mockResolvedValueOnce(cliConfigWith(EMPTY_SECTION))
      .mockReturnValueOnce(config.promise);
    vi.mocked(ipc.listEngineModels)
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce({
        authoritative: true,
        models: [{ id: "A/one", provider: "A" }, { id: "B/org/two", provider: "B" }],
      });
    const pinModels = vi.fn(noopPin);
    await render({ models: {}, pinModels });
    await act(async () => { void latest.refresh(); });
    expect(pinModels).not.toHaveBeenCalled();
    await act(async () => config.resolve({
      ...cliConfigWith(EMPTY_SECTION),
      dsh: { current: "ch", providers: { ch: { name: "DSH", model: "org/two" } } },
    }));
    expect(pinModels).toHaveBeenCalledExactlyOnceWith({ dsh: "B/org/two" });
  });

  it.each([
    ["org/two", ["B/org/two"], "B/org/two"],
    ["org/two", ["B/org/two", "C/org/two"], null],
    ["org/two", ["B/org/two", "org/two"], null],
    ["B/org/two", ["B/org/two"], "B/org/two"],
  ] as const)("渠道模型 %s 按完整名称或唯一选择器匹配 %j", async (model, ids, expected) => {
    engines = [engineInfo("dsh", true)];
    vi.mocked(ipc.getCliConfig).mockResolvedValueOnce({
      ...cliConfigWith(EMPTY_SECTION),
      dsh: { current: "ch", providers: { ch: { name: "DSH", model } } },
    });
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      authoritative: true,
      models: ["A/one", ...ids].map((id) => ({ id, provider: id.split("/")[0] })),
    });
    const pinModels = vi.fn(noopPin);
    await render({ models: {}, pinModels });
    if (expected) expect(pinModels).toHaveBeenCalledExactlyOnceWith({ dsh: expected });
    else expect(pinModels).not.toHaveBeenCalled();
  });

    // 报告的问题:选中渠道 ss2a 后模型列表仍是官方 settings.json 解析出的行
    // （后端 catalog 只认 CLI 自己的配置）。渠道自己的 ANTHROPIC_DEFAULT_*_MODEL
    // 才是这次选择真正会跑的 id，切渠道必须让别名行跟着换。
  it.each([true, false])("切换渠道后别名行改指该渠道映射的模型；只展示本渠道模型，切回官方配置校验选项（权威目录=%s）", async (authoritative) => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue(
      cliConfigWith({
        current: "a",
        providers: {
          a: { name: "Relay A", model: "a-default", models: ["a-checked", "a-default"] },
          b: {
            name: "Relay B",
            baseUrl: "https://b.example",
            settingsConfig: {
              model: "opus",
              env: {
                ANTHROPIC_DEFAULT_OPUS_MODEL: "b-default",
                ANTHROPIC_DEFAULT_HAIKU_MODEL: "b-haiku",
              },
            },
            models: ["b-checked", "b-checked", "b-haiku"],
          },
        },
      }),
    );
    vi.mocked(ipc.getAppSettings).mockResolvedValue({
      customModels: { claude: ["global-custom"] },
    } as unknown as AppSettings);
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "official-model", name: "Official", provider: "anthropic" }, { id: "opus", name: "Official Opus", provider: "anthropic" }],
      authoritative,
    });
    engines = [engineInfo("claude", true)];
    const pinModels = vi.fn(async () => {});
    const models = { claude: "a-checked" };
    const ids = () => latest.modelsByEngine.claude?.map((model) => model.id);
    await render({ models, pinModels });
    expect(ids()).toEqual(["a-default", "a-checked"]);
    expect(latest.selectedChannels.claude).toBe("a");
    expect(latest.modelResets).toEqual({});

    await render({ models, pinModels, providers: { claude: "b" } });
    expect(ids()).toEqual(["b-default", "b-checked", "b-haiku"]);
    expect(latest.selectedModels.claude).toBe("b-default");
    expect(latest.modelResets).toEqual({ claude: "b-default" });

    await render({ models, pinModels, providers: { claude: "b" }, displayedModels: { claude: "b-checked" } });
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();
    expect(ipc.fetchProviderModels).not.toHaveBeenCalled();

    await render({ models, pinModels, providers: { claude: PSEUDO_LOCAL }, displayedModels: { claude: "" } });
    expect(ids()).toEqual(["official-model", "opus", "global-custom"]);
    expect(latest.selectedModels.claude).toBe("official-model");
    expect(latest.modelResets).toEqual({});

    await render({ models, pinModels, providers: { claude: PSEUDO_LOCAL }, displayedModels: { claude: "global-custom" } });
    expect(latest.selectedModels.claude).toBe("global-custom");
    expect(latest.modelResets).toEqual({});

    // The conversation store observes a successful switch before the config
    // reload returns. Pinning must follow the newly selected engine default.
    await render({
      models: { claude: "b-checked" },
      pinModels,
      providers: { claude: "b" },
      defaultProviders: { claude: "b" },
    });
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();
  });


  it("删除最后一个渠道后仍可显式切回官方，原绑定保留到用户选择", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue(cliConfigWith(EMPTY_SECTION));
    engines = [engineInfo("claude", true)];
    const pinModels = vi.fn(async () => {});
    await render({ models: {}, displayedModels: { claude: "saved" }, providers: { claude: "deleted" }, pinModels });
    expect(latest.selectedChannels.claude).toBe("deleted");
    expect(latest.channelsByEngine.claude.map((channel) => channel.id)).toEqual([PSEUDO_LOCAL]);
    expect(latest.selectedModels.claude).toBe("saved");
    expect(latest.modelResets).toEqual({});
  });

  it("保留官方 Claude 首轮上报的完整模型名，经刷新也不写回 default", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue(cliConfigWith(EMPTY_SECTION));
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "default", provider: "anthropic" }, { id: "opus", provider: "anthropic" }],
      authoritative: true,
    });
    engines = [engineInfo("claude", true)];
    const pinModels = vi.fn(async () => {});
    const props = { models: { claude: "opus" }, pinModels };
    await render(props);
    expect(latest.selectedModels.claude).toBe("opus");

    const runtime = "claude-opus-4-5-20251101";
    await render({ ...props, displayedModels: { claude: runtime } });
    await act(async () => latest.refresh());
    expect(latest.selectedModels.claude).toBe(runtime);
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();
    expect(ipc.fetchProviderModels).not.toHaveBeenCalled();
  });

  it("中继探测失败或返回有效空列表时保留已选模型", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue(cliConfigWith({
      current: "relay",
      providers: { relay: { baseUrl: "https://relay.example", model: "configured" } },
    }));
    vi.mocked(ipc.fetchProviderModels)
      .mockRejectedValueOnce(new Error("relay offline"))
      .mockResolvedValueOnce({ models: [], endpoint: "https://relay.example/v1/models" });
    engines = [engineInfo("claude", true)];
    const pinModels = vi.fn(async () => {});
    await render({ models: { claude: "saved" }, displayedModels: { claude: "active" }, pinModels });
    expect(latest.pendingEngines.claude).toBeUndefined();
    expect(latest.selectedModels.claude).toBe("active");
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();

    await act(async () => { await expect(latest.refresh()).rejects.toThrow("relay offline"); });
    await act(async () => latest.refresh());
    expect(ipc.fetchProviderModels).toHaveBeenCalledTimes(2);
    expect(latest.pendingEngines.claude).toBeUndefined();
    expect(latest.modelsByEngine.claude.map((model) => model.id)).toEqual(["configured"]);
    expect(latest.selectedModels.claude).toBe("active");
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();
  });

  it("打开聊天和切换引擎零请求，显式刷新才请求所选渠道", async () => {
    engines = [engineInfo("claude", true), engineInfo("codex", true)];
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...cliConfigWith(EMPTY_SECTION),
      codex: {
        current: "relay",
        providers: { relay: { baseUrl: "https://codex.example", apiKey: "codex-key" } },
      },
    });
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: ["relay-model"], endpoint: "https://codex.example/v1/models",
    });
    const props = { models: {}, pinModels: noopPin, workspacePath: "/local" };
    await render({ ...props, activeEngine: "claude" });
    expect(latest.selectedChannels.claude).toBe(PSEUDO_LOCAL);
    expect(ipc.fetchProviderModels).not.toHaveBeenCalled();

    await render({ ...props, activeEngine: "codex" });
    expect(ipc.fetchProviderModels).not.toHaveBeenCalled();
    await act(async () => latest.refresh());
    expect(ipc.fetchProviderModels).toHaveBeenCalledExactlyOnceWith("https://codex.example", "codex-key");
    expect(latest.modelsByEngine.codex.map(({ id }) => id)).toEqual(["relay-model"]);
  });

  it("从中继、白名单和官方目录中滤掉非对话模型", async () => {
    const nonChat = [
      "text-embedding-3-large", "openai/dall-e-3", "tts-1-hd", "gpt-4o-audio-preview",
      "rerank-v3", "omni-moderation-latest", "whisper-1", "gpt-image-1",
    ];
    vi.mocked(ipc.getCliConfig).mockResolvedValue(cliConfigWith({
      current: "relay",
      providers: {
        relay: { baseUrl: "https://relay.example", model: "whisper-1" },
        checked: { model: "tts-1", models: ["dall-e-3", "gpt-4-vision-preview"] },
      },
    }));
    vi.mocked(ipc.getAppSettings).mockResolvedValue({ customModels: { claude: ["gpt-image-1"] } } as unknown as AppSettings);
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: ["whisper-1", "opus"].map((id) => ({ id, provider: "anthropic" })),
      authoritative: true,
    });
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: [...nonChat, "speech-proxy/claude-sonnet", "gpt-4o"],
      endpoint: "https://relay.example/v1/models",
    });
    engines = [engineInfo("claude", true)];
    const pinModels = vi.fn(async () => {});
    const props = { models: {}, pinModels };
    const ids = () => latest.modelsByEngine.claude.map((model) => model.id);
    await render(props);
    await act(async () => latest.refresh());
    expect(ids()).toEqual(["speech-proxy/claude-sonnet", "gpt-4o"]);
    expect(pinModels).toHaveBeenLastCalledWith({ claude: "speech-proxy/claude-sonnet" });

    await render({ ...props, providers: { claude: "checked" } });
    expect(ids()).toEqual(["gpt-4-vision-preview"]);
    expect(latest.selectedModels.claude).toBe("gpt-4-vision-preview");
    await render({ ...props, providers: { claude: PSEUDO_LOCAL } });
    expect(ids()).toEqual(["opus"]);
  });

  it("渠道配置更新后撤下移除的选项，空白名单不会回退到自动探测", async () => {
    const config = (models?: string[]) => cliConfigWith({
      current: "relay",
      providers: { relay: { baseUrl: "https://relay.example", models } },
    });
    vi.mocked(ipc.getCliConfig).mockResolvedValue(config());
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: ["old", "next", "unselected"],
      endpoint: "https://relay.example",
    });
    engines = [engineInfo("claude", true)];
    const pinModels = vi.fn(async () => {});
    await render({ models: { claude: "old" }, pinModels });
    await act(async () => latest.refresh());
    expect(latest.selectedModels.claude).toBe("old");

    vi.mocked(ipc.getCliConfig).mockResolvedValue(config(["next"]));
    await act(async () => notifyCliConfigChanged());
    expect(latest.modelsByEngine.claude?.map((model) => model.id)).toEqual(["next"]);
    expect(latest.modelResets).toEqual({ claude: "next" });
    expect(pinModels).toHaveBeenLastCalledWith({ claude: "next" });

    vi.mocked(ipc.getCliConfig).mockResolvedValue(config([]));
    await act(async () => notifyCliConfigChanged());
    expect(latest.modelsByEngine.claude).toEqual([]);
    expect(latest.modelResets).toEqual({ claude: "" });
    expect(ipc.fetchProviderModels).toHaveBeenCalledTimes(1);
  });

  it("DSH 裸 ID 匹配唯一的宿主选择器，白名单不引入宿主的其他模型", async () => {
    const bare = "deepseek-v4-pro";
    const composite = `dsh-relay/${bare}`;
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...cliConfigWith(EMPTY_SECTION),
      dsh: {
        current: "dsh-relay",
        providers: {
          "dsh-relay": { model: bare, models: [bare, composite, "relay-chat"] },
        },
      },
    });
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [composite, "another-provider/host-only"].map((id) => ({ id, provider: id.split("/")[0] })),
      authoritative: true,
    });
    engines = [engineInfo("dsh", true)];
    const pinModels = vi.fn(async () => {});
    await render({ models: { dsh: bare }, pinModels });
    expect(latest.modelsByEngine.dsh.map((model) => model.id)).toEqual([composite, "relay-chat"]);
    expect(latest.selectedModels.dsh).toBe(composite);
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();
  });

  it("DSH 渠道使用自己的模型 ID，且配置与探测重复项只出现一次", async () => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...cliConfigWith(EMPTY_SECTION),
      dsh: {
        current: "ch1",
        providers: {
          ch1: { name: "DeepSeek", baseUrl: "https://relay.example", model: "deepseek-v4-pro" },
        },
      },
    });
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "deepseek-official/deepseek-v4-pro", name: "Official", provider: "deepseek-official" }],
      authoritative: true,
    });
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({
      models: ["deepseek-v4-pro", "relay/model-b"],
      endpoint: "https://relay.example",
    });
    await show([engineInfo("dsh", true)]);
    await act(async () => latest.refresh());
    expect(latest.modelsByEngine.dsh?.map((model) => model.id)).toEqual(["deepseek-official/deepseek-v4-pro", "relay/model-b"]);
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
    await act(async () => latest.refresh());
    expect(ipc.fetchProviderModels).toHaveBeenCalledWith(
      "https://relay-one.example/api",
      "key-1",
    );
    const ids = latest.modelsByEngine.claude?.map((m) => m.id) ?? [];
    expect(ids).toEqual(["saved-default", "relay-model-a", "relay-model-b", "relay-model-c"]);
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
    await act(async () => latest.refresh());
    expect(latest.modelsByEngine.claude?.map((m) => m.id)).toEqual(
      expect.arrayContaining(["a-model-1"]),
    );
    expect(latest.modelsByEngine.claude?.map((m) => m.id)).not.toEqual(
      expect.arrayContaining(["b-model-1"]),
    );

    await show(null, undefined, { claude: "relayB" });
    await act(async () => latest.refresh());
    const idsForB = latest.modelsByEngine.claude?.map((m) => m.id) ?? [];
    expect(idsForB).toEqual(["b-model-1", "b-model-2"]);
  });


});

describe("useEngineModels pin effect", () => {
  it("shows an explicitly bound remote session channel and offers the official channel to detach it", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [{ id: "official-model" }], authoritative: true, remote: true,
    } as unknown as EngineCatalog);
    await render({
      models: {}, displayedModels: { omp: "official-model" }, providers: { omp: "channel-A" },
      pinModels: noopPin, workspacePath: WS_REMOTE,
    });
    expect(latest.selectedChannels.omp).toBe("channel-A");
    expect(latest.channelsByEngine.omp).toEqual([
      { id: PSEUDO_LOCAL, label: expect.any(String) },
      { id: "channel-A", label: "channel-A" },
    ]);
  });

  it("keeps a saved remote model choice when the remote catalog is empty", async () => {
    vi.mocked(ipc.listEngineModels).mockResolvedValue({
      models: [], authoritative: true, remote: true,
    } as unknown as EngineCatalog);
    await render({
      models: {}, displayedModels: { omp: "remote-choice" }, pinModels: noopPin,
      workspacePath: WS_REMOTE,
    });
    expect(latest.modelsByEngine.omp).toEqual([]);
    expect(latest.selectedModels.omp).toBe("remote-choice");
    expect(latest.modelResets).toEqual({});
  });

  it("等待工作区目录时保留远程会话模型，避免按本机白名单重置", async () => {
    const remote = Promise.withResolvers<EngineCatalog>();
    engines = [engineInfo("claude", true)];
    vi.mocked(ipc.getCliConfig).mockResolvedValue(cliConfigWith({
      current: "local",
      providers: { local: { model: "local-model", models: ["local-model"] } },
    }));
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(remote.promise);
    const pinModels = vi.fn(async () => {});
    await render({
      models: { claude: "saved-local-model" },
      displayedModels: { claude: "remote-model" },
      pinModels,
      workspacePath: WS_REMOTE,
    });
    expect(ipc.listEngineModels).toHaveBeenCalledWith("claude", WS_REMOTE, false);
    expect(latest.selectedModels.claude).toBe("remote-model");
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();

    await act(async () => remote.resolve({
      models: [{ id: "remote-model", provider: "anthropic" }],
      authoritative: true,
      remote: true,
    }));
    expect(latest.selectedModels.claude).toBe("remote-model");
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();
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
    await act(async () => latest.refresh());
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
  it.each(["dsh", "omp"])("停用 %s 时清除已缓存的本地和远程目录", async engine => {
    const list = vi.mocked(ipc.listEngineModels).mockImplementation(async (_id, ws) => ({
      models: [{ id: "A/live", provider: "A" }], authoritative: true, remote: ws === WS_REMOTE,
    }));
    const pinModels = vi.fn(noopPin);
    const open = (workspacePath: string) => render({ models: { [engine]: "A/live" }, pinModels, workspacePath });
    engines = [engineInfo(engine, true)];
    await open("/local");
    await open(WS_REMOTE);
    expect(list).toHaveBeenCalledTimes(2);
    engines = [engineInfo(engine, true, false)];
    await open(WS_REMOTE);
    expect(latest.catalogs[engine]).toBeUndefined();
    await open("/local");
    expect(latest.catalogs[engine]).toBeUndefined();
    expect(list).toHaveBeenCalledTimes(2);
    engines = [engineInfo(engine, true)];
    await open("/local");
    await open(WS_REMOTE);
    expect(list).toHaveBeenCalledTimes(4);
    expect(pinModels).not.toHaveBeenCalled();
  });

  it.each(["dsh", "omp"])("停用后旧的 %s 目录不能替换用户选择，重新启用重新探测", async engine => {
    const stale = Promise.withResolvers<EngineCatalog>();
    const list = vi.mocked(ipc.listEngineModels)
      .mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce({ models: [{ id: "A/new", provider: "A" }], authoritative: true });
    const pinModels = vi.fn(noopPin);
    const props = { models: { [engine]: "A/new" }, pinModels };
    engines = [engineInfo(engine, true)];
    await render(props);
    engines = [engineInfo(engine, true, false)];
    await render(props);
    await act(async () => stale.resolve({
      models: [{ id: "A/stale", provider: "A" }], authoritative: true,
    }));
    expect(list).toHaveBeenCalledTimes(1);
    expect(latest.pendingEngines[engine]).toBeUndefined();
    engines = [engineInfo(engine, true)];
    await render(props);
    expect(pinModels).not.toHaveBeenCalled();
    expect(list).toHaveBeenCalledTimes(2);
    expect(latest.catalogs[engine].models[0].id).toBe("A/new");
  });

  it.each([true, false])("旧探针不能清除手动刷新的等待状态或覆盖目录，旧请求先完成=%s", async oldFirst => {
    const old = Promise.withResolvers<EngineCatalog>();
    const fresh = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels).mockImplementation((_id, _ws, force) => force ? fresh.promise : old.promise);
    const catalog = (id: string) => ({ models: [{ id, provider: "omp" }], authoritative: true } as EngineCatalog);
    const pinModels = vi.fn(noopPin);
    await render({ models: { omp: "new" }, pinModels, workspacePath: "/local" });
    await act(async () => { void latest.refresh(); });
    if (oldFirst) {
      await act(async () => old.resolve(catalog("old")));
      expect(latest.pendingEngines.omp).toBe(true);
    }
    await act(async () => fresh.resolve(catalog("new")));
    if (!oldFirst) await act(async () => old.resolve(catalog("old")));
    expect(latest.catalogs.omp.models[0].id).toBe("new");
    expect(latest.pendingEngines.omp).toBeUndefined();
    expect(pinModels).not.toHaveBeenCalled();
  });

  it("关闭面板后，等待配置读取的旧刷新不会启动新探测", async () => {
    await show([engineInfo("omp", true)], "/local");
    const config = Promise.withResolvers<CliConfig>();
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(config.promise);
    vi.mocked(ipc.listEngineModels).mockClear();
    const refresh = latest.refresh;
    let pending!: Promise<void>;
    await act(async () => { pending = refresh(); });
    await act(async () => root.render(null));
    config.resolve({} as CliConfig);
    await pending;
    expect(ipc.listEngineModels).not.toHaveBeenCalled();
  });

  it("引擎已停用时不再发出排队中的刷新，也不采纳过期结果", async () => {
    const old = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(old.promise);
    const pinModels = vi.fn(noopPin);
    const props = { models: { omp: "user" }, pinModels };
    await render(props);
    const config = Promise.withResolvers<CliConfig>();
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(config.promise);
    let pending!: Promise<void>;
    await act(async () => { pending = latest.refresh(); });
    engines = [engineInfo("omp", true, false)];
    await render(props);
    await act(async () => {
      old.resolve({ models: [{ id: "stale" }], authoritative: true } as EngineCatalog);
      config.resolve({} as CliConfig);
      await pending;
    });
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);
    expect(latest.pendingEngines.omp).toBeUndefined();
    expect(pinModels).not.toHaveBeenCalled();
  });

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

describe("useEngineModels concurrent catalog requests", () => {
  const catalog = (id: string, remote = false): EngineCatalog => ({
    models: [{ id, provider: "test" }], authoritative: true, remote,
  });
  const props = (workspacePath?: string) => ({ models: {}, pinModels: noopPin, workspacePath });

  beforeEach(() => {
    vi.mocked(ipc.getCliConfig).mockResolvedValue(cliConfigWith(EMPTY_SECTION));
    vi.mocked(ipc.listEngineModels).mockImplementation(async (_engine, ws) => catalog("initial", ws === WS_REMOTE));
  });

  for (const scope of [
    { name: "same local workspace", first: "/local-a", second: "/local-a" },
    { name: "shared local bucket across workspaces", first: "/local-a", second: "/local-b" },
    { name: "remote workspace bucket", first: WS_REMOTE, second: WS_REMOTE },
  ]) {
    it.each([
      { newerFirst: false, olderFails: false },
      { newerFirst: false, olderFails: true },
      { newerFirst: true, olderFails: false },
      { newerFirst: true, olderFails: true },
    ])(scope.name + ": newerFirst=$newerFirst olderFails=$olderFails", async ({ newerFirst, olderFails }) => {
      await render(props(scope.second));
      await render(props(scope.first));
      const older = Promise.withResolvers<EngineCatalog>();
      const newer = Promise.withResolvers<EngineCatalog>();
      let requests = 0;
      vi.mocked(ipc.listEngineModels).mockImplementation((_engine, ws) => {
        if (ws !== scope.first && ws !== scope.second) return Promise.resolve(catalog("local"));
        return ++requests === 1 ? older.promise : newer.promise;
      });
      let refreshA!: Promise<void>;
      let refreshB!: Promise<void>;
      await act(async () => { refreshA = latest.refresh(); });
      await render(props(scope.second));
      // A new settings snapshot is read by the second refresh.
      vi.mocked(ipc.getCliConfig).mockResolvedValue(cliConfigWith({ ...EMPTY_SECTION }));
      await act(async () => { refreshB = latest.refresh(); });
      expect(latest.pendingEngines.omp).toBe(true);
      const finishOlder = () => act(async () => {
        if (olderFails) older.reject(new Error("old request failed"));
        else older.resolve(catalog("older", scope.first === WS_REMOTE));
        await refreshA;
      });
      const finishNewer = () => act(async () => {
        newer.resolve(catalog("newer", scope.second === WS_REMOTE));
        await refreshB;
      });
      if (newerFirst) {
        await finishNewer();
        expect(latest.catalogs.omp.models[0].id).toBe("newer");
        expect(latest.pendingEngines.omp).toBeUndefined();
        await finishOlder();
      } else {
        await finishOlder();
        expect(latest.catalogs.omp.models[0].id).toBe("initial");
        expect(latest.pendingEngines.omp).toBe(true);
        await finishNewer();
      }
      expect(latest.catalogs.omp.models[0].id).toBe("newer");
      expect(latest.pendingEngines.omp).toBeUndefined();
    });
  }

  it.each([false, true])("initial automatic probe cannot overwrite manual refresh (newerFirst=%s)", async (newerFirst) => {
    const older = Promise.withResolvers<EngineCatalog>();
    const newer = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
    await render(props("/unresolved"));
    let refresh!: Promise<void>;
    await act(async () => { refresh = latest.refresh(); });
    if (newerFirst) {
      await act(async () => { newer.resolve(catalog("newer")); await refresh; });
      expect(latest.pendingEngines.omp).toBeUndefined();
      await act(async () => older.resolve(catalog("older")));
    } else {
      await act(async () => older.resolve(catalog("older")));
      expect(latest.pendingEngines.omp).toBe(true);
      expect(latest.catalogs.omp).toBeUndefined();
      await act(async () => { newer.resolve(catalog("newer")); await refresh; });
    }
    expect(latest.catalogs.omp.models[0].id).toBe("newer");
    expect(latest.pendingEngines.omp).toBeUndefined();
  });

  it("a newer automatic probe supersedes a manual refresh", async () => {
    engines = [engineInfo("omp", false)];
    vi.mocked(ipc.listEngineModels).mockRejectedValueOnce(new Error("unavailable"));
    await render(props());
    const older = Promise.withResolvers<EngineCatalog>();
    const newer = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
    let refresh!: Promise<void>;
    await act(async () => { refresh = latest.refresh(); });
    engines = [engineInfo("omp", true)];
    await render(props());
    await act(async () => { older.resolve(catalog("older")); await refresh; });
    expect(latest.pendingEngines.omp).toBe(true);
    expect(latest.catalogs.omp).toBeUndefined();
    await act(async () => newer.resolve(catalog("newer")));
    expect(latest.catalogs.omp.models[0].id).toBe("newer");
    expect(latest.pendingEngines.omp).toBeUndefined();
  });

  it("unresolved local workspaces join the shared bucket without overwriting newer data", async () => {
    const older = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(older.promise).mockResolvedValueOnce(catalog("newer"));
    await render(props("/unknown-a"));
    await render(props("/unknown-b"));
    await act(async () => older.resolve(catalog("older")));
    await render(props("/unknown-a"));
    expect(latest.catalogs.omp.models[0].id).toBe("newer");
    expect(latest.pendingEngines.omp).toBeUndefined();
  });

  it("a failed latest request retains the catalog and still ignores older success", async () => {
    await render(props());
    const older = Promise.withResolvers<EngineCatalog>();
    const newer = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
    let refreshA!: Promise<void>;
    let refreshB!: Promise<void>;
    await act(async () => { refreshA = latest.refresh(); });
    await act(async () => { refreshB = latest.refresh(); });
    await act(async () => {
      newer.reject(new Error("latest failed"));
      await expect(refreshB).rejects.toThrow("latest failed");
    });
    expect(latest.pendingEngines.omp).toBeUndefined();
    await act(async () => { older.resolve(catalog("older")); await refreshA; });
    expect(latest.catalogs.omp.models[0].id).toBe("initial");
  });

  it("an older config read cannot dispatch catalogs or channel probes after the newer refresh", async () => {
    engines = [engineInfo("claude", true)];
    await render(props());
    const older = Promise.withResolvers<CliConfig>();
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(older.promise).mockResolvedValueOnce(cliConfigWith({
      current: "relay", providers: { relay: { baseUrl: "https://new.example" } },
    }));
    vi.mocked(ipc.fetchProviderModels).mockResolvedValue({ models: ["new-channel"], endpoint: "https://new.example" });
    vi.mocked(ipc.listEngineModels).mockClear().mockResolvedValue(catalog("new-catalog"));
    let refreshA!: Promise<void>;
    await act(async () => { refreshA = latest.refresh(); });
    await act(async () => latest.refresh());
    await act(async () => {
      older.resolve(cliConfigWith({ current: "relay", providers: { relay: { baseUrl: "https://old.example" } } }));
      await refreshA;
    });
    expect(ipc.listEngineModels).toHaveBeenCalledExactlyOnceWith("claude", undefined, true);
    expect(ipc.fetchProviderModels).toHaveBeenCalledExactlyOnceWith("https://new.example", "");
    expect(latest.modelsByEngine.claude.map(({ id }) => id)).toEqual(["new-channel"]);
  });

  it("unmount cancels a refresh still reading config before it can dispatch", async () => {
    await render(props());
    const config = Promise.withResolvers<CliConfig>();
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(config.promise);
    vi.mocked(ipc.listEngineModels).mockClear();
    let refresh!: Promise<void>;
    await act(async () => { refresh = latest.refresh(); });
    await act(async () => root.render(null));
    await act(async () => { config.resolve(cliConfigWith(EMPTY_SECTION)); await refresh; });
    expect(ipc.listEngineModels).not.toHaveBeenCalled();
  });

  it("StrictMode effect replay supersedes the first mount's catalog probe", async () => {
    const older = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(older.promise).mockResolvedValueOnce(catalog("newer"));
    await act(async () => root.render(<StrictMode><Harness {...props()} /></StrictMode>));
    await act(async () => older.resolve(catalog("older")));
    expect(latest.catalogs.omp.models[0].id).toBe("newer");
    expect(latest.pendingEngines.omp).toBeUndefined();
  });
});

describe("useEngineModels channel probe safety", () => {
  const relay = { baseUrl: "https://relay.example" };
  async function openRelay() {
    engines = [engineInfo("claude", true)];
    vi.mocked(ipc.getCliConfig).mockResolvedValue(cliConfigWith({ current: "relay", providers: { relay } }));
    await render({ models: { claude: "last" }, pinModels: noopPin });
    expect(ipc.fetchProviderModels).not.toHaveBeenCalled();
  }

  it("does not contact a previously selected channel after the config read finishes", async () => {
    await openRelay();
    const config = Promise.withResolvers<CliConfig>();
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(config.promise);
    let refresh!: Promise<void>;
    await act(async () => { refresh = latest.refresh(); });
    await render({ models: {}, providers: { claude: PSEUDO_LOCAL }, pinModels: noopPin });
    await act(async () => {
      config.resolve(cliConfigWith({ current: "relay", providers: { relay } }));
      await expect(refresh).resolves.toBeUndefined();
    });
    expect(ipc.fetchProviderModels).not.toHaveBeenCalled();
    expect(latest.pendingEngines).toEqual({});
  });

  it("rejects a current config failure without probing a stale endpoint", async () => {
    await openRelay();
    vi.mocked(ipc.getCliConfig).mockRejectedValueOnce(new Error("config unavailable"));
    await act(async () => {
      await expect(latest.refresh()).rejects.toThrow("config unavailable");
    });
    expect(ipc.fetchProviderModels).not.toHaveBeenCalled();
    expect(latest.pendingEngines).toEqual({});
  });

  it("keeps the last list on manual failure, clears pending, and retries successfully", async () => {
    await openRelay();
    const offline = Promise.withResolvers<{ models: string[]; endpoint: string }>();
    vi.mocked(ipc.fetchProviderModels)
      .mockResolvedValueOnce({ models: ["last"], endpoint: relay.baseUrl })
      .mockReturnValueOnce(offline.promise)
      .mockResolvedValueOnce({ models: ["current"], endpoint: relay.baseUrl });
    await act(async () => latest.refresh());
    let refresh!: Promise<void>;
    await act(async () => { refresh = latest.refresh(); });
    expect(latest.pendingEngines).toEqual({ claude: true });
    await act(async () => {
      offline.reject(new Error("offline"));
      await expect(refresh).rejects.toThrow("offline");
    });
    expect(latest.pendingEngines).toEqual({});
    expect(latest.modelsByEngine.claude.map(({ id }) => id)).toEqual(["last"]);
    await act(async () => latest.refresh());
    expect(latest.modelsByEngine.claude.map(({ id }) => id)).toEqual(["current"]);
    expect(latest.pendingEngines).toEqual({});
    expect(ipc.fetchProviderModels).toHaveBeenCalledTimes(3);
  });

  it.each([true, false])("ignores an older relay failure (old settles first=%s)", async (oldFirst) => {
    await openRelay();
    const old = Promise.withResolvers<{ models: string[]; endpoint: string }>();
    const fresh = Promise.withResolvers<{ models: string[]; endpoint: string }>();
    vi.mocked(ipc.fetchProviderModels).mockReturnValueOnce(old.promise).mockReturnValueOnce(fresh.promise);
    let first!: Promise<void>;
    let second!: Promise<void>;
    await act(async () => { first = latest.refresh(); });
    await act(async () => { second = latest.refresh(); });
    const failOld = () => act(async () => {
      old.reject(new Error("obsolete"));
      await expect(first).resolves.toBeUndefined();
    });
    if (oldFirst) await failOld();
    expect(latest.pendingEngines).toEqual({ claude: true });
    await act(async () => {
      fresh.resolve({ models: ["fresh"], endpoint: relay.baseUrl });
      await second;
    });
    if (!oldFirst) await failOld();
    expect(latest.pendingEngines).toEqual({});
    expect(latest.modelsByEngine.claude.map(({ id }) => id)).toEqual(["fresh"]);
  });

  it.each(["disable", "unmount"])("invalidates an in-flight relay request on %s", async (action) => {
    await openRelay();
    const old = Promise.withResolvers<{ models: string[]; endpoint: string }>();
    vi.mocked(ipc.fetchProviderModels).mockReturnValueOnce(old.promise);
    let refresh!: Promise<void>;
    await act(async () => { refresh = latest.refresh(); });
    expect(latest.pendingEngines.claude).toBe(true);
    if (action === "disable") {
      engines = [engineInfo("claude", true, false)];
      await render({ models: {}, pinModels: noopPin });
      await act(async () => latest.refresh());
      expect(latest.pendingEngines).toEqual({});
    } else {
      await act(async () => root.render(null));
    }
    await act(async () => {
      old.reject(new Error("obsolete"));
      await expect(refresh).resolves.toBeUndefined();
    });
    expect(ipc.fetchProviderModels).toHaveBeenCalledTimes(1);
  });

  it.each([false, true])("starting a newer config read immediately invalidates a channel probe (changedEndpoint=%s)", async (changedEndpoint) => {
    engines = [engineInfo("claude", true)];
    const config = (baseUrl: string) => cliConfigWith({ current: "relay", providers: { relay: { baseUrl } } });
    vi.mocked(ipc.getCliConfig).mockResolvedValue(config("https://old.example"));
    vi.mocked(ipc.listEngineModels).mockResolvedValue({ models: [], authoritative: false });
    const oldProbe = Promise.withResolvers<{ models: string[]; endpoint: string }>();
    vi.mocked(ipc.fetchProviderModels).mockReturnValueOnce(oldProbe.promise)
      .mockResolvedValueOnce({ models: ["new-channel"], endpoint: "https://new.example" });
    await render({ models: {}, pinModels: noopPin });
    let refreshA!: Promise<void>;
    let refreshB!: Promise<void>;
    await act(async () => { refreshA = latest.refresh(); });
    const nextConfig = Promise.withResolvers<CliConfig>();
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(nextConfig.promise);
    await act(async () => { refreshB = latest.refresh(); });
    await act(async () => { oldProbe.resolve({ models: ["stale-channel"], endpoint: "https://old.example" }); await refreshA; });
    expect(latest.modelsByEngine.claude).toEqual([]);
    await act(async () => {
      nextConfig.resolve(config(changedEndpoint ? "https://new.example" : "https://old.example"));
      await refreshB;
    });
    expect(latest.modelsByEngine.claude.map(({ id }) => id)).toEqual(["new-channel"]);
  });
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
    const oldProbe = Promise.withResolvers<{ models: string[]; endpoint: string }>();
    vi.mocked(ipc.fetchProviderModels).mockReturnValueOnce(oldProbe.promise);
    await show([engineInfo("claude", true)], undefined, { claude: "relay1" });
    act(() => { void latest.refresh(); });
    await settle();
    expect(ipc.fetchProviderModels).toHaveBeenCalledWith("https://a.example", "k");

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
    await act(async () => latest.refresh());
    expect(ipc.fetchProviderModels).toHaveBeenLastCalledWith("https://b.example", "k");
    await act(async () => oldProbe.resolve({ models: ["a-model"], endpoint: "https://a.example" }));
    expect(latest.modelsByEngine.claude?.map((model) => model.id)).toEqual(["b-model"]);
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
    await act(async () => { await expect(latest.refresh()).rejects.toThrow("down"); });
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
    await act(async () => latest.refresh());
    expect(ipc.fetchProviderModels).toHaveBeenCalledTimes(2);
  });
});

it("inline Codex primary receives refreshes in either order and an ambiguous config never probes its fallback URL", async () => {
  engines = [engineInfo("codex", true)];
  for (const entries of [
    'backup = { base_url = "https://backup.example" }, main = { base_url = "https://main.example" }',
    'main = { base_url = "https://main.example" }, backup = { base_url = "https://backup.example" }',
  ]) {
    vi.mocked(ipc.getCliConfig).mockResolvedValue({ ...cliConfigWith(EMPTY_SECTION), codex: { current: "relay", providers: { relay: { baseUrl: "https://backup.example", apiKey: "fake", settingsConfig: { config: `model_provider = "main"\nmodel_providers = { ${entries} }` } } } } });
    await render({ models: {}, activeEngine: "codex", pinModels: noopPin });
    await act(async () => latest.refresh());
    expect(ipc.fetchProviderModels).toHaveBeenLastCalledWith("https://main.example", "fake");
  }
  expect(vi.mocked(ipc.fetchProviderModels).mock.calls.every(([url]) => url === "https://main.example")).toBe(true);
  vi.mocked(ipc.fetchProviderModels).mockClear();
  vi.mocked(ipc.getCliConfig).mockResolvedValue({ ...cliConfigWith(EMPTY_SECTION), codex: { current: "relay", providers: { relay: { baseUrl: "https://backup.example", apiKey: "fake", settingsConfig: { config: 'model_provider = "missing"\nmodel_providers = { backup = { base_url = "https://backup.example" } }' } } } } });
  await act(async () => latest.refresh());
  expect(ipc.fetchProviderModels).not.toHaveBeenCalled();
});

describe("DSH 宿主切换", () => {
  const catalog = (ids: string[], authoritative = true) => ({
    models: ids.map((id) => ({ id, provider: id.split("/")[0] })),
    authoritative,
  } as EngineCatalog);
  const ready = () => act(async () => {
    window.dispatchEvent(new CustomEvent("ccgui:dsh-host-changed", { detail: true }));
  });

  it("本地分屏单侧刷新同步，宿主变化只查一次且默认值只修正一次", async () => {
    engines = [engineInfo("dsh", true)];
    const list = vi.mocked(ipc.listEngineModels).mockResolvedValue(catalog(["A/old"]));
    const pin = vi.fn(noopPin);
    const panes: EngineModelsState[] = [];
    function Split() {
      const [models, setModels] = useState({ dsh: "A/old" });
      const save = async (updates: Record<string, string>) => {
        await pin();
        if (pin.mock.calls.length < 8) setModels({ dsh: updates.dsh });
      };
      panes[0] = useEngineModels(engines, models, save, "dsh", {}, "/left");
      panes[1] = useEngineModels(engines, models, save, "dsh", {}, "/right");
      return null;
    }
    await act(async () => root.render(<Split />));
    list.mockResolvedValue(catalog(["B/new"]));
    await act(async () => panes[1].refresh());
    expect(panes[0].catalogs.dsh).toBe(panes[1].catalogs.dsh);
    expect(pin).toHaveBeenCalledTimes(1);
    list.mockClear();
    await ready();
    expect(list).toHaveBeenCalledTimes(1);
    expect(panes[0].catalogs.dsh.models[0].id).toBe("B/new");
    expect(pin).toHaveBeenCalledTimes(1);
  });

  it("刷新发起分屏关闭后，仍向剩余分屏发布目录", async () => {
    engines = [engineInfo("dsh", true)];
    const list = vi.mocked(ipc.listEngineModels).mockResolvedValue(catalog(["A/old"]));
    const left = <Harness models={{}} pinModels={noopPin} workspacePath="/left" />;
    await act(async () => root.render(<>{left}<Harness models={{}} pinModels={noopPin} workspacePath="/right" /></>));
    const pending = Promise.withResolvers<EngineCatalog>();
    list.mockReturnValueOnce(pending.promise);
    await act(async () => { void latest.refresh(); });
    await act(async () => root.render(<>{left}</>));
    await act(async () => pending.resolve(catalog(["B/new"])));
    expect(latest.catalogs.dsh.models[0].id).toBe("B/new");
  });

  it("手动刷新失败后首次打开设置发现在线，重新查询目录", async () => {
    engines = [engineInfo("dsh", true)];
    const list = vi.mocked(ipc.listEngineModels).mockRejectedValue(new Error("offline"));
    await render({ models: {}, pinModels: noopPin });
    await act(async () => { await expect(latest.refresh()).rejects.toThrow("offline"); });
    list.mockResolvedValue(catalog(["B/two"]));
    vi.mocked(ipc.dshHostStatus).mockResolvedValue({ running: true } as Awaited<ReturnType<typeof ipc.dshHostStatus>>);
    function Settings() {
      useDshHost();
      return null;
    }
    await act(async () => root.render(<><Harness models={{}} pinModels={noopPin} /><Settings /></>));
    expect(list).toHaveBeenCalledTimes(3);
    expect(latest.catalogs.dsh.models[0].id).toBe("B/two");
  });

  it("打开设置重查失败保留已有目录，改到另一宿主时即使失败也不串用", async () => {
    engines = [engineInfo("dsh", true)];
    const list = vi.mocked(ipc.listEngineModels)
      .mockResolvedValueOnce(catalog(["A/one", "B/two"]))
      .mockRejectedValue(new Error("timeout"));
    let host!: ReturnType<typeof useDshHost>;
    function Settings() {
      host = useDshHost();
      return null;
    }
    const status = (port: number) => ({
      running: true, origin: `http://127.0.0.1:${port}`, port,
    } as Awaited<ReturnType<typeof ipc.dshHostStatus>>);
    vi.mocked(ipc.dshHostStatus).mockResolvedValueOnce(status(3080)).mockResolvedValueOnce(status(3081));
    const pane = <Harness models={{ dsh: "A/one" }} pinModels={noopPin} />;
    await act(async () => root.render(<>{pane}</>));
    const previous = latest.catalogs.dsh;
    expect(previous.models).toHaveLength(2);
    await act(async () => root.render(<>{pane}<Settings /></>));
    expect(list).toHaveBeenCalledTimes(2);
    expect(latest.catalogs.dsh).toBe(previous);
    await act(async () => host.refreshStatus());
    expect(list).toHaveBeenCalledTimes(3);
    expect(latest.catalogs.dsh).toBeUndefined();
  });

  it.each([true, false])("手动刷新期间旧查询不得修改保存值，旧请求先完成=%s", async (oldFirst) => {
    engines = [engineInfo("dsh", true), engineInfo("pi", true)];
    const old = Promise.withResolvers<EngineCatalog>();
    const fresh = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels).mockImplementation(async (engine, _ws, force) =>
      engine === "dsh" ? (force ? fresh.promise : old.promise) : catalog([]),
    );
    const pinModels = vi.fn(noopPin);
    await render({ models: { dsh: "B/two" }, pinModels, workspacePath: "/local" });
    await act(async () => { void latest.refresh(); });
    const resolveOld = () => act(async () => old.resolve(catalog(["A/one"])));
    if (oldFirst) await resolveOld();
    await act(async () => fresh.resolve(catalog(["A/one", "B/two"])));
    if (!oldFirst) await resolveOld();
    expect(latest.catalogs.dsh.models).toHaveLength(2);
    expect(pinModels).not.toHaveBeenCalled();
  });

  it.each([true, false])("等待较新的工作区确认归属后再发布本地目录，远程=%s", async (remote) => {
    engines = [engineInfo("dsh", true)];
    const first = Promise.withResolvers<EngineCatalog>();
    const second = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.listEngineModels)
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    const pinModels = vi.fn(noopPin);
    const pane = (path: string) => (
      <Harness models={{ dsh: "B/new" }} pinModels={pinModels} workspacePath={path} />
    );
    await act(async () => root.render(<>{pane("/left")}{pane(remote ? WS_REMOTE : "/right")}</>));
    await act(async () => first.resolve(catalog(["A/old"])));
    expect(pinModels).not.toHaveBeenCalled();
    await act(async () => second.resolve({ ...catalog(["B/new"]), remote }));
    if (remote) expect(pinModels).toHaveBeenCalledExactlyOnceWith({ dsh: "A/old" });
    else expect(pinModels).not.toHaveBeenCalled();
  });

  it("设置页启动、重启、切换宿主各查一次，重复状态不触发，裸名保存为唯一复合 ID", async () => {
    let host!: ReturnType<typeof useDshHost>;
    function Settings() {
      host = useDshHost();
      return null;
    }
    const status = (running: boolean, port = 3080) => ({
      installed: true, running, port, origin: `http://localhost:${port}`,
    } as Awaited<ReturnType<typeof ipc.dshHostStatus>>);
    vi.mocked(ipc.dshHostStatus).mockResolvedValue(status(false));
    vi.mocked(ipc.dshHostStart).mockResolvedValue(status(true));
    vi.mocked(ipc.dshHostStop).mockResolvedValue({ ok: true });
    const list = vi.mocked(ipc.listEngineModels)
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValue(catalog(["A/one", "B/two"]));
    engines = [engineInfo("dsh", true)];
    const pinModels = vi.fn(noopPin);
    await act(async () => {
      root.render(<><Settings /><Harness models={{ dsh: "two" }} pinModels={pinModels} /></>);
    });
    expect(list).toHaveBeenCalledTimes(1);
    await act(async () => host.start());
    expect(pinModels).toHaveBeenCalledWith({ dsh: "B/two" });
    expect(list).toHaveBeenCalledTimes(2);
    await act(async () => host.stop());
    await act(async () => host.start());
    expect(list).toHaveBeenCalledTimes(3);
    vi.mocked(ipc.dshHostStatus).mockResolvedValue(status(true, 3081));
    await act(async () => host.refreshStatus());
    await act(async () => host.refreshStatus());
    expect(list).toHaveBeenCalledTimes(4);
  });

  it("离线启动、部分失败、全部失败和恢复都不覆盖已保存的选择", async () => {
    engines = [engineInfo("dsh", true)];
    const pinModels = vi.fn(noopPin);
    vi.mocked(ipc.getCliConfig).mockResolvedValue({} as CliConfig);
    const list = vi.mocked(ipc.listEngineModels)
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValueOnce(catalog(["A/one"], false))
      .mockResolvedValueOnce(catalog([], false))
      .mockResolvedValueOnce(catalog(["A/one", "B/two"]));
    await render({ models: { dsh: "B/two" }, pinModels });
    await ready();
    expect(latest.catalogs.dsh?.models[0]?.id).toBe("A/one");
    await act(async () => latest.refresh());
    expect(latest.catalogs.dsh?.models).toHaveLength(0);
    await ready();
    expect(latest.catalogs.dsh?.models).toHaveLength(2);
    expect(list).toHaveBeenCalledTimes(4);
    expect(pinModels).not.toHaveBeenCalled();
  });

  it("空目录保留原选择，迟到的旧列表不能回填，完整目录恢复后才纠正", async () => {
    engines = [engineInfo("dsh", true)];
    const stale = Promise.withResolvers<EngineCatalog>();
    const pinModels = vi.fn(noopPin);
    vi.mocked(ipc.listEngineModels)
      .mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce(catalog([]))
      .mockResolvedValueOnce(catalog(["A/one"]));
    await render({ models: { dsh: "removed/gone" }, pinModels });
    await act(async () => latest.refresh());
    await act(async () => stale.resolve(catalog(["removed/gone"])));
    expect(latest.catalogs.dsh.models).toEqual([]);
    expect(latest.selectedModels.dsh).toBe("removed/gone");
    expect(latest.modelsByEngine.dsh.map((model) => model.id)).toEqual(["removed/gone"]);
    expect(latest.modelResets).toEqual({});
    expect(pinModels).not.toHaveBeenCalled();
    await act(async () => latest.refresh());
    expect(latest.modelsByEngine.dsh.map((model) => model.id)).toEqual(["A/one"]);
    expect(pinModels).toHaveBeenCalledWith({ dsh: "A/one" });
  });

  it.each([false, true])("跨工作区迟到的本地目录不能覆盖新结果，第二个工作区远程=%s", async (remote) => {
    engines = [engineInfo("dsh", true)];
    const stale = Promise.withResolvers<EngineCatalog>();
    const list = vi.mocked(ipc.listEngineModels)
      .mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce({ ...catalog(["B/new"]), remote });
    const pinModels = vi.fn(noopPin);
    const open = (workspacePath: string) =>
      render({ workspacePath, models: { dsh: "B/new" }, pinModels });
    await open("/repo-a");
    await open(remote ? WS_REMOTE : "/repo-b");
    await act(async () => stale.resolve(catalog(["A/old"])));
    expect(latest.catalogs.dsh.models[0].id).toBe("B/new");
    await open("/repo-a");
    expect(latest.catalogs.dsh.models[0].id).toBe(remote ? "A/old" : "B/new");
    expect(latest.pendingEngines.dsh).toBeUndefined();
    expect(list).toHaveBeenCalledTimes(2);
    if (!remote) expect(pinModels).not.toHaveBeenCalled();
  });

  it("部分目录只按供应商之后的完整模型名匹配裸名", async () => {
    engines = [engineInfo("dsh", true)];
    const pinModels = vi.fn(noopPin);
    vi.mocked(ipc.getCliConfig).mockResolvedValue({} as CliConfig);
    vi.mocked(ipc.listEngineModels)
      .mockResolvedValueOnce(catalog(["openrouter/anthropic/claude"], false))
      .mockResolvedValueOnce(catalog(["openrouter/anthropic/claude", "B/claude"], false));
    await render({ models: { dsh: "claude" }, pinModels });
    expect(latest.modelsByEngine.dsh.map((m) => m.id)).toEqual(["openrouter/anthropic/claude", "claude"]);
    await act(async () => latest.refresh());
    expect(latest.modelsByEngine.dsh.map((m) => m.id)).toEqual(["openrouter/anthropic/claude", "B/claude", "claude"]);
    expect(latest.selectedModels.dsh).toBe("claude");
    expect(pinModels).not.toHaveBeenCalled();
  });

  it("同端口重启后旧请求晚到不能覆盖，停用时不再查询", async () => {
    const stale = Promise.withResolvers<EngineCatalog>();
    const list = vi.mocked(ipc.listEngineModels)
      .mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce(catalog(["B/two"]));
    await show([engineInfo("dsh", true)]);
    await ready();
    await act(async () => stale.resolve(catalog(["A/one"])));
    expect(latest.catalogs.dsh?.models[0]?.id).toBe("B/two");
    await show([engineInfo("dsh", true, false)]);
    await ready();
    expect(list).toHaveBeenCalledTimes(2);
    list.mockResolvedValueOnce(catalog(["C/new"]));
    await show([engineInfo("dsh", true)]);
    expect(latest.catalogs.dsh.models[0].id).toBe("C/new");
  });

  it("refreshStatus 并发时旧请求结束不提前清除 checking", async () => {
    let host!: ReturnType<typeof useDshHost>;
    function Settings() {
      host = useDshHost();
      return null;
    }
    const status = (running: boolean, port = 3080) => ({
      installed: true, running, port, origin: `http://localhost:${port}`,
    } as Awaited<ReturnType<typeof ipc.dshHostStatus>>);
    const first = Promise.withResolvers<Awaited<ReturnType<typeof ipc.dshHostStatus>>>();
    const second = Promise.withResolvers<Awaited<ReturnType<typeof ipc.dshHostStatus>>>();
    vi.mocked(ipc.dshHostStatus)
      .mockResolvedValueOnce(status(false))
      .mockReturnValueOnce(first.promise)
      .mockReturnValueOnce(second.promise);
    await act(async () => {
      root.render(<Settings />);
    });
    expect(host.checking).toBe(false);
    act(() => {
      void host.refreshStatus(true);
      void host.refreshStatus(true);
    });
    expect(host.checking).toBe(true);
    await act(async () => first.resolve(status(false)));
    expect(host.checking).toBe(true);
    await act(async () => second.resolve(status(true)));
    expect(host.checking).toBe(false);
  });
});
