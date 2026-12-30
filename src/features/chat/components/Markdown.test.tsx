import { container, root, renderMarkdown, renderStream, FENCE } from "./markdown-test-driver";
import { describe, expect, it, vi } from "vitest";
import { act } from "react";
import ReactMarkdown from "react-markdown";
import { copyText } from "@/lib/clipboard";
import Markdown from "./Markdown";
import { TimelineVisibleContext } from "./timeline-visibility";
import { markdownRegistry } from "@ccgui/plugin-sdk";
import type { Disposer } from "@ccgui/plugin-sdk";

describe("Markdown visibility and live reveal", () => {
  it("only listens for document visibility while a visible reply can animate", async () => {
    vi.useFakeTimers();
    const add = vi.spyOn(document, "addEventListener");
    const remove = vi.spyOn(document, "removeEventListener");
    const listeners = () =>
      add.mock.calls.filter(([event]) => event === "visibilitychange").length -
      remove.mock.calls.filter(([event]) => event === "visibilitychange").length;
    const render = (visible: boolean, streaming: boolean, text: string) =>
      act(async () => root.render(
        <TimelineVisibleContext.Provider value={visible}>
          {Array.from({ length: 10 }, (_, i) => <Markdown key={i} text={String(i)} workspacePath="/ws" />)}
          <Markdown text={text} workspacePath="/ws" streaming={streaming} />
        </TimelineVisibleContext.Provider>,
      ));
    const tail = "开始 👩‍💻 接收到新内容";
    try {
      await render(true, false, "开始");
      expect(listeners()).toBe(0);
      await render(true, true, "开始");
      // Append after the parse throttle window so the only pending work
      // is the reveal frame and its watchdog.
      await act(async () => vi.advanceTimersByTime(350));
      await render(true, true, tail);
      expect(listeners()).toBe(1);
      expect(vi.getTimerCount()).toBe(2);
      await render(false, true, tail);
      expect(listeners()).toBe(0);
      expect(vi.getTimerCount()).toBe(0);
      expect(container.textContent).toContain(tail);
      const restored = tail + " 后台增量";
      await render(true, true, restored);
      expect(listeners()).toBe(1);
      expect(container.textContent).toContain(restored);
      expect(vi.getTimerCount()).toBe(0);
      await act(async () => vi.advanceTimersByTime(350));
      const next = restored + " 实时增量";
      await render(true, true, next);
      expect(container.textContent).toContain(restored);
      expect(container.textContent).not.toContain(next);
      expect(vi.getTimerCount()).toBe(2);
      await render(true, false, next);
      expect(listeners()).toBe(0);
      expect(container.textContent).toContain(next);
      expect(vi.getTimerCount()).toBe(0);
      await render(true, true, next);
      await act(async () => root.render(null));
      expect(listeners()).toBe(0);
    } finally {
      add.mockRestore();
      remove.mockRestore();
      vi.useRealTimers();
    }
  });

  it("finishes on document hide, keeps animating on blur and resumes after visibility returns", async () => {
    vi.useFakeTimers();
    let hidden = false;
    Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
    const stream = (text: string) =>
      act(async () => root.render(<Markdown text={text} workspacePath="/ws" streaming />));
    try {
      await renderStream("初始");
      await stream("初始 👋");
      act(() => { window.dispatchEvent(new Event("blur")); });
      expect(vi.getTimerCount()).toBe(2);
      hidden = true;
      act(() => { document.dispatchEvent(new Event("visibilitychange")); });
      expect(container.textContent).toBe("初始 👋");
      expect(vi.getTimerCount()).toBe(0);
      await act(async () => vi.advanceTimersByTime(350));
      await stream("初始 👋 后台");
      expect(container.textContent).toBe("初始 👋 后台");
      expect(vi.getTimerCount()).toBe(0);
      hidden = false;
      act(() => { document.dispatchEvent(new Event("visibilitychange")); });
      await act(async () => vi.advanceTimersByTime(350));
      await stream("初始 👋 后台 继续");
      expect(vi.getTimerCount()).toBe(2);
      await act(async () => vi.advanceTimersByTime(350));
      expect(container.textContent).toBe("初始 👋 后台 继续");
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      Reflect.deleteProperty(document, "hidden");
      vi.useRealTimers();
    }
  });
});

describe("Markdown markdownRegistry merge (plan §4.2 #5)", () => {
  it("reuses completed Markdown without disturbing selection, code copy or the reveal cursor", async () => {
    vi.useFakeTimers();
    const prefix = "中文 👩‍💻 e\u0301 **粗体** ".repeat(35) + "$a^2$" +
      "\n\n|表头|值|\n|---|---|\n|示例|一|\n\n" + FENCE;
    try {
      await renderStream(prefix);
      const paragraph = container.querySelector("p")!;
      const table = container.querySelector("table")!;
      const code = container.querySelector("pre")!;
      const range = document.createRange();
      range.selectNodeContents(table.querySelector("td")!);
      window.getSelection()!.addRange(range);
      vi.mocked(ReactMarkdown).mockClear();
      const next = prefix + "\n\n尾段 🙂";
      await renderStream(next);
      await renderStream(next + " **完成**");
      const parsed = vi.mocked(ReactMarkdown).mock.calls.map(([options]) => options.children);
      expect(parsed).toHaveLength(2);
      expect(parsed.every(text => !text?.includes("表头"))).toBe(true);
      expect(container.querySelector(".prose-chat > p:last-child")?.textContent).toBe("尾段 🙂 完成");
      await renderStream(next + " **完成**", false);
      expect(container.querySelector("p")).toBe(paragraph);
      expect(container.querySelector("table")).toBe(table);
      expect(container.querySelector("pre")).toBe(code);
      expect(window.getSelection()!.toString()).toBe("示例");
      await act(async () => container.querySelector<HTMLButtonElement>(".md-codeblock-copy")!.click());
      expect(copyText).toHaveBeenCalledWith("const a = 1;\nconst b = 2;");
    } finally {
      window.getSelection()!.removeAllRanges();
      vi.useRealTimers();
    }
  });

  it("gives newly registered plugins the entire live document and resolves late references", async () => {
    vi.useFakeTimers();
    const prefix = "前文".repeat(300) + "\n\n```ts\nconst numbers = [1, 2];\n```";
    const next = prefix + "\n\n**尾段** [说明][ref]";
    const seen: string[] = [];
    let dispose: Disposer | undefined;
    try {
      await renderStream(prefix);
      await renderStream(next);
      expect(vi.mocked(ReactMarkdown).mock.lastCall?.[0].children).toBe("\n\n**尾段** [说明][ref]");
      const before = container.innerHTML;
      await act(async () => {
        dispose = markdownRegistry.register({
          id: "plugin:test:full-body",
          remarkPlugins: [() => (_: unknown, file: { value: string }) => { seen.push(file.value); }],
        });
      });
      expect(seen).toEqual([next]);
      expect(container.innerHTML).toBe(before);
      await renderStream(next + " 继续");
      expect(seen.at(-1)).toBe(next + " 继续");
      await act(async () => { dispose?.(); dispose = undefined; });
      await renderStream(next + " 继续\n\n新段落");
      await renderStream(next + " 继续\n\n新段落\n\n[ref]: https://example.org");
      expect(container.querySelector("a")?.textContent).toBe("说明");
      expect(container.querySelector("a")?.getAttribute("href")).toBe("https://example.org");
    } finally {
      await act(async () => dispose?.());
      vi.useRealTimers();
    }
  });

  it("keeps the tail selected when a TypeScript index signature arrives after plain prose", async () => {
    vi.useFakeTimers();
    try {
      const first = "正文".repeat(300);
      const second = first + "\n\n第二段";
      await renderStream(first);
      await renderStream(second);
      const range = document.createRange();
      range.selectNodeContents(container.querySelector("p:last-child")!);
      window.getSelection()!.addRange(range);
      await renderStream(second + "\n\n```ts\ninterface Map { [key: string]: number }");
      expect(window.getSelection()!.toString()).toBe("第二段");
    } finally {
      window.getSelection()!.removeAllRanges();
      vi.useRealTimers();
    }
  });

  it("retains the selection across trailing space and the paragraph across formatting and settlement", async () => {
    vi.useFakeTimers();
    try {
      await renderStream("你好 world");
      const paragraph = container.querySelector("p")!;
      const range = document.createRange();
      const node = paragraph.querySelector("span")!.firstChild!;
      range.setStart(node, 0);
      range.setEnd(node, 2);
      window.getSelection()!.addRange(range);
      await renderStream("你好 world ");
      expect(container.querySelector("p")).toBe(paragraph);
      expect(window.getSelection()!.toString()).toBe("你好");
      await renderStream("你好 world **bold**");
      expect(container.querySelector("p")).toBe(paragraph);
      expect(container.querySelector("strong")?.textContent).toBe("bold");
      await renderStream("你好 world **bold**", false);
      expect(container.querySelector("p")).toBe(paragraph);
      expect(container.textContent).toBe("你好 world bold");
    } finally {
      window.getSelection()!.removeAllRanges();
      vi.useRealTimers();
    }
  });

  it("keeps a live paragraph intact across plugin registration, disposal and settlement", async () => {
    const text = "中文 Héllo e\u0301，👩‍💻 世界 123！".repeat(230);
    await act(async () => root.render(<Markdown text={text} workspacePath="/ws" streaming />));
    const initial = container.innerHTML;
    expect(container.textContent).toBe(text);
    let dispose: Disposer = () => {};
    try {
      await act(async () => {
        dispose = markdownRegistry.register({
          id: "plugin:test:paragraph",
          components: { p: ({ children }) => <p data-custom="yes">{children}</p> },
        });
      });
      expect(container.querySelector("p[data-custom]")?.textContent).toBe(text);
    } finally {
      await act(async () => dispose());
    }
    expect(container.innerHTML).toBe(initial);
    await renderMarkdown(text);
    expect(container.innerHTML).toBe(initial);
  });

  it("publishes parsed live text and preserves the full body when settling", async () => {
    vi.useFakeTimers();
    try {
      const text = "稳定文字 🙂 **bold** 与 `code`";
      await act(async () => root.render(<Markdown text={text} workspacePath="/ws" streaming />));
      await act(async () => vi.advanceTimersByTime(300));
      expect(container.textContent).toBe("稳定文字 🙂 bold 与 code");
      await act(async () => root.render(<Markdown text={`${text} 下一批 🙂`} workspacePath="/ws" streaming />));
      expect(container.textContent).toContain("稳定文字 🙂 bold 与 code");
      await act(async () => vi.advanceTimersByTime(300));
      expect(container.textContent).toBe("稳定文字 🙂 bold 与 code 下一批 🙂");
      await act(async () => root.render(<Markdown text={`${text} finished`} workspacePath="/ws" />));
      expect(container.textContent).toBe("稳定文字 🙂 bold 与 code finished");
    } finally {
      vi.useRealTimers();
    }
  });

  it("renders host defaults with no registrations (gfm + CodeBlock card)", async () => {
    await renderMarkdown(`~~gone~~\n\n${FENCE}`);
    // remark-gfm still active: strikethrough is a <del>.
    expect(container.querySelector("del")?.textContent).toBe("gone");
    // Host `pre` override still renders the code-block card.
    expect(container.querySelector(".md-codeblock")).not.toBeNull();
  });

  it("applies a registered plugin's component override", async () => {
    const dispose = markdownRegistry.register({
      id: "plugin:test:md",
      components: {
        code: ({ children }) => <code data-testid="plugin-code">{children}</code>,
      },
    });
    try {
      await renderMarkdown(FENCE);
      expect(container.querySelector("[data-testid='plugin-code']")).not.toBeNull();
    } finally {
      await act(async () => dispose());
    }
  });

  it("registry changes apply live to a mounted render and dispose reverts them", async () => {
    await renderMarkdown(FENCE);
    expect(container.querySelector("[data-testid='plugin-code']")).toBeNull();
    expect(container.querySelector(".md-codeblock")).not.toBeNull();

    let dispose: Disposer = () => {};
    await act(async () => {
      dispose = markdownRegistry.register({
        id: "plugin:test:md",
        components: {
          code: ({ children }) => <code data-testid="plugin-code">{children}</code>,
        },
      });
    });
    expect(container.querySelector("[data-testid='plugin-code']")).not.toBeNull();

    await act(async () => {
      dispose();
    });
    expect(container.querySelector("[data-testid='plugin-code']")).toBeNull();
    expect(container.querySelector(".md-codeblock")).not.toBeNull();
  });
});
