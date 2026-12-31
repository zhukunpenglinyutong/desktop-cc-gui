import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { MOBILE_MEDIA } from "@/hooks/use-media-query";
import { CliMenu } from "./cli-menu";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const OPTIONS = [
  { id: "claude", label: "Claude Code", available: true },
  { id: "codex", label: "Codex", available: true },
  { id: "omp", label: "OMP", available: true },
  { id: "dsh", label: "DeepSeek Harness", available: true },
  { id: "empty", label: "Empty", available: true },
  { id: "disabled", label: "Disabled", disabled: true },
];

const MODELS = {
  claude: [{ id: "default", label: "Default" }],
  codex: [{ id: "default", label: "Default" }, { id: "gpt-6-astra", label: "gpt-6-astra" }],
  dsh: [{ id: "flash", label: "DeepSeek Flash" }],
  omp: [{ id: "openai/gpt-5", label: "gpt-5" }],
};

const CHANNELS = {
  codex: [
    { id: "c1", label: "codex-one" },
    { id: "c2", label: "codex-two" },
  ],
};

function Harness({ initialEngine = "claude" }: { initialEngine?: string }) {
  const [engine, setEngine] = useState(initialEngine);
  const [models, setModels] = useState({ codex: "gpt-6-astra", dsh: "flash" });
  const [selectedChannels, setSelectedChannels] = useState({ codex: "c1" });
  return (
    <CliMenu
      options={OPTIONS}
      value={engine}
      onChange={setEngine}
      modelsByEngine={MODELS}
      models={models}
      onModelChange={(id, model) => setModels((prev) => ({ ...prev, [id]: model }))}
      efforts={{ codex: "max", dsh: "medium" }}
      onEffortChange={() => {}}
      channelsByEngine={CHANNELS}
      selectedChannels={selectedChannels}
      onChannelChange={(engine, id) => {
        setSelectedChannels((channels) => ({ ...channels, [engine]: id }));
      }}
      ompServiceTier={null}
      onOmpServiceTierChange={async () => {}}
      codexServiceTier={null}
      onCodexServiceTierChange={async () => {}}
    />
  );
}

describe("CliMenu flyout switching", () => {
  let container: HTMLDivElement;
  let root: Root;
  let mobile: boolean;

  beforeEach(() => {
    mobile = false;
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: mobile && query === MOBILE_MEDIA,
      media: query,
      onchange: null,
      addEventListener: () => {},
      removeEventListener: () => {},
      addListener: () => {},
      removeListener: () => {},
      dispatchEvent: () => false,
    }));
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  const render = (initialEngine?: string) =>
    act(() => {
      root.render(<Harness initialEngine={initialEngine} />);
    });

  /** The flyout is the panel carrying the engine header. */
  const flyoutTitle = () =>
    [...document.querySelectorAll("span")]
      .map((span) => span.textContent ?? "")
      .find((text) => text.endsWith("引擎")) ?? null;

  /** Engine rows live in the popover's dialog; the composer chip is a button
   *  too and shares the engine's display name, so scope the lookup. */
  const engineRow = (label: string) => {
    const dialog = document.querySelector('[role="dialog"]');
    return (
      [...(dialog?.querySelectorAll("button") ?? [])].find((button) =>
        button.textContent?.trim().startsWith(label),
      ) ?? null
    );
  };

  const chipLabel = () => container.querySelector("button")?.getAttribute("aria-label");
  const previewButton = (name: string) =>
    document.querySelector<HTMLButtonElement>(`button[aria-label="查看 ${name} 的模型"]`)!;

  const openMenu = async () => {
    const chip = container.querySelector<HTMLButtonElement>("button")!;
    await act(async () => {
      chip.click();
    });
  };

  const enter = async (element: Element) => {
    await act(async () => {
      element.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
    });
  };
  const leave = async (element: Element) => {
    await act(async () => {
      element.dispatchEvent(new MouseEvent("mouseout", { bubbles: true }));
    });
  };
  /** Let the hover-intent timer (and then some) elapse. */
  const settleHover = async () => {
    const { promise, resolve } = Promise.withResolvers<void>();
    setTimeout(resolve, 400);
    await act(async () => {
      await promise;
    });
  };

  const click = async (element: Element) => {
    await act(async () => {
      (element as HTMLElement).click();
    });
  };

  it("底部入口提示保留完整模型名称和不同的模型 ID", async () => {
    act(() => root.render(
      <CliMenu
        options={OPTIONS} value="claude" onChange={() => {}}
        modelsByEngine={{ claude: [{ id: "relay/deepseek-v4.1-flash", label: "deepseek-v4.1-flash" }] }}
        models={{ claude: "relay/deepseek-v4.1-flash" }} onModelChange={() => {}}
        efforts={{}} onEffortChange={() => {}}
        ompServiceTier={null} onOmpServiceTierChange={async () => {}}
        codexServiceTier={null} onCodexServiceTierChange={async () => {}}
      />,
    ));
    const chip = container.querySelector("button")!;
    await act(async () => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
      chip.focus();
    });
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 600)); });
    const tooltip = document.querySelector('[role="tooltip"]');
    expect(tooltip?.textContent).toContain("Claude Code / deepseek-v4.1-flash");
    expect(tooltip?.textContent).toContain("relay/deepseek-v4.1-flash");
  });

  it("点击菜单外关闭后清空模型搜索", async () => {
    render();
    await openMenu();
    const search = () =>
      document.querySelector<HTMLInputElement>('[data-engine-flyout] input:not([type="range"])')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(search(), "gpt");
      search().dispatchEvent(new Event("input", { bubbles: true }));
    });
    expect(search().value).toBe("gpt");
    // 外部点击走 close()，不经过 onOpenChange。
    await act(async () => {
      document.body.dispatchEvent(new Event("pointerdown", { bubbles: true }));
    });
    expect(document.querySelector("[data-engine-flyout]")).toBeNull();
    await openMenu();
    expect(search().value).toBe("");
  });

  it("切换 Codex 渠道后保留面板并将焦点交回渠道按钮", async () => {
    render("codex");
    await openMenu();
    await click(previewButton("Codex CLI"));
    const trigger = document.querySelector<HTMLButtonElement>(
      "[data-engine-flyout] button[aria-expanded]",
    )!;
    await click(trigger);
    const list = document.getElementById(trigger.getAttribute("aria-controls")!)!;
    const row = [...list.querySelectorAll<HTMLButtonElement>('[role="radio"]')].find(
      (button) => button.textContent?.trim() === "codex-two",
    )!;

    // A real pointer/keyboard activation focuses the row before selecting it.
    // A bare .click() misses the focus loss when the dropdown unmounts it.
    await act(async () => {
      row.focus();
      row.click();
    });

    expect(trigger.getAttribute("aria-expanded")).toBe("false");
    expect(trigger.textContent).toContain("codex-two");
    expect(document.activeElement).toBe(trigger);
    expect(flyoutTitle()).toBe("Codex CLI 引擎");
    expect(engineRow("Codex")?.getAttribute("aria-pressed")).toBe("true");
  });

  it("指针掠过引擎行不触发切换", async () => {
    render();
    await openMenu();
    await click(previewButton("Codex CLI"));
    expect(flyoutTitle()).toBe("Codex CLI 引擎");

    // A pointer crossing Claude's row on its way into the panel leaves
    // before the hover-intent delay, so the panel must stay put.
    await enter(engineRow("Claude")!);
    await leave(engineRow("Claude")!);
    await settleHover();
    expect(flyoutTitle()).toBe("Codex CLI 引擎");
  });

  it("悬停停留后打开对应引擎面板", async () => {
    render();
    await openMenu();
    await click(previewButton("Codex CLI"));
    expect(flyoutTitle()).toBe("Codex CLI 引擎");

    // Dwelling on another row previews it without committing the change.
    await enter(engineRow("DeepSeek")!);
    await settleHover();
    expect(flyoutTitle()).toBe("DeepSeek Harness 引擎");
    expect(engineRow("Claude")?.getAttribute("aria-pressed")).toBe("true");
  });

  it("面板搜索框输入期间悬停不换面板", async () => {
    render();
    await openMenu();
    await click(previewButton("Codex CLI"));
    expect(flyoutTitle()).toBe("Codex CLI 引擎");

    // While the user is typing in the panel's search field, a dwelling
    // hover must not yank the panel away; the click path still works.
    const search = document.querySelector<HTMLInputElement>(
      "[data-engine-flyout] input",
    )!;
    await act(async () => {
      search.focus();
    });
    await enter(engineRow("Claude")!);
    await settleHover();
    expect(flyoutTitle()).toBe("Codex CLI 引擎");
  });

  it("点击引擎名立即切换并关闭，往返切换沿用各自的模型和推理档位", async () => {
    render("codex");
    await openMenu();
    await click(engineRow("DeepSeek")!);
    expect(chipLabel()).toBe("DeepSeek Harness / DeepSeek Flash · medium");
    expect(document.querySelector('[role="dialog"]')).toBeNull();

    await openMenu();
    expect(engineRow("DeepSeek")?.getAttribute("aria-pressed")).toBe("true");
    await click(engineRow("Codex")!);
    expect(chipLabel()).toBe("Codex CLI / gpt-6-astra · max");
    expect(flyoutTitle()).toBeNull();
  });

  it("聚焦和点击箭头只预览，选具体模型才切换并保留面板", async () => {
    render();
    await openMenu();
    await act(async () => { engineRow("Codex")!.focus(); });
    expect(flyoutTitle()).toBe("Codex CLI 引擎");
    expect(engineRow("Claude")?.getAttribute("aria-pressed")).toBe("true");
    await click(previewButton("Claude Code"));
    expect(flyoutTitle()).toBe("Claude Code 引擎");
    await click(previewButton("Codex CLI"));
    expect(previewButton("Codex CLI").getAttribute("aria-expanded")).toBe("true");
    expect(engineRow("Codex")?.getAttribute("aria-pressed")).toBe("false");
    await click(document.querySelector('[data-engine-flyout] [role="radio"][aria-checked="false"]')!);
    expect(chipLabel()).toBe("Codex CLI / Default · max");
    expect(flyoutTitle()).toBe("Codex CLI 引擎");
  });

  it("移动端点按引擎行仍先打开模型弹窗", async () => {
    mobile = true;
    render("codex");
    await openMenu();
    expect(previewButton("DeepSeek Harness")).toBeNull();
    await click(engineRow("DeepSeek")!);
    expect(document.querySelector('[role="dialog"]')?.getAttribute("aria-label")).toBe("查看 DeepSeek Harness 的模型");
    expect(chipLabel()).toBe("Codex CLI / gpt-6-astra · max");
  });

  it("禁用引擎不切换，没有模型列表的可用引擎仍可直接选中", async () => {
    render();
    await openMenu();
    await click(engineRow("Disabled")!);
    expect(engineRow("Claude")?.getAttribute("aria-pressed")).toBe("true");
    await click(engineRow("Empty")!);
    expect(chipLabel()).toContain("Empty");
    expect(document.querySelector('[role="dialog"]')).toBeNull();
  });
});
