import { container, remount, seenTools, ITEMS, render, headerExpanded, tools, clickButton } from "./process-disclosure-fixture";
import { act } from "react";
import { describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import type { ProcessItem } from "./timeline-rows";
import { StepRow } from "@/components/application/task-list/task-list";
import { findTimelineMatches } from "./timeline-search";

describe("thinking collapsed by default", () => {
  const enabled = { thinkingDefaultCollapsed: true, thinkingAutoCollapse: false };

  it("starts folded, preserves manual opening through streaming and appended tools, and folds new thinking", async () => {
    const current: ProcessItem = { type: "thinking", text: "first thought", live: true };
    await render([current], enabled);
    expect(headerExpanded()).toBe(false);
    expect(container.textContent).not.toContain("first thought");
    await clickButton(i18n.t("chat.thinkingProcess"));
    expect(headerExpanded()).toBe(true);

    const settled: ProcessItem = { ...current, live: false, text: "first thought continued" };
    await render([settled, ITEMS[1], { type: "thinking", text: "next thought", live: true }], enabled);
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("first thought continued");
    expect(container.textContent).toContain("src/a.ts".split("/").at(-1));
    expect(container.textContent).not.toContain("next thought");
  });

  it("keeps tools visible when a standalone thinking block was left folded", async () => {
    await render([ITEMS[0]], enabled);
    expect(headerExpanded()).toBe(false);
    await render(ITEMS, enabled);
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).not.toContain("先读文件");
    expect(container.textContent).toContain("a.ts");
    await clickButton(i18n.t("chat.thinkingProcess"));
    expect(container.textContent).toContain("先读文件");
    await clickButton(i18n.t("chat.thinkingProcess"));
    expect(container.textContent).not.toContain("先读文件");
    await render([...ITEMS, { type: "thinking", text: "more", live: true }], enabled);
    expect(container.textContent).not.toContain("先读文件");
    expect(container.textContent).not.toContain("more");
  });

  it("folds historical thinking even with end folding disabled and opens a search hit", async () => {
    await render([ITEMS[0]], { ...enabled, turnLive: false });
    expect(headerExpanded()).toBe(false);
    await render([ITEMS[0]], { ...enabled, turnLive: false, searchTarget: { itemIndex: 0, requestKey: "1" } });
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("先读文件");
  });

  it("keeps existing end-of-turn group folding", async () => {
    const prefs = { thinkingDefaultCollapsed: true };
    await render(ITEMS, prefs);
    expect(headerExpanded()).toBe(true);
    await render(ITEMS, { ...prefs, answered: true });
    expect(headerExpanded()).toBe(false);
  });

  it.each(["answer", "stop"])("does not pin the group after reopening and closing a lone thought before %s", async (end) => {
    const prefs = { thinkingDefaultCollapsed: true };
    await render([ITEMS[0]], prefs);
    await clickButton(i18n.t("chat.thinkingProcess"));
    await clickButton(i18n.t("chat.thinkingProcess"));
    await render(ITEMS, prefs);
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).not.toContain("先读文件");
    expect(container.textContent).toContain("a.ts");
    await render(ITEMS, { ...prefs, turnLive: end === "answer", answered: end === "answer" });
    expect(headerExpanded()).toBe(false);
  });

  it("keeps a manually closed historical thought closed when the default changes", async () => {
    const history = { turnLive: false, answered: true };
    await render([ITEMS[0]], { ...history, thinkingDefaultCollapsed: true });
    await clickButton(i18n.t("chat.thinkingProcess"));
    expect(headerExpanded()).toBe(true);
    await clickButton(i18n.t("chat.thinkingProcess"));
    await render([ITEMS[0]], history);
    expect(headerExpanded()).toBe(false);
    await clickButton(i18n.t("chat.thinkingProcess"));
    expect(headerExpanded()).toBe(true);
  });

  it("keeps the selected thinking text when the first tool arrives", async () => {
    await render([{ ...ITEMS[0], live: true }], enabled);
    await clickButton(i18n.t("chat.thinkingProcess"));
    const text = container.querySelector(".whitespace-pre-wrap")!.firstChild!;
    const selection = window.getSelection()!;
    const range = new Range();
    range.setStart(text, 1);
    range.setEnd(text, 4);
    selection.removeAllRanges();
    selection.addRange(range);
    try {
      expect(selection.toString()).toBe("读文件");
      await render(ITEMS, enabled);
      expect(selection.toString()).toBe("读文件");
      expect(container.textContent).toContain("a.ts");
    } finally {
      selection.removeAllRanges();
    }
  });
});

describe("ProcessDisclosure bounded history", () => {
  it.each([120, 500])("mounts at most 40 of %i tools and visits every history page", async (count) => {
    const items = tools(count);
    await render(items);
    expect(vi.mocked(StepRow).mock.calls.length).toBeLessThanOrEqual(40);
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
    expect(container.textContent).toContain(items[count - 1].text);
    const visited = new Set<string>();
    for (let page = Math.ceil(count / 40) - 1; page >= 0; page--) {
      expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
      for (const item of items) {
        if (container.textContent!.includes(item.text)) visited.add(item.text);
      }
      if (page > 0) await clickButton(i18n.t("chat.processPreviousPage"));
    }
    expect(visited.size).toBe(count);
    await clickButton("展开工具参数");
    expect(container.textContent).toContain("读取 0 🙂");
    expect(container.textContent).toContain("结果 0 ✅");
    await clickButton(i18n.t("chat.processNextPage"));
    expect(container.textContent).toContain(items[40].text);
    expect(container.textContent).not.toContain("读取 0 🙂");
    await clickButton(i18n.t("chat.processLatestPage"));
    expect(container.textContent).toContain(items[count - 1].text);
    expect(vi.mocked(StepRow).mock.calls.every(([props]) => props.reduce)).toBe(true);
  });

  it("bounds mixed thinking/tool sections across the whole disclosure", async () => {
    const items = tools(120).flatMap((tool, index): ProcessItem[] => [
      { type: "thinking", text: `完整思考 ${index} 中文🙂` }, tool,
    ]);
    await render(items);
    expect(container.querySelectorAll("li").length).toBe(20);
    expect(container.querySelectorAll(".whitespace-pre-wrap").length).toBe(20);
    expect(container.textContent).toContain("完整思考 119 中文🙂");
  });

  it("keeps whole-group search matches while only the selected page has DOM text", async () => {
    const items = tools(120);
    await render(items);
    const rows = [{ kind: "process" as const, firstSeq: 1, lastSeq: items.length, items }];
    expect(findTimelineMatches(rows, "中文")).toHaveLength(120);
    const toolMatches = findTimelineMatches(rows, items[0].text);
    expect(toolMatches).toHaveLength(1);
    expect(toolMatches[0].rowIndex).toBe(0);
    expect(container.textContent).not.toContain(items[0].text);
    await clickButton(i18n.t("chat.processPreviousPage"));
    await clickButton(i18n.t("chat.processPreviousPage"));
    expect(container.textContent).toContain(items[0].text);
  });

  it("keeps historical pages stable during arrivals and resumes latest explicitly", async () => {
    await render(tools(120));
    await clickButton(i18n.t("chat.processPreviousPage"));
    const row = container.querySelector("li");
    await clickButton("展开工具参数");
    await render(tools(500));
    expect(container.querySelector("li")).toBe(row);
    expect(container.textContent).toContain("读取 40 🙂");
    expect(container.textContent).not.toContain("工具 499 中文");
    await clickButton(i18n.t("chat.processLatestPage"));
    await render(tools(501));
    expect(container.textContent).toContain("工具 500 中文 👨‍👩‍👧‍👦");
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
  });

  it("suppresses bulk entrances but keeps a single new tool entrance", async () => {
    const items = tools(5);
    await render(items.slice(0, 1));
    expect(vi.mocked(StepRow).mock.calls.at(-1)![0].reduce).toBe(false);
    vi.mocked(StepRow).mockClear();
    await render(items.slice(0, 4));
    const arrivals = vi.mocked(StepRow).mock.calls.filter(([props]) => props.step.label !== items[0].text);
    expect(arrivals).toHaveLength(3);
    expect(arrivals.every(([props]) => props.reduce)).toBe(true);
    expect(container.querySelector(".grid")!.className).not.toContain("transition-[grid-template-rows]");
    vi.mocked(StepRow).mockClear();
    await render(items);
    expect(vi.mocked(StepRow).mock.calls.at(-1)![0].reduce).toBe(false);
  });

  it("unmounts large histories on collapse and keeps reopening bounded", async () => {
    await render(tools(500), { autoExpand: false });
    expect(container.querySelectorAll("li")).toHaveLength(0);
    await act(async () => container.querySelector<HTMLButtonElement>("button")!.click());
    expect(container.querySelectorAll("li").length).toBeGreaterThan(0);
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
    expect(container.querySelector(".grid")!.className).not.toContain("transition-[grid-template-rows]");
    await act(async () => container.querySelector<HTMLButtonElement>("button")!.click());
    expect(container.querySelectorAll("li")).toHaveLength(0);
    await act(async () => container.querySelector<HTMLButtonElement>("button")!.click());
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
  });

  it("follows page boundaries without replaying original-index tool entrances", async () => {
    const items = tools(121);
    await render(items.slice(0, 120));
    expect(seenTools.size).toBe(120);
    expect(seenTools.has("1:119")).toBe(true);
    await render(items);
    expect(container.querySelectorAll("li")).toHaveLength(1);
    expect(container.textContent).toContain(items[120].text);
    await clickButton(i18n.t("chat.processPreviousPage"));
    expect(container.querySelectorAll("li")).toHaveLength(40);
    expect(container.textContent).toContain(items[80].text);
    expect(vi.mocked(StepRow).mock.calls.every(([props]) => props.reduce)).toBe(true);
  });

  it("preserves large-group thinking auto-collapse and a manual override", async () => {
    const items = tools(120);
    const text = "中文与 emoji 👨‍👩‍👧‍👦\n".repeat(300);
    await render([...items, { type: "thinking", text, live: true }], { turnLive: true });
    expect(container.querySelector(".whitespace-pre-wrap")!.textContent).toBe(text);
    await render([...items, { type: "thinking", text }], { turnLive: true, answered: true });
    expect(headerExpanded()).toBe(false);
    expect(container.querySelector(".whitespace-pre-wrap")).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>("button")!.click());
    expect(container.querySelector(".whitespace-pre-wrap")!.textContent).toBe(text);
    await render([...items, { type: "thinking", text, live: true }], { turnLive: true, answered: true });
    await render([...items, { type: "thinking", text }], { turnLive: false, answered: true });
    expect(headerExpanded()).toBe(true);
  });
});

describe("ProcessDisclosure tool-only expansion", () => {
  it("keeps tools visible while running and folds when the answer starts", async () => {
    const items = tools(10);
    await render(items, { turnLive: true });
    expect(headerExpanded()).toBe(true);
    items.push(...tools(1));
    await render([...items], { turnLive: true });
    expect(headerExpanded()).toBe(true);
    await render(items, { turnLive: true, answered: true });
    expect(headerExpanded()).toBe(false);
    await render(items, { turnLive: false, answered: true });
    expect(headerExpanded()).toBe(false);
    await act(async () => container.querySelector<HTMLButtonElement>("button[aria-expanded]")!.click());
    expect(headerExpanded()).toBe(true);
  });

  it("folds tools when the turn ends without answer text", async () => {
    const items = tools(10);
    await render(items, { turnLive: true });
    await render(items, { turnLive: false });
    expect(headerExpanded()).toBe(false);
  });

  it("keeps tools expanded when automatic collapse is disabled", async () => {
    const items = tools(10);
    await render(items, { turnLive: true, thinkingAutoCollapse: false });
    await render(items, { turnLive: true, answered: true, thinkingAutoCollapse: false });
    expect(headerExpanded()).toBe(true);
    await render(items, { turnLive: false, answered: true, thinkingAutoCollapse: false });
    expect(headerExpanded()).toBe(true);
  });

  it.each([false, true])("preserves the user's expanded choice: %s", async (expanded) => {
    const items = tools(10);
    await render(items, { turnLive: true });
    await act(async () => container.querySelector<HTMLButtonElement>("button[aria-expanded]")!.click());
    if (expanded) {
      await act(async () => container.querySelector<HTMLButtonElement>("button[aria-expanded]")!.click());
    }
    await render(items, { turnLive: true, answered: true });
    expect(headerExpanded()).toBe(expanded);
    await render(items, { turnLive: false, answered: true });
    expect(headerExpanded()).toBe(expanded);
  });
});

describe("ProcessDisclosure remount", () => {
  it("comes back folded once its answer started or its turn settled", async () => {
    // Virtualized scroll, keep-alive eviction, or a reveal after the turn
    // finished in the background all mount the row fresh.
    for (const items of [tools(3), [{ type: "thinking", text: "先分析需求" } as ProcessItem]]) {
      await remount(items, { turnLive: true, answered: true });
      expect(headerExpanded()).toBe(false);
      await remount(items, { turnLive: false });
      expect(headerExpanded()).toBe(false);
    }
  });

  it("comes back open while it is the running tail or auto-collapse is off", async () => {
    await remount(tools(3), { turnLive: true });
    expect(headerExpanded()).toBe(true);
    await remount(tools(3), { turnLive: false, answered: true, thinkingAutoCollapse: false });
    expect(headerExpanded()).toBe(true);
  });
});

describe("ProcessDisclosure thinking expansion", () => {
  it("keeps a running thinking process expanded until the answer starts", async () => {
    await render([{ type: "thinking", text: "先分析需求", live: true }], { turnLive: true });
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("先分析需求");

    // Thinking settles as a tool starts, but the run is still going: stay open.
    await render([{ type: "thinking", text: "先分析需求" }], { turnLive: true });
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("先分析需求");

    // Assistant text starts after the run: now it may fold.
    await render([{ type: "thinking", text: "先分析需求" }], { turnLive: true, answered: true });
    expect(headerExpanded()).toBe(false);
  });

  it("folds a settled thinking run when the turn ends with no answer text", async () => {
    await render([{ type: "thinking", text: "先分析需求", live: true }], { turnLive: true });
    await render([{ type: "thinking", text: "先分析需求" }], { turnLive: true });
    expect(headerExpanded()).toBe(true);

    await render([{ type: "thinking", text: "先分析需求" }], { turnLive: false });
    expect(headerExpanded()).toBe(false);
  });

  it("stays open through thinking resume and folds once, when text follows the run", async () => {
    await render([{ type: "thinking", text: "先分析需求", live: true }], { turnLive: true });
    expect(headerExpanded()).toBe(true);

    // A thinking block ended at the tool boundary; keep the run visible.
    await render([{ type: "thinking", text: "先分析需求" }], { turnLive: true });
    expect(headerExpanded()).toBe(true);

    // Reasoning resumes after the tool call: still open.
    const withResumed: ProcessItem[] = [
      { type: "thinking", text: "先分析需求" },
      { type: "tool", text: "Read" },
      { type: "thinking", text: "再检查一下", live: true },
    ];
    await render(withResumed, { turnLive: true });
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("再检查一下");

    // Answer text begins after the run: fold once.
    await render(
      withResumed.map((item) => ({ ...item, live: false })),
      { turnLive: true, answered: true },
    );
    expect(headerExpanded()).toBe(false);

    // Later thinking in the same run does not reopen a run that has text.
    await render(withResumed, { turnLive: true, answered: true });
    expect(headerExpanded()).toBe(false);

    // A deliberate click still opens the whole run.
    await act(async () => {
      container.querySelector<HTMLButtonElement>("button[aria-expanded]")!.click();
    });
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("先分析需求");
    expect(container.textContent).toContain("再检查一下");
  });

  it("folds a run when a newer process run takes over", async () => {
    await render([{ type: "thinking", text: "先分析需求", live: true }], { turnLive: true });
    expect(headerExpanded()).toBe(true);

    await render([{ type: "thinking", text: "先分析需求", live: true }], {
      turnLive: true,
      autoExpand: false,
    });
    expect(headerExpanded()).toBe(false);
  });

  it("keeps thinking expanded after the stream settles when auto-collapse is off", async () => {
    await render([{ type: "thinking", text: "先分析需求", live: true }], {
      turnLive: true,
      thinkingAutoCollapse: false,
    });
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("先分析需求");

    await render([{ type: "thinking", text: "先分析需求" }], {
      turnLive: true,
      thinkingAutoCollapse: false,
    });
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("先分析需求");

    await render([{ type: "thinking", text: "先分析需求" }], {
      turnLive: false,
      answered: true,
      thinkingAutoCollapse: false,
    });
    expect(headerExpanded()).toBe(true);
    expect(container.textContent).toContain("先分析需求");
  });

  it("paces a live thinking burst instead of landing it whole", async () => {
    const opening = "先读文件";
    await render([{ type: "thinking", text: opening, live: true }], { autoExpand: true, turnLive: true });
    const body = () => container.querySelector(".whitespace-pre-wrap")?.textContent ?? "";
    // Mount shows what had already arrived — history must never animate in.
    expect(body()).toBe(opening);

    // One provider burst (OMP writes ~100 characters every ~144ms at
    // 200 tok/s) must not appear in a single commit. The reveal is a layout
    // effect, so this is deterministic: no frame has run yet.
    const burst = "汉".repeat(100);
    await render([{ type: "thinking", text: opening + burst, live: true }], { autoExpand: true, turnLive: true });
    expect(body()).toBe(opening);

    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 600)); });
    expect(body()).toBe(opening + burst);
  });

  it("retains the complete revealed thinking prefix beyond 2000 characters", async () => {
    const long = "开头必须保留 🙂\n" + "句子与代码 `value`。\n".repeat(300);
    await render([{ type: "thinking", text: long, live: true }], { autoExpand: true, turnLive: true });
    const panel = () => container.querySelector<HTMLElement>(".whitespace-pre-wrap")!;
    expect(panel().textContent).toBe(long);
    expect(panel().className).not.toContain("mask-image");

    const next = long + "新到达的思考内容 👨‍👩‍👧‍👦\n";
    await render([{ type: "thinking", text: next, live: true }], { autoExpand: true, turnLive: true });
    expect(panel().textContent).toBe(long);
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 600)); });
    expect(panel().textContent).toBe(next);

    await render([{ type: "thinking", text: next }], { autoExpand: true, turnLive: true });
    expect(panel().textContent).toBe(next);
    expect(panel().className).not.toContain("mask-image");
  });

  it("clips height when folding instead of fading a scaled ghost", async () => {
    await render([{ type: "thinking", text: "先分析需求" }], { autoExpand: true });
    expect(headerExpanded()).toBe(true);

    const header = container.querySelector("button[aria-expanded]");
    await act(async () => {
      header!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    const panel = [...container.querySelectorAll<HTMLElement>("[aria-hidden]")].find((el) =>
      (el.getAttribute("class") ?? "").includes("grid-rows-"),
    );
    expect(panel).toBeTruthy();
    expect(panel!.className).toContain("grid-rows-[0fr]");
    expect(panel!.className).not.toMatch(/opacity-0/);
    expect(panel!.style.transform).toBe("");
    expect(container.textContent).toContain("先分析需求");
  });

  it("still lets the user collapse thinking after it settles", async () => {
    await render([{ type: "thinking", text: "先分析需求", live: true }], {
      turnLive: true,
      thinkingAutoCollapse: false,
    });
    await render([{ type: "thinking", text: "先分析需求" }], {
      turnLive: true,
      thinkingAutoCollapse: false,
    });

    const header = container.querySelector("button[aria-expanded]");
    expect(header).toBeTruthy();
    await act(async () => {
      header!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(headerExpanded()).toBe(false);
  });
});

describe("ProcessDisclosure commentary", () => {
  it("copies the original Markdown from an expanded commentary item", async () => {
    const markdown = "先核查 **工作区**\n\n- `配置文件`\n- [文档](https://example.com/docs)";
    const writeText = vi.fn(async () => {});
    const previousClipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard");
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });

    try {
      await render([{ type: "commentary", text: markdown }], { turnLive: false, answered: true });
      expect(headerExpanded()).toBe(false);
      await act(async () => container.querySelector<HTMLButtonElement>("button[aria-expanded]")!.click());
      expect(headerExpanded()).toBe(true);

      const copyButton = container.querySelector<HTMLButtonElement>(`button[aria-label="${i18n.t("chat.copy")}"]`);
      expect(copyButton).toBeTruthy();
      await act(async () => copyButton!.click());
      expect(writeText).toHaveBeenCalledTimes(1);
      expect(writeText).toHaveBeenCalledWith(markdown);
    } finally {
      if (previousClipboard) Object.defineProperty(navigator, "clipboard", previousClipboard);
      else Reflect.deleteProperty(navigator, "clipboard");
    }
  });
});
