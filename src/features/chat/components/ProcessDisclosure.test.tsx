import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import i18n from "@/lib/i18n";
import { useBotStore } from "@/features/bots/bot-store";
import * as clipboard from "@/lib/clipboard";
import { ProcessDisclosure } from "./ProcessDisclosure";
import type { ProcessItem } from "./timeline-rows";
import { StepRow } from "@/components/application/task-list/task-list";
import { findTimelineMatches } from "./timeline-search";
import { useFilesStore } from "@/features/files/store";

// The on-disk fallbacks behind the resolver probe through IPC, which has no
// backend under jsdom. The resolver's own nesting/ambiguity rules live in
// file-link-resolution.test.ts; here we only assert the chip wiring, so the
// resolver is a passthrough that records its arguments.
const resolveMock = vi.hoisted(() => vi.fn(async (path: string, _workspace: string) => path));
vi.mock("@/features/chat/file-link-resolution", () => ({ resolveChatFileLink: resolveMock }));

vi.mock("@/components/application/task-list/task-list", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@/components/application/task-list/task-list")>();
  return { ...actual, StepRow: vi.fn(actual.StepRow) };
});

// jsdom reports a reduced-motion preference, which would make every reveal
// publish its text immediately and hide the pacing under test.
vi.mock("motion/react", async (importOriginal) => ({
  ...(await importOriginal<object>()),
  useReducedMotion: () => false,
}));

const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

let container: HTMLDivElement;
let root: Root;
let seenTools: Set<string>;

beforeEach(async () => {
  // Keep the language-change listener from opening a real IPC connection.
  vi.spyOn(useBotStore.getState(), "refresh").mockResolvedValue(undefined);
  await i18n.changeLanguage("zh");
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  seenTools = new Set();
  vi.mocked(StepRow).mockClear();
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.useRealTimers();
  vi.restoreAllMocks();
  container.remove();
});

const ITEMS: ProcessItem[] = [
  { type: "thinking", text: "先读文件" },
  {
    type: "tool",
    text: "Read",
    path: "src/a.ts",
    args: { file_path: "src/a.ts", offset: 1, limit: 40 },
  },
  { type: "tool", text: "Grep", path: null },
];


async function render(
  items: ProcessItem[] = ITEMS,
  props: {
    autoExpand?: boolean;
    turnLive?: boolean;
    thinkingAutoCollapse?: boolean;
    thinkingDefaultCollapsed?: boolean;
    searchTarget?: { itemIndex: number; requestKey: string };
    answered?: boolean;
    workspacePath?: string;
  } = {},
) {
  await act(async () => {
    root.render(
      <ProcessDisclosure
        items={items}
        autoExpand={props.autoExpand ?? true}
        // Content tests render the live tail; fold tests pass turnLive explicitly.
        turnLive={props.turnLive ?? true}
        answered={props.answered}
        thinkingAutoCollapse={props.thinkingAutoCollapse}
        thinkingDefaultCollapsed={props.thinkingDefaultCollapsed}
        searchTarget={props.searchTarget}
        processId={1}
        seenTools={seenTools}
        workspacePath={props.workspacePath}
      />,
    );
  });
}

function headerExpanded(): boolean {
  return container.querySelector("button[aria-expanded]")?.getAttribute("aria-expanded") === "true";
}

function tools(count: number): ProcessItem[] {
  return Array.from({ length: count }, (_, index) => ({
    type: "tool",
    text: `工具 ${index} 中文 👨‍👩‍👧‍👦`,
    args: { command: `读取 ${index} 🙂` },
    result: `结果 ${index} ✅`,
  }));
}

async function clickButton(label: string) {
  const button = [...container.querySelectorAll<HTMLButtonElement>("button")].find((element) =>
    element.textContent === label || element.getAttribute("aria-label") === label,
  );
  expect(button, label).toBeTruthy();
  await act(async () => button!.click());
}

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

describe("ProcessDisclosure tool args", () => {
  it("hides args until the tool row is expanded", async () => {
    await render();
    expect(container.textContent).toContain("Read");
    expect(container.textContent).toContain("参数");
    expect(container.querySelector("pre")).toBeNull();

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    expect(toggle).toBeTruthy();
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(container.querySelector("pre")?.textContent).toContain("file_path");
    expect(container.querySelector("pre")?.textContent).toContain("src/a.ts");
  });

  it("omits the args toggle when a tool has no payload", async () => {
    await render();
    const toggles = [...container.querySelectorAll("button")].filter((el) =>
      el.getAttribute("aria-label")?.includes("工具参数"),
    );
    expect(toggles).toHaveLength(1);
  });

  it("renders git diff style comparison for Edit tool calls", async () => {
    const editItem: ProcessItem = {
      type: "tool",
      text: "Edit",
      path: "src/utils.ts",
      args: {
        file_path: "src/utils.ts",
        old_string: "const a = 1;",
        new_string: "const a = 2;\nconst b = 3;",
      },
    };
    await render([editItem]);

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    expect(toggle).toBeTruthy();
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).toContain("src/utils.ts");
    expect(container.textContent).toContain("-");
    expect(container.textContent).toContain("const a = 1;");
    expect(container.textContent).toContain("+");
    expect(container.textContent).toContain("const a = 2;");
    expect(container.textContent).toContain("const b = 3;");
  });

  it("renders bash command, tool name and execution result", async () => {
    const bashItem: ProcessItem = {
      type: "tool",
      text: "Bash",
      args: {
        command: "git status",
        description: "Check working tree",
      },
      result: {
        stdout: "On branch main\nnothing to commit",
        stderr: "",
      },
    };
    await render([bashItem]);

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    expect(toggle).toBeTruthy();
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).toContain("Bash");
    expect(container.textContent).toContain("Check working tree");
    expect(container.textContent).toContain("git status");
    expect(container.textContent).toContain("执行结果");

    expect(container.textContent).toContain("On branch main");
  });

  it("caps oversized bash output on expand and reveals full text on demand", async () => {
    const bigOutput = "A".repeat(40_000) + "__TAIL_MARKER__";
    const bashItem: ProcessItem = {
      type: "tool",
      text: "Bash",
      args: { command: "cat huge.log" },
      result: { stdout: bigOutput, stderr: "" },
    };
    await render([bashItem]);

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    expect(toggle).toBeTruthy();
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).not.toContain("__TAIL_MARKER__");
    expect(container.textContent).toContain("已截断显示前");

    const showAll = [...container.querySelectorAll("button")].find((el) =>
      el.textContent?.includes("显示全部"),
    );
    expect(showAll).toBeTruthy();
    await act(async () => {
      showAll!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(container.textContent).toContain("__TAIL_MARKER__");
  });

  it("reuses edit rows without caching another tool's fallback path", async () => {
    const args = { old_string: "before", new_string: "after" };
    await render([
      { type: "tool", text: "Edit", path: "src/first.ts", args },
      { type: "tool", text: "Edit", path: "src/second.ts", args },
    ]);
    await clickButton("展开工具参数");
    await clickButton("展开工具参数");
    const headers = container.querySelectorAll("span.truncate[title]");
    expect(Array.from(headers, el => el.textContent)).toEqual(["src/first.ts", "src/second.ts"]);
  });

  it("copies the full edit and retains leading empty context when expanding", async () => {
    const old_string = "\n" + "行\r\n".repeat(400) + "最后一行";
    const new_string = "🙂\n" + old_string;
    await render([{ type: "tool", text: "Edit", args: { old_string, new_string } }]);
    await clickButton("展开工具参数");
    expect(container.textContent).toContain("+1");
    expect(container.textContent).not.toContain("-1");
    expect(container.textContent).not.toContain("最后一行");
    const copy = vi.spyOn(clipboard, "copyText").mockResolvedValue(true);
    try {
      await clickButton(i18n.t("chat.copy"));
      expect(copy).toHaveBeenCalledExactlyOnceWith(new_string);
    } finally {
      copy.mockRestore();
    }
    await clickButton(i18n.t("chat.toolPayloadShowAll"));
    expect(container.textContent).toContain("最后一行");
    expect(container.textContent).not.toContain("-1");
  });

  it("caps oversized diff previews and expands all lines on click", async () => {
    const content = Array.from({ length: 450 }, (_, i) => `line-${i}`).join("\n");
    const editItem: ProcessItem = {
      type: "tool",
      text: "Write",
      path: "src/big.ts",
      args: { file_path: "src/big.ts", content },
    };
    await render([editItem]);

    const toggle = [...container.querySelectorAll("button")].find((el) =>
      el.getAttribute("aria-label")?.includes("展开工具参数"),
    );
    await act(async () => {
      toggle!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });

    expect(container.textContent).toContain("line-0");
    expect(container.textContent).not.toContain("line-449");
    expect(container.textContent).toContain("已显示前 400 行差异");

    const showAll = [...container.querySelectorAll("button")].find((el) =>
      el.textContent?.includes("显示全部"),
    );
    await act(async () => {
      showAll!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(container.textContent).toContain("line-449");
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
  async function remount(items: ProcessItem[], props: Parameters<typeof render>[1]) {
    await act(async () => root.unmount());
    root = createRoot(container);
    await render(items, props);
  }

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
    // Async act can yield to a real animation frame before the first assertion.
    vi.useFakeTimers();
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

    await act(async () => { await vi.advanceTimersByTimeAsync(600); });
    expect(body()).toBe(opening + burst);
  });

  it("retains the complete revealed thinking prefix beyond 2000 characters", async () => {
    vi.useFakeTimers();
    const long = "开头必须保留 🙂\n" + "句子与代码 `value`。\n".repeat(300);
    await render([{ type: "thinking", text: long, live: true }], { autoExpand: true, turnLive: true });
    const panel = () => container.querySelector<HTMLElement>(".whitespace-pre-wrap")!;
    expect(panel().textContent).toBe(long);
    expect(panel().className).not.toContain("mask-image");

    const next = long + "新到达的思考内容 👨‍👩‍👧‍👦\n";
    await render([{ type: "thinking", text: next, live: true }], { autoExpand: true, turnLive: true });
    expect(panel().textContent).toBe(long);
    await act(async () => { await vi.advanceTimersByTimeAsync(600); });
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

describe("ProcessDisclosure file chips", () => {
  const IMAGE: ProcessItem = {
    type: "tool",
    text: "Read",
    path: "/ws/.tmp-parent-review-snapshot-2024.png",
  };

  it("renders the tool call's file name", async () => {
    await render([IMAGE]);
    expect(container.textContent).toContain(".tmp-parent-review-snapshot-2024.png");
  });

  it("keeps the chip inert without a workspace root", async () => {
    await render([IMAGE]);
    const chips = [...container.querySelectorAll("button")].filter((el) =>
      el.textContent?.includes(".tmp-parent-review-snapshot-2024.png"),
    );
    expect(chips).toHaveLength(0);
  });

  it("opens the target file when the chip is clicked", async () => {
    const openFile = vi.fn(async (_path: string) => {});
    const original = useFilesStore.getState().openFile;
    useFilesStore.setState({ openFile });
    resolveMock.mockClear();
    try {
      await render([IMAGE], { workspacePath: "/ws" });
      const chip = [...container.querySelectorAll<HTMLButtonElement>("button")].find((el) =>
        el.textContent?.includes(".tmp-parent-review-snapshot-2024.png"),
      );
      expect(chip, "file chip as a button").toBeTruthy();
      expect(chip!.getAttribute("title")).toBe("/ws/.tmp-parent-review-snapshot-2024.png");
      await act(async () => chip!.click());
      await vi.waitFor(() => expect(openFile).toHaveBeenCalled());
      // Relative tool paths anchor at the session workspace, and the chip
      // hands the resolver the full path (not the truncated label).
      expect(resolveMock).toHaveBeenCalledWith(
        "/ws/.tmp-parent-review-snapshot-2024.png",
        "/ws",
      );
      expect(openFile.mock.calls[0][0]).toBe("/ws/.tmp-parent-review-snapshot-2024.png");
    } finally {
      useFilesStore.setState({ openFile: original });
    }
  });

  it("resolves a relative tool path against the workspace", async () => {
    const openFile = vi.fn(async (_path: string) => {});
    const original = useFilesStore.getState().openFile;
    useFilesStore.setState({ openFile });
    resolveMock.mockClear();
    resolveMock.mockImplementation(async () => "/ws/shots/a.png");
    try {
      await render([{ type: "tool", text: "Read", path: "shots/a.png" }], {
        workspacePath: "/ws",
      });
      const chip = [...container.querySelectorAll<HTMLButtonElement>("button")].find((el) =>
        el.textContent?.includes("a.png"),
      );
      await act(async () => chip!.click());
      await vi.waitFor(() => expect(openFile).toHaveBeenCalled());
      expect(resolveMock).toHaveBeenCalledWith("shots/a.png", "/ws");
      expect(openFile.mock.calls[0][0]).toBe("/ws/shots/a.png");
    } finally {
      resolveMock.mockReset();
      resolveMock.mockImplementation(async (path: string) => path);
      useFilesStore.setState({ openFile: original });
    }
  });

  it("does not offer a chip for a folder target", async () => {
    await render(
      [{ type: "tool", text: "Grep", path: "/ws/drafts" }],
      { workspacePath: "/ws" },
    );
    expect(container.textContent).toContain("drafts");
    const chips = [...container.querySelectorAll("button")].filter(
      (el) => el.getAttribute("title") === "/ws/drafts",
    );
    expect(chips).toHaveLength(0);
  });

  function chipButton(title: string) {
    return [...container.querySelectorAll<HTMLButtonElement>("button")].find(
      (el) => el.getAttribute("title") === title,
    );
  }

  it("names the chip button as an open action", async () => {
    await render([IMAGE], { workspacePath: "/ws" });
    expect(chipButton(IMAGE.path!)?.getAttribute("aria-label")).toBe(
      "打开 .tmp-parent-review-snapshot-2024.png",
    );
  });

  it.each(["~/notes/todo.md", "../other/a.png"])(
    "offers no button for %s, which the resolver rejects",
    async (path) => {
      await render([{ type: "tool", text: "Read", path }], { workspacePath: "/ws" });
      expect(container.textContent).toContain(path.split("/").pop());
      expect(chipButton(path)).toBeUndefined();
    },
  );

  it("treats a read/edit target as a file even without an extension", async () => {
    await render(
      [
        { type: "tool", text: "Read", path: "/ws/Makefile" },
        { type: "tool", text: "Edit", path: "/ws/Dockerfile" },
      ],
      { workspacePath: "/ws" },
    );
    expect(chipButton("/ws/Makefile")).toBeTruthy();
    expect(chipButton("/ws/Dockerfile")).toBeTruthy();
  });

  it("treats a listing target as a folder even with a dot in its name", async () => {
    await render(
      [
        { type: "tool", text: "LS", path: "/ws/release/v1.2" },
        { type: "tool", text: "Glob", path: "/ws/pkg.old" },
      ],
      { workspacePath: "/ws" },
    );
    expect(container.textContent).toContain("v1.2");
    expect(chipButton("/ws/release/v1.2")).toBeUndefined();
    expect(chipButton("/ws/pkg.old")).toBeUndefined();
  });

  it("keeps settled tool rows memoized across a live thinking flush", async () => {
    const settled: ProcessItem[] = Array.from({ length: 8 }, (_, i) => ({
      type: "tool",
      text: "Read",
      path: `/ws/src/f${i}.ts`,
    }));
    const props = { workspacePath: "/ws", turnLive: true };
    await render([...settled, { type: "thinking", text: "思考", live: true }], props);
    const before = vi.mocked(StepRow).mock.calls.length;
    // The next stream flush: same tool item references, a new thinking item.
    await render([...settled, { type: "thinking", text: "思考中，继续", live: true }], props);
    expect(vi.mocked(StepRow).mock.calls.length - before).toBe(0);
  });
});
