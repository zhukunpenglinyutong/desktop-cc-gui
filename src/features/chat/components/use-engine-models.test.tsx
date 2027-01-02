import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CliConfig, EngineCatalog, EngineInfo, ProviderSection } from "@/lib/ipc";
import { ipc } from "@/lib/ipc";
import "@/lib/i18n";
import i18n from "@/lib/i18n";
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
  vi.mocked(ipc.dshHostStatus).mockReset();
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
      panes[0] = useEngineModels(engines, models, save, {}, "/left");
      panes[1] = useEngineModels(engines, models, save, {}, "/right");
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

  it("手动刷新先返回空目录时，迟到的旧列表和已下架选择都不能回填", async () => {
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
    expect(latest.modelsByEngine.dsh).toEqual([]);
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
    expect(latest.modelsByEngine.dsh.map((m) => m.id)).toEqual(["openrouter/anthropic/claude", "B/claude"]);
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

describe("agy gateway channels", () => {
  const EMPTY_SECTION: ProviderSection = { providers: {}, current: null };
  const agyConfig = (agy: ProviderSection): CliConfig => ({
    claude: EMPTY_SECTION,
    kimi: EMPTY_SECTION,
    grok: EMPTY_SECTION,
    codex: EMPTY_SECTION,
    pi: EMPTY_SECTION,
    omp: EMPTY_SECTION,
    dsh: EMPTY_SECTION,
    agy,
    opencode: EMPTY_SECTION,
    qoder: EMPTY_SECTION,
    "qoder-cn": EMPTY_SECTION,
    minimax: EMPTY_SECTION,
    codebuddy: EMPTY_SECTION,
  });

  it("exposes persisted agy channel models and re-probes on active channel switch", async () => {
    const initial = agyConfig({
      current: "gw-a",
      providers: {
        "gw-a": {
          name: "GW A",
          baseUrl: "https://a.example",
          apiKey: "sk-a",
          wireProtocol: "openai",
          model: "deepseek-r1",
          models: ["deepseek-r1", "claude-sonnet-4-6"],
        },
        "gw-b": {
          name: "GW B",
          baseUrl: "https://b.example",
          apiKey: "sk-b",
          wireProtocol: "genai",
          models: ["gemini-2.5-pro"],
        },
      },
    });
    vi.mocked(ipc.getCliConfig).mockResolvedValue(initial);
    vi.mocked(ipc.listEngineModels)
      .mockResolvedValueOnce({
        authoritative: true,
        models: [{ id: "from-probe-a", name: "From Probe A", provider: "other", contextWindow: null }],
      })
      .mockResolvedValueOnce({
        authoritative: true,
        models: [{ id: "from-probe-b", name: "From Probe B", provider: "google", contextWindow: null }],
      });

    const pinModels = vi.fn(async () => {});
    engines = [engineInfo("agy", true)];
    await render({ models: { agy: "claude-sonnet-4-6" }, pinModels });
    await settle();

    // Persisted channel models appear in the picker and survive authoritative pin checks.
    expect(latest.modelsByEngine.agy.map((m) => m.id)).toEqual([
      "deepseek-r1",
      "claude-sonnet-4-6",
      "from-probe-a",
    ]);
    expect(pinModels).not.toHaveBeenCalled();
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(1);

    // Switching active agy channel triggers CLI_CONFIG_CHANGED_EVENT -> forced re-probe.
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...initial,
      agy: { ...initial.agy, current: "gw-b" },
    });
    await act(async () => {
      window.dispatchEvent(new Event("ccgui:cli-config-changed"));
      await Promise.resolve();
      await Promise.resolve();
    });
    await settle();

    expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
    expect(ipc.listEngineModels).toHaveBeenLastCalledWith("agy", undefined, false, "gw-b");
    expect(latest.modelsByEngine.agy.map((m) => m.id)).toEqual([
      "gemini-2.5-pro",
      "from-probe-b",
      "claude-sonnet-4-6",
    ]);

    // If a subsequent channel switch probe fails, stale catalog models from the
    // previous channel must not linger.
    vi.mocked(ipc.listEngineModels).mockRejectedValueOnce(new Error("offline"));
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...initial,
      agy: { ...initial.agy, current: "__local_settings_json__" },
    });
    await act(async () => {
      window.dispatchEvent(new Event("ccgui:cli-config-changed"));
      await Promise.resolve();
      await Promise.resolve();
    });
    await settle();
    expect(latest.catalogs.agy).toBeUndefined();
  });

  it("keeps remote WSL agy catalog isolated and never pins local channel model before remote resolves", async () => {
    const initial = agyConfig({
      current: "gw-a",
      providers: {
        "gw-a": {
          name: "GW A",
          baseUrl: "https://a.example",
          apiKey: "sk-a",
          model: "local-only-model",
          models: ["local-only-model"],
        },
      },
    });
    const remoteProbe = Promise.withResolvers<EngineCatalog>();
    vi.mocked(ipc.getCliConfig).mockResolvedValue(initial);
    vi.mocked(ipc.listEngineModels).mockReturnValueOnce(remoteProbe.promise);

    const pinModels = vi.fn(async () => {});
    engines = [engineInfo("agy", true)];
    await render({ models: {}, pinModels, workspacePath: WS_REMOTE });
    await settle();
    // Before remote probe resolves, context is unresolved -> must NOT pin local channel model.
    expect(pinModels).not.toHaveBeenCalled();

    await act(async () => {
      remoteProbe.resolve({
        authoritative: true,
        remote: true,
        models: [{ id: "remote-model", name: "Remote", provider: "google", contextWindow: null }],
      });
    });
    await settle();
    expect(pinModels).not.toHaveBeenCalled();
    expect(latest.catalogs.agy?.remote).toBe(true);
    expect(latest.modelsByEngine.agy.map((m) => m.id)).toEqual(["remote-model"]);

    // Switching local agy channel must leave the remote workspace catalog untouched.
    vi.mocked(ipc.getCliConfig).mockResolvedValue({
      ...initial,
      agy: { ...initial.agy, current: "__local_settings_json__" },
    });
    await act(async () => {
      window.dispatchEvent(new Event("ccgui:cli-config-changed"));
      await Promise.resolve();
      await Promise.resolve();
    });
    await settle();

    expect(latest.catalogs.agy?.remote).toBe(true);
    expect(latest.modelsByEngine.agy.map((m) => m.id)).toEqual(["remote-model"]);
  });

  it("isolates per-session agy channel override buckets and does not rewrite global default model", async () => {
    const config = agyConfig({
      current: "gw-a",
      providers: {
        "gw-a": {
          name: "GW A",
          baseUrl: "https://a.example",
          apiKey: "sk-a",
          wireProtocol: "openai",
          models: ["model-a"],
        },
        "gw-b": {
          name: "GW B",
          baseUrl: "https://b.example",
          apiKey: "sk-b",
          wireProtocol: "genai",
          models: ["model-b"],
        },
      },
    });
    vi.mocked(ipc.getCliConfig).mockResolvedValue(config);
    vi.mocked(ipc.listEngineModels)
      .mockResolvedValueOnce({
        authoritative: true,
        models: [{ id: "probe-a", name: "Probe A", provider: "deepseek", contextWindow: null }],
      })
      .mockResolvedValueOnce({
        authoritative: true,
        models: [{ id: "probe-b", name: "Probe B", provider: "google", contextWindow: null }],
      });

    const pinModels = vi.fn(async () => {});
    engines = [engineInfo("agy", true)];
    await render({ models: { agy: "model-a" }, pinModels, providers: { agy: "gw-a" } });
    await settle();
    expect(ipc.listEngineModels).toHaveBeenLastCalledWith("agy", undefined, false, "gw-a");
    expect(latest.modelsByEngine.agy.map((m) => m.id)).toEqual(["model-a", "probe-a"]);

    // Switching this session to channel B probes B in its own bucket, hides A-only models,
    // and never calls pinModels to overwrite global defaultModels.agy.
    await render({ models: { agy: "model-a" }, pinModels, providers: { agy: "gw-b" } });
    await settle();
    expect(ipc.listEngineModels).toHaveBeenLastCalledWith("agy", undefined, false, "gw-b");
    expect(latest.modelsByEngine.agy.map((m) => m.id)).toEqual(["model-b", "probe-b", "model-a"]);
    expect(pinModels).not.toHaveBeenCalled();

    // Switching back to channel A immediately reuses bucket A without an extra probe.
    await render({ models: { agy: "model-a" }, pinModels, providers: { agy: "gw-a" } });
    await settle();
    expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
    expect(latest.modelsByEngine.agy.map((m) => m.id)).toEqual(["model-a", "probe-a"]);
  });

  it("does not auto-pin non-authoritative agy fallback models and scopes models[] to agy only", async () => {
    const config: CliConfig = {
      ...agyConfig({
        current: "gw-a",
        providers: {
          "gw-a": { name: "GW A", baseUrl: "https://a.example", apiKey: "sk-a" },
        },
      }),
      kimi: {
        current: "k",
        providers: {
          k: {
            name: "Kimi",
            baseUrl: "https://api.moonshot.cn/v1",
            apiKey: "sk-k",
            models: ["kimi-should-stay-hidden"],
          },
        },
      },
    };
    vi.mocked(ipc.getCliConfig).mockResolvedValue(config);
    vi.mocked(ipc.listEngineModels).mockImplementation(async (engine) =>
      engine === "agy"
        ? {
            authoritative: false,
            models: [{ id: "gemini-3.8-flash-high", name: "Fallback", provider: "google", contextWindow: null }],
          }
        : { authoritative: false, models: [] },
    );

    const pinModels = vi.fn(async () => {});
    engines = [engineInfo("agy", true), engineInfo("kimi", true)];
    await render({ models: {}, pinModels });
    await settle();

    expect(pinModels).not.toHaveBeenCalled();
    expect(latest.modelsByEngine.kimi.map((m) => m.id)).toEqual([]);
  });

  it("waits for initial cliConfig before probing agy and retries once on invalidated-during-probe", async () => {
    const initialConfig = Promise.withResolvers<CliConfig>();
    const configB = agyConfig({
      current: "gw-b",
      providers: {
        "gw-b": { name: "GW B", baseUrl: "https://b.example", apiKey: "sk-b" },
      },
    });
    vi.mocked(ipc.getCliConfig).mockReturnValueOnce(initialConfig.promise);
    vi.mocked(ipc.listEngineModels)
      .mockRejectedValueOnce(new Error("local catalog for agy was invalidated during probe"))
      .mockResolvedValueOnce({
        authoritative: true,
        models: [{ id: "fresh-b", name: "Fresh B", provider: "google", contextWindow: null }],
      });

    engines = [engineInfo("agy", true)];
    await render({ models: {}, pinModels: noopPin });
    await settle();
    // Before cliConfig lands, agy must not probe with an unknown channel.
    expect(ipc.listEngineModels).not.toHaveBeenCalled();

    await act(async () => {
      initialConfig.resolve(configB);
    });
    await settle();

    expect(ipc.listEngineModels).toHaveBeenCalledTimes(2);
    expect(ipc.listEngineModels).toHaveBeenNthCalledWith(1, "agy", undefined, false, "gw-b");
    expect(ipc.listEngineModels).toHaveBeenNthCalledWith(2, "agy", undefined, false, "gw-b");
    expect(latest.modelsByEngine.agy.map((m) => m.id)).toEqual(["fresh-b"]);
  });
});
