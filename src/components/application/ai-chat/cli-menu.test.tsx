import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import "@/lib/i18n";
import { CliMenu, type EffortLevel } from "./cli-menu";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

const OPTIONS = [
  { id: "claude", label: "Claude Code", available: true },
  { id: "codex", label: "Codex", available: true },
  { id: "omp", label: "OMP", available: true },
];

const MODELS = {
  claude: [{ id: "default", label: "Default" }],
  codex: [{ id: "gpt-6-astra", label: "gpt-6-astra" }],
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
  const [models, setModels] = useState<Record<string, string>>({ codex: "gpt-6-astra" });
  const [efforts, setEfforts] = useState<Record<string, EffortLevel>>({ codex: "high" });
  const [selectedChannels, setSelectedChannels] = useState({ codex: "c1" });
  return (
    <CliMenu
      options={OPTIONS}
      value={engine}
      onChange={setEngine}
      modelsByEngine={MODELS}
      models={models}
      onModelChange={(id, model) => setModels((prev) => ({ ...prev, [id]: model }))}
      efforts={efforts}
      onEffortChange={(id, level) => setEfforts((prev) => ({ ...prev, [id]: level }))}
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

  beforeEach(() => {
    // jsdom has no matchMedia; desktop (no match) is the branch under test.
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: false,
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
    vi.useRealTimers();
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

  const openMenu = async () => {
    const chip = container.querySelector<HTMLButtonElement>("button")!;
    await act(async () => {
      chip.focus();
      chip.click();
    });
    return chip;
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

  // jsdom has no PointerEvent. Give each contact a stable identity.
  const pointer = (type: string, pointerId = 1) =>
    Object.assign(new MouseEvent(type, { bubbles: true }), { pointerId });

  // Flush blur separately, before React Aria receives the click.
  const press = (chip: HTMLButtonElement) =>
    act(async () => {
      chip.dispatchEvent(pointer("pointerdown"));
      chip.focus();
    });

  const pressToClose = async () => {
    render("codex");
    const chip = await openMenu();
    expect(document.activeElement).toBe(document.querySelector('[role="dialog"]'));
    await press(chip);
    expect(chip.getAttribute("aria-expanded")).toBe("false");
    return chip;
  };

  const release = (chip: HTMLButtonElement) =>
    act(async () => {
      chip.dispatchEvent(pointer("pointerup"));
      chip.click();
    });

  it("连续点击底部模型入口时，每次按下和松开只切换一次", async () => {
    render("codex");
    const chip = container.querySelector<HTMLButtonElement>("button")!;
    const label = chip.getAttribute("aria-label");
    expect(label).toBe("Codex CLI / gpt-6-astra · high");
    for (const open of [true, false, true, false]) {
      await press(chip);
      await release(chip);
      expect(chip.getAttribute("aria-expanded")).toBe(String(open));
      if (open) expect(document.activeElement).toBe(document.querySelector('[role="dialog"]'));
      expect(document.querySelectorAll("[data-engine-flyout]")).toHaveLength(open ? 1 : 0);
      expect(chip.getAttribute("aria-label")).toBe(label);
    }
  });

  it.each(["Escape", "Shift", "Tab", "ArrowDown"])("按住入口时按 %s，松手后菜单保持关闭", async (key) => {
    const chip = await pressToClose();
    await act(async () => {
      chip.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
      if (key === "Tab") container.appendChild(document.createElement("button")).focus();
    });
    await release(chip);
    expect(chip.getAttribute("aria-expanded")).toBe("false");
  });

  it("另一根手指在外部点按或取消，不干扰入口上尚未松开的指针", async () => {
    const chip = await pressToClose();
    await act(async () => {
      document.body.dispatchEvent(pointer("pointerdown", 2));
      document.body.dispatchEvent(pointer("pointercancel", 2));
      document.body.dispatchEvent(pointer("pointerdown", 3));
      document.body.dispatchEvent(pointer("pointerup", 3));
      document.body.click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    await release(chip);
    expect(chip.getAttribute("aria-expanded")).toBe("false");
    await click(chip);
    expect(chip.getAttribute("aria-expanded")).toBe("true");
  });

  it("收起动画中重开时焦点回到复用的菜单，Esc 能关闭它", async () => {
    vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
    render("codex");
    const chip = await openMenu();
    // Finish the first mount's autofocus, then reopen before another frame.
    act(() => { vi.advanceTimersToNextFrame(); });
    const dialog = document.querySelector<HTMLElement>('[role="dialog"]')!;
    expect(document.activeElement).toBe(dialog);
    // Keep React Aria's exit transition pending across the second open.
    const { promise: finished, resolve } = Promise.withResolvers<void>();
    Object.defineProperty(dialog.closest("[data-trigger]")!, "getAnimations", {
      value: () => [{ finished }],
    });
    await press(chip);
    await release(chip);
    expect(chip.getAttribute("aria-expanded")).toBe("false");
    expect(dialog.closest("[data-exiting]")).not.toBeNull();
    expect(document.activeElement).toBe(chip);
    await press(chip);
    await release(chip);
    expect(chip.getAttribute("aria-expanded")).toBe("true");
    await act(async () => resolve());
    expect(document.activeElement).toBe(dialog);
    await act(async () => {
      document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(chip.getAttribute("aria-expanded")).toBe("false");
  });

  it("触屏松开后延迟到达的点击不会重新展开菜单", async () => {
    render("codex");
    const chip = await openMenu();
    await act(async () => {
      chip.dispatchEvent(pointer("pointerdown"));
      chip.dispatchEvent(pointer("pointerup"));
      chip.focus();
    });
    expect(chip.getAttribute("aria-expanded")).toBe("false");
    // Taps can deliver the compatibility click in a later task.
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });
    await click(chip);
    expect(chip.getAttribute("aria-expanded")).toBe("false");
    await click(chip);
    expect(chip.getAttribute("aria-expanded")).toBe("true");
  });

  it.each(["pointercancel", "pointerup"])("取消或拖出松开（%s）后不拦截下一次打开", async (type) => {
    const chip = await pressToClose();
    await act(async () => {
      document.body.dispatchEvent(pointer(type));
      chip.click();
    });
    expect(chip.getAttribute("aria-expanded")).toBe("true");
    expect(flyoutTitle()).toContain("Codex");
  });

  it.each(["Enter", " "])("松开后未产生点击，仍能通过键盘 %s 打开", async (key) => {
    const chip = await pressToClose();
    await act(async () => {
      chip.dispatchEvent(pointer("pointerup"));
      chip.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
      chip.dispatchEvent(new KeyboardEvent("keyup", { key, bubbles: true }));
    });
    expect(chip.getAttribute("aria-expanded")).toBe("true");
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
    await click(engineRow("Codex")!);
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
    await click(engineRow("Codex")!);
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
    await click(engineRow("Codex")!);
    expect(flyoutTitle()).toBe("Codex CLI 引擎");

    // Dwelling on a row past the intent delay pre-opens its flyout.
    await enter(engineRow("Claude")!);
    await settleHover();
    expect(flyoutTitle()).toBe("Claude Code 引擎");
  });

  it("面板搜索框输入期间悬停不换面板", async () => {
    render();
    await openMenu();
    await click(engineRow("Codex")!);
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

  it("点击引擎行切换面板", async () => {
    render();
    await openMenu();
    await click(engineRow("Codex")!);
    expect(flyoutTitle()).toBe("Codex CLI 引擎");

    await click(engineRow("Claude")!);
    expect(flyoutTitle()).toBe("Claude Code 引擎");
  });
});
