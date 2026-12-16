import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AppSettings, CliConfig, EngineCatalog, EngineInfo, ProviderSection } from "@/lib/ipc";
import { ipc } from "@/lib/ipc";
import "@/lib/i18n";
import { notifyCliConfigChanged, PSEUDO_LOCAL } from "@/features/settings/providers";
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
  vi.mocked(ipc.getCliConfig).mockReset();
  vi.mocked(ipc.getAppSettings).mockReset();
  vi.mocked(ipc.listEngineModels).mockReset();
  vi.mocked(ipc.fetchProviderModels).mockReset();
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
  it.each([true, false])("只展示本渠道模型，切回官方配置校验选项（权威目录=%s）", async (authoritative) => {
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

    await act(async () => latest.refresh());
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
    expect(ipc.listEngineModels).toHaveBeenCalledWith("claude", WS_REMOTE);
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
    await act(async () => { newer.reject(new Error("latest failed")); await refreshB; });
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
    await act(async () => latest.refresh());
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
