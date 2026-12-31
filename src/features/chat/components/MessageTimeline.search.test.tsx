import { searchHarness, ResizeObserverStub } from "./timeline-test-harness";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MessageTimeline } from "./MessageTimeline";
import { useChatStore } from "../store";
import type { Message } from "@/lib/ipc";
import { EMPTY_SESSION } from "../store/stream";
import i18n from "@/lib/i18n";

describe("timeline search within bounded process history", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    searchHarness.scrollToIndex.mockClear();
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  async function renderTimeline(extraMatches = false) {
    const messages: Message[] = Array.from({ length: 500 }, (_, index) => ({
      seq: index + 1,
      role: "tool",
      text: `工具 ${index} ${[0, 80, 499].includes(index) ? "目标🙂" : "普通"}${extraMatches && index === 0 ? " 目标🙂" : ""}`,
      ts: null,
    }));
    if (extraMatches) messages.unshift({ seq: 0, role: "user", text: "目标🙂", ts: null });
    await act(async () => {
      root.render(<MessageTimeline session={{ ...EMPTY_SESSION, messages }} streaming={false} onLoadEarlier={() => {}} workspacePath="/ws" />);
    });
  }

  async function click(label: string) {
    const button = [...container.querySelectorAll<HTMLButtonElement>("button")].find((element) => element.getAttribute("aria-label") === label || element.textContent === label);
    expect(button, label).toBeTruthy();
    await act(async () => button!.click());
  }

  async function search(query: string) {
    if (!container.querySelector('[role="search"] input')) await act(async () => searchHarness.handlers.get("chatSearch")!());
    const input = container.querySelector<HTMLInputElement>('[role="search"] input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, query);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  it("reuses virtual measurements while search and rendering see the current reply", async () => {
    const prompt: Message = { seq: 1, role: "user", text: "继续", ts: null };
    async function render(text: string, live: boolean) {
      const messages = [prompt, { seq: 2, role: "assistant", text, ts: null, live }];
      await act(async () => {
        root.render(<MessageTimeline session={{ ...EMPTY_SESSION, messages }} streaming={live} onLoadEarlier={() => {}} workspacePath="/ws" />);
      });
    }
    await render("开头", true);
    const itemKey = searchHarness.itemKey!;
    expect(itemKey(1)).toBe(2);
    await search("新内容");
    searchHarness.scrollToIndex.mockClear();
    await render("开头新内容🙂", true);
    expect(container.textContent).toContain("1/1");
    // The first passive hit must not steal the viewport. Explicit navigation still works.
    expect(searchHarness.scrollToIndex).not.toHaveBeenCalled();
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(searchHarness.scrollToIndex).toHaveBeenCalledWith(1, { align: "auto" });
    expect(searchHarness.itemKey).toBe(itemKey);
    await render("开头新内容🙂新内容", false);
    expect(container.textContent).toContain("1/2");
    expect(container.querySelector(".prose-chat")?.textContent).toContain("开头新内容🙂新内容");
  });

  it("leaves chat search unchanged while the split editor owns the shortcut", async () => {
    await renderTimeline();
    await click("工具调用 500 次");
    container.dataset.fileFocus = "editor";
    await act(async () => searchHarness.handlers.get("chatSearch")!());
    expect(container.querySelector('[role="search"]')).toBeNull();

    container.dataset.fileFocus = "chat";
    await search("目标🙂");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("工具 80 目标🙂");
    expect(container.textContent).toContain("2/3");

    container.dataset.fileFocus = "editor";
    await act(async () => searchHarness.handlers.get("chatSearch")!());
    expect(container.querySelector<HTMLInputElement>('[role="search"] input')?.value).toBe("目标🙂");
    expect(container.textContent).toContain("2/3");
    expect(container.textContent).toContain("工具 80 目标🙂");
  });

  it("opens a manually collapsed group and navigates matches across its pages", async () => {
    await renderTimeline();
    await click("工具调用 500 次");
    await search("目标🙂");
    expect(container.querySelector("button[aria-expanded]")!.getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).toContain("工具 0 目标🙂");
    expect(container.textContent).toContain("1/3");
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("工具 80 目标🙂");
    expect(container.textContent).toContain("2/3");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("工具 499 目标🙂");
    await click(i18n.t("files.editorSearch.previousMatch"));
    expect(container.textContent).toContain("工具 80 目标🙂");
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
  });

  it("reopens the same single hit after a manual collapse and handles a changed query", async () => {
    await renderTimeline();
    await search("工具 80 目标🙂");
    expect(container.textContent).toContain("工具 80 目标🙂");
    await click("工具调用 500 次");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.querySelector("button[aria-expanded]")!.getAttribute("aria-expanded")).toBe("true");
    expect(container.textContent).toContain("工具 80 目标🙂");
    await search("工具 0 目标🙂");
    expect(container.textContent).toContain("工具 0 目标🙂");
    await click(i18n.t("files.editorSearch.close"));
    await search("工具 499 目标🙂");
    expect(container.textContent).toContain("工具 499 目标🙂");
  });

  it("closes the find panel on Escape even when focus is outside it", async () => {
    await renderTimeline();
    await search("目标🙂");
    expect(container.querySelector('[role="search"]')).not.toBeNull();
    await act(async () => {
      window.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
      );
    });
    expect(container.querySelector('[role="search"]')).toBeNull();
  });

  it("maps occurrences rather than item counts after matches in an earlier row", async () => {
    await renderTimeline(true);
    await search("目标🙂");
    expect(container.textContent).toContain("1/5");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("2/5");
    expect(container.textContent).toContain("工具 0 目标🙂 目标🙂");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("3/5");
    expect(container.textContent).toContain("工具 0 目标🙂 目标🙂");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("4/5");
    expect(container.textContent).toContain("工具 80 目标🙂");
    expect(container.querySelectorAll("li").length).toBeLessThanOrEqual(40);
  });
});

describe("timeline search word scrolling", () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(async () => {
    await i18n.changeLanguage("zh");
    searchHarness.scrollMatchIntoView.mockClear();
    class FakeHighlight {
      priority = 0;
      ranges: Range[];
      constructor(...ranges: Range[]) {
        this.ranges = ranges;
      }
    }
    vi.stubGlobal("CSS", { highlights: new Map() });
    vi.stubGlobal("Highlight", FakeHighlight);
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    useChatStore.setState({ thinkingDefaultCollapsed: false });
    vi.unstubAllGlobals();
    vi.stubGlobal("ResizeObserver", ResizeObserverStub);
    vi.stubGlobal("IntersectionObserver", ResizeObserverStub);
  });

  const nextFrames = () => act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 60));
  });

  async function click(label: string) {
    const button = container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
    expect(button, label).toBeTruthy();
    await act(async () => button!.click());
    await nextFrames();
  }

  async function searchProcess(messages: Message[], query: string, regex = false) {
    useChatStore.setState({ thinkingDefaultCollapsed: true });
    await act(async () => {
      root.render(<MessageTimeline session={{ ...EMPTY_SESSION, messages }} streaming={false} onLoadEarlier={() => {}} workspacePath="/ws" />);
    });
    await act(async () => searchHarness.handlers.get("chatSearch")!());
    if (regex) await click(i18n.t("files.editorSearch.regex"));
    const input = container.querySelector<HTMLInputElement>('[role="search"] input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, query);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await nextFrames();
  }

  const currentRange = () => searchHarness.scrollMatchIntoView.mock.calls.at(-1)?.[1] as Range | undefined;

  it("targets the matching thinking text even when a file chip replaces a hidden hit in the DOM count", async () => {
    await searchProcess([
      { seq: 1, role: "tool", text: "Read", path: "src/a.ts", ts: null },
      { seq: 2, role: "thinking", text: "校对 a.ts", ts: null },
      { seq: 3, role: "tool", text: "Read", ts: null },
      { seq: 4, role: "thinking", text: "修改 a.ts", ts: null },
    ], "a.ts");
    expect(container.textContent).toContain("1/2");
    expect(container.textContent).not.toContain("修改 a.ts");
    expect(currentRange()?.startContainer.textContent).toBe("校对 a.ts");
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(currentRange()?.startContainer.textContent).toBe("修改 a.ts");
  });

  it("scrolls to a second occurrence within a thought while another thought is hidden", async () => {
    const prefix = "目标🙂" + "长段落\n".repeat(140);
    await searchProcess([
      { seq: 1, role: "thinking", text: prefix + "目标🙂", ts: null },
      { seq: 2, role: "tool", text: "Read", ts: null },
      { seq: 3, role: "thinking", text: "另一个目标🙂", ts: null },
    ], "目标🙂");
    expect(currentRange()?.startOffset).toBe(0);
    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("2/3");
    expect(currentRange()?.startOffset).toBe(prefix.length);
    expect(currentRange()?.toString()).toBe("目标🙂");
    expect(container.textContent).not.toContain("另一个目标🙂");
  });

  it("reveals and highlights both parts of a match spanning a tool and a thought", async () => {
    await searchProcess([
      { seq: 1, role: "thinking", text: "前段", ts: null },
      { seq: 2, role: "tool", text: "Read", path: "src/a.ts", ts: null },
      { seq: 3, role: "thinking", text: "再做检查", ts: null },
      { seq: 4, role: "thinking", text: "后段", ts: null },
    ], "Read\\s+再做", true);
    expect(container.textContent).toContain("1/1");
    expect(container.textContent).toContain("再做检查");
    expect(container.textContent).not.toContain("前段");
    expect(container.textContent).not.toContain("后段");
    const active = CSS.highlights.get("ccgui-chat-search-current") as unknown as { ranges: Range[] };
    expect(active.ranges.map(String)).toEqual(["Read", "再做"]);
  });

  it("opens the rest of a cross-page match without mounting two pages at once", async () => {
    const messages = Array.from({ length: 42 }, (_, i): Message => ({
      seq: i + 1, role: "thinking", text: `段落${i}`, ts: null,
    }));
    await searchProcess(messages, "段落39\\s+段落40", true);
    expect(container.querySelectorAll("[data-process-item-index]")).toHaveLength(40);
    expect(currentRange()?.toString()).toBe("段落39");
    expect(container.textContent).not.toContain("段落40");
    const nextPage = [...container.querySelectorAll("button")].find(
      button => button.textContent === i18n.t("chat.processNextPage"),
    );
    await act(async () => nextPage!.click());
    await nextFrames();
    expect(container.querySelectorAll("[data-process-item-index]")).toHaveLength(2);
    expect(container.textContent).toContain("段落40");
    expect(container.textContent).not.toContain("段落41");
    const active = CSS.highlights.get("ccgui-chat-search-current") as unknown as { ranges: Range[] };
    expect(active.ranges.map(String)).toEqual(["段落40"]);
  });

  it("scrolls back to an earlier word after a row it could only locate by row", async () => {
    const messages: Message[] = [
      { seq: 1, role: "user", text: "foo first", ts: null },
      // The link URL holds a "foo" the rendered bubble does not show, so this
      // row's DOM count (1) disagrees with the data count (2).
      { seq: 2, role: "assistant", text: "See [docs](https://x.dev/foo) then foo", ts: null },
    ];
    await act(async () => {
      root.render(<MessageTimeline session={{ ...EMPTY_SESSION, messages }} streaming={false} onLoadEarlier={() => {}} workspacePath="/ws" />);
    });
    await act(async () => searchHarness.handlers.get("chatSearch")!());
    const input = container.querySelector<HTMLInputElement>('[role="search"] input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "foo");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await nextFrames();
    expect(container.textContent).toContain("1/3");
    expect(searchHarness.scrollMatchIntoView).toHaveBeenCalledTimes(1);

    await click(i18n.t("files.editorSearch.nextMatch"));
    expect(container.textContent).toContain("2/3");
    // Row-level only: no word is guessed in the mismatched row.
    expect(searchHarness.scrollMatchIntoView).toHaveBeenCalledTimes(1);

    await click(i18n.t("files.editorSearch.previousMatch"));
    expect(container.textContent).toContain("1/3");
    expect(searchHarness.scrollMatchIntoView).toHaveBeenCalledTimes(2);
  });
});
