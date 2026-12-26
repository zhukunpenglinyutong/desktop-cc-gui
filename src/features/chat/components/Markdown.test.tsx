import { act } from "react";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ReactMarkdown from "react-markdown";
import { copyText } from "@/lib/clipboard";
import Markdown from "./Markdown";
import { TimelineVisibleContext } from "./timeline-visibility";
import { markdownRegistry } from "@ccgui/plugin-sdk";
import type { Disposer } from "@ccgui/plugin-sdk";
import { resetMarkdownImageCaches } from "./markdown-image-source";
const imageIpc = vi.hoisted(() => ({
  listDir: vi.fn(),
  listFileIndex: vi.fn(),
  readFile: vi.fn(),
  revealInFileManager: vi.fn(),
}));

vi.mock("@/lib/ipc", () => ({ ipc: imageIpc }));
const platform = vi.hoisted(() => ({ isWeb: false }));
vi.mock("@/lib/platform", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/platform")>(),
  get isWeb() { return platform.isWeb; },
}));
vi.mock("react-markdown", { spy: true });
vi.mock("@/lib/clipboard", () => ({ copyText: vi.fn(async () => true) }));


// React's act() environment flag — a well-known global the runtime can't
// validate, so a named cast with no narrowing is the right boundary.
const actEnvironment = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };
actEnvironment.IS_REACT_ACT_ENVIRONMENT = true;

/** Two-line fence so the host `pre` override renders the full CodeBlock card
 *  (single-line fences take the compact path). */
const FENCE = "```ts\nconst a = 1;\nconst b = 2;\n```";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  platform.isWeb = false;
  imageIpc.listDir.mockReset();
  imageIpc.listFileIndex.mockReset();
  imageIpc.readFile.mockReset();
  imageIpc.revealInFileManager.mockReset();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

async function renderMarkdown(text: string) {
  await act(async () => {
    root.render(<Markdown text={text} workspacePath="/ws" />);
  });
}

async function renderStream(text: string, streaming = true) {
  await act(async () => root.render(<Markdown text={text} workspacePath="/ws" streaming={streaming} />));
  await act(async () => vi.advanceTimersByTime(350));
}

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

describe("large document rendering", () => {
  const renderOnTimeline = (text: string, visible: boolean, streaming = false) =>
    act(async () => root.render(
      <TimelineVisibleContext.Provider value={visible}>
        <Markdown text={text} workspacePath="/ws" streaming={streaming} />
      </TimelineVisibleContext.Provider>,
    ));

  it("pauses fence highlights and releases pending selection listeners while hidden", async () => {
    vi.useFakeTimers();
    const body = "const value = '原文';\n".repeat(1600);
    const source = "```ts\n" + body + "```";
    try {
      await renderOnTimeline(source, true, true);
      const code = container.querySelector("pre code")!;
      const before = code.querySelectorAll(".hljs-keyword").length;
      expect(before).toBeGreaterThan(0);
      expect(before).toBeLessThan(1600);
      await renderOnTimeline(source, false, true);
      for (let i = 0; i < 4; i++) await act(async () => vi.advanceTimersByTime(32));
      expect(code.querySelectorAll(".hljs-keyword")).toHaveLength(before);
      expect(code.textContent).toBe(body);
      expect(vi.getTimerCount()).toBe(0);

      await renderOnTimeline(source, true, true);
      const range = document.createRange();
      range.selectNodeContents(code.children[1]);
      window.getSelection()!.addRange(range);
      const selected = range.toString();
      expect(selected.length).toBeGreaterThan(0);
      await act(async () => vi.advanceTimersByTime(32));
      await renderOnTimeline(source, false, true);
      expect(window.getSelection()!.toString()).toBe(selected);
      await act(async () => {
        window.getSelection()!.removeAllRanges();
        document.dispatchEvent(new Event("selectionchange"));
        // Flush the selectionchange event also queued by removeAllRanges.
        vi.advanceTimersByTime(0);
      });
      expect(code.querySelectorAll(".hljs-keyword")).toHaveLength(before);
      expect(vi.getTimerCount()).toBe(0);
      await renderOnTimeline(source, true, true);
      for (let i = 0; i < 4; i++) await act(async () => vi.advanceTimersByTime(32));
      expect(container.querySelector("pre code")).toBe(code);
      expect(code.querySelectorAll(".hljs-keyword")).toHaveLength(1600);
      expect(code.textContent).toBe(body);
    } finally {
      window.getSelection()!.removeAllRanges();
      vi.useRealTimers();
    }
  });

  it("skips full parses while a standalone long fence grows and rechecks a tentative closing line", async () => {
    vi.useFakeTimers();
    const prefix = "```ts\nconst name = '👩‍💻';\n// " + "长".repeat(18_000);
    try {
      await renderStream(prefix);
      vi.mocked(ReactMarkdown).mockClear();
      const code = container.querySelector("pre code")!;
      await renderStream(prefix + "补全\n");
      expect(container.querySelector("pre code")).toBe(code);
      expect(code.textContent).toBe(prefix.slice(6) + "补全\n");
      const marker = prefix + "补全\n```";
      await renderStream(marker);
      expect(code.querySelector(".hljs-keyword")?.textContent).toBe("const");
      await renderStream(marker + "x");
      expect(code.textContent).toBe(marker.slice(6) + "x\n");
      expect(code.querySelector(".hljs-keyword")).toBeNull();
      expect(vi.mocked(ReactMarkdown)).not.toHaveBeenCalled();
      await renderStream(marker + "x\n```\n**后文**", false);
      expect(container.querySelector("strong")?.textContent).toBe("后文");
      expect(container.querySelector("pre code")?.textContent).toBe(marker.slice(6) + "x\n");
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps all code available while applying multiline highlights and cancels replaced work", async () => {
    vi.useFakeTimers();
    const body = Array.from({ length: 1600 }, (_, i) =>
      i === 85 ? "/* 多行\n\n注释 */" : `const value${i} = "原文👩‍💻";`).join("\n");
    const source = "```ts\n" + body + "\n```";
    try {
      await act(async () => root.render(<Markdown text={source} workspacePath="/ws" streaming />));
      const code = container.querySelector("pre code")!;
      expect(code.textContent).toBe(body + "\n");
      expect(container.querySelector('[aria-busy="true"]')).not.toBeNull();
      const range = document.createRange();
      const pending = code.children[1];
      range.selectNodeContents(pending);
      const selected = range.toString();
      expect(selected.length).toBeGreaterThan(0);
      window.getSelection()!.addRange(range);
      const before = code.querySelectorAll(".hljs-keyword").length;
      await act(async () => vi.advanceTimersByTime(20));
      expect(window.getSelection()!.toString()).toBe(selected);
      expect(code.querySelectorAll(".hljs-keyword").length).toBe(before);
      await act(async () => {
        window.getSelection()!.removeAllRanges();
        document.dispatchEvent(new Event("selectionchange"));
      });
      await act(async () => vi.advanceTimersByTime(20));
      expect(code.querySelectorAll(".hljs-keyword").length).toBeGreaterThan(before);
      await act(async () => container.querySelector<HTMLButtonElement>(".md-codeblock-copy")!.click());
      expect(copyText).toHaveBeenCalledWith(body);
      await renderStream("替换", false);
      expect(container.textContent).toBe("替换");
      await act(async () => root.render(<Markdown text={source} workspacePath="/ws" streaming />));
      for (let frame = 0; frame < 20 && container.querySelector('[aria-busy="true"]'); frame++) {
        await act(async () => vi.advanceTimersByTime(20));
        expect(container.querySelector("pre code")?.textContent).toBe(body + "\n");
      }
      expect(container.querySelector('[aria-busy="true"]')).toBeNull();
      expect(container.querySelectorAll(".hljs-keyword")).toHaveLength(1599);
      expect(container.querySelector(".hljs-comment")?.textContent).toBe("/* 多行\n\n注释 */");
      const token = container.querySelector(".hljs-string");
      await renderStream(source + "\n\n收尾", false);
      expect(container.querySelector(".hljs-string")).toBe(token);
    } finally {
      window.getSelection()!.removeAllRanges();
      vi.useRealTimers();
    }
  });

  it("preserves a large fence's tokens, escaped text, selection and copy value across appends", async () => {
    vi.useFakeTimers();
    const value = 'const label = "</code><img src=x>中文 👩‍💻 e\u0301";\n' +
      "// " + "大".repeat(18_000) + "\nconsole.log(label);";
    const source = "```ts\n" + value + "\n```";
    let dispose: Disposer | undefined;
    try {
      await renderStream(source);
      const code = container.querySelector("pre code")!;
      const token = code.querySelector(".hljs-string")!;
      const expected = code.innerHTML;
      expect(code.textContent).toBe(value + "\n");
      expect(code.querySelector("img")).toBeNull();
      const selection = document.createRange();
      selection.selectNodeContents(token);
      window.getSelection()!.addRange(selection);
      await renderStream(source + "\n**后文**");
      expect(container.querySelector("strong")?.textContent).toBe("后文");
      expect(container.querySelector(".md-codeblock")?.nextSibling?.textContent).toBe("\n");
      expect(container.querySelector(".hljs-string")).toBe(token);
      expect(window.getSelection()!.toString()).toBe(token.textContent);
      await renderStream(source + "\n\n后文");
      await renderStream(source + "\n\n后文完成", false);
      expect(container.querySelector(".hljs-string")).toBe(token);
      expect(window.getSelection()!.toString()).toBe(token.textContent);
      expect(container.querySelectorAll(".md-codeblock-copy")).toHaveLength(1);
      await act(async () => container.querySelector<HTMLButtonElement>(".md-codeblock-copy")!.click());
      expect(copyText).toHaveBeenCalledWith(value);
      // With an extension, ReactMarkdown must receive the full highlight tree.
      await act(async () => {
        dispose = markdownRegistry.register({
          id: "plugin:test:long-code",
          components: {
            code: ({ node, children }) => {
              // An extension may edit its own tree in place.
              node?.children.splice(0, 1);
              return <code data-full="yes">{children}</code>;
            },
          },
        });
      });
      expect(container.querySelector("code[data-full]")?.innerHTML).toBe(expected);
      await act(async () => dispose?.());
      dispose = undefined;
      expect(container.querySelector("pre code")?.innerHTML).toBe(expected);
    } finally {
      window.getSelection()!.removeAllRanges();
      await act(async () => dispose?.());
      vi.useRealTimers();
    }
  });

  it.each(["", "unknown-ccgui"])("keeps the selected plain code node on cache hits for '%s'", async language => {
    vi.useFakeTimers();
    const source = "```" + language + "\n原文\n" + "字".repeat(18_000) + "\n```";
    try {
      await renderStream(source);
      const text = container.querySelector("pre code")!.firstChild!;
      const range = document.createRange();
      range.setStart(text, 0);
      range.setEnd(text, 2);
      window.getSelection()!.addRange(range);
      await renderStream(source + "\n\n后文");
      expect(container.querySelector("pre code")!.firstChild).toBe(text);
      expect(window.getSelection()!.toString()).toBe("原文");
    } finally {
      window.getSelection()!.removeAllRanges();
      vi.useRealTimers();
    }
  });

  it.each([true, false])("keeps growing code plain until closure or settlement (closed=%s)", async close => {
    vi.useFakeTimers();
    const code = "const name = 1;\n// " + "长".repeat(18_000);
    const open = "```ts\n" + code;
    try {
      await renderStream(open);
      await renderStream(open + "新🙂");
      expect(container.querySelector("pre code")?.textContent).toBe(code + "新🙂\n");
      expect(container.querySelector(".hljs-keyword")).toBeNull();
      await renderStream(open + "新🙂" + (close ? "\n```" : ""), close);
      expect(container.querySelector(".hljs-keyword")?.textContent).toBe("const");
      expect(container.querySelector("pre code")?.textContent).toBe(code + "新🙂\n");
    } finally {
      vi.useRealTimers();
    }
  });

  const largeText = Array.from(
    { length: 320 },
    (_, i) => `## 段${i}\n\n内容 ${"字".repeat(40)} **粗体${i}**`,
  ).join("\n\n");

  it("pauses historical parsing before and between batches and retains completed chunks", async () => {
    vi.useFakeTimers();
    try {
      vi.mocked(ReactMarkdown).mockClear();
      await renderOnTimeline(largeText, true);
      await renderOnTimeline(largeText, false);
      for (let i = 0; i < 4; i++) await act(async () => vi.advanceTimersByTime(32));
      expect(vi.mocked(ReactMarkdown)).not.toHaveBeenCalled();
      expect(container.textContent).toBe(largeText);
      expect(vi.getTimerCount()).toBe(0);

      await renderOnTimeline(largeText, true);
      await act(async () => vi.advanceTimersByTime(16));
      const before = container.querySelectorAll("strong").length;
      expect(before).toBeGreaterThan(0);
      expect(before).toBeLessThan(320);
      await renderOnTimeline(largeText, false);
      await act(async () => vi.advanceTimersByTime(128));
      expect(container.querySelectorAll("strong")).toHaveLength(before);
      expect(vi.getTimerCount()).toBe(0);

      await renderOnTimeline(largeText, true);
      for (let i = 0; i < 4; i++) await act(async () => vi.advanceTimersByTime(32));
      const last = container.querySelectorAll("strong")[319];
      expect(last.textContent).toBe("粗体319");
      vi.mocked(ReactMarkdown).mockClear();
      await renderOnTimeline(largeText, false);
      await renderOnTimeline(largeText, true);
      await act(async () => vi.advanceTimersByTime(32));
      expect(container.querySelectorAll("strong")[319]).toBe(last);
      expect(vi.mocked(ReactMarkdown)).not.toHaveBeenCalled();
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  async function settleLargeRender() {
    // The plain snapshot paints first, then a transition mounts the chunks.
    for (let i = 0; i < 5; i += 1) {
      await act(async () => {
        const { promise, resolve } = Promise.withResolvers<void>();
        setTimeout(resolve, 30);
        await promise;
      });
    }
  }

  it("mounts a settled historical large reply (>16k chars) progressively after a plain-text first paint", async () => {
    expect(largeText.length).toBeGreaterThan(16_000);
    expect(largeText.length).toBeLessThan(24_000);
    await renderMarkdown(largeText);
    // First paint stays plain text so opening a historical session never blocks input.
    expect(container.querySelectorAll(".md-chunk")).toHaveLength(0);
    expect(container.querySelectorAll("strong")).toHaveLength(0);

    await settleLargeRender();
    expect(container.querySelectorAll(".md-chunk").length).toBeGreaterThan(1);
    expect(container.querySelectorAll("strong").length).toBe(320);
    expect(container.textContent).toContain("粗体319");
    expect(container.textContent).not.toContain("**粗体319**");
  });

  it("keeps a large live reply formatted as memoized Markdown chunks during streaming and on settle", async () => {
    await act(async () => {
      root.render(<Markdown text={largeText} workspacePath="/ws" streaming />);
    });
    expect(container.querySelectorAll(".md-chunk").length).toBeGreaterThan(1);
    expect(container.querySelectorAll("strong").length).toBe(320);
    expect(container.textContent).toContain("粗体319");
    expect(container.textContent).not.toContain("**粗体319**");

    // Settling a live stream must keep all formatted chunks mounted immediately
    // without flashing back to plain text on the settle commit.
    await act(async () => {
      root.render(<Markdown text={largeText} workspacePath="/ws" />);
    });
    expect(container.querySelectorAll(".md-chunk").length).toBeGreaterThan(1);
    expect(container.querySelectorAll("strong").length).toBe(320);
    expect(container.textContent).not.toContain("**粗体319**");
  });
});

describe("math rendering", () => {
  it("typesets inline math instead of leaving the source literal", async () => {
    await renderMarkdown("能量守恒 $E = mc^2$ 收尾");
    expect(container.querySelector(".katex")).not.toBeNull();
    // The raw TeX must not survive as visible text next to the typeset math.
    expect(container.textContent).not.toContain("$E = mc^2$");
  });

  it("typesets display math as a centered block", async () => {
    await renderMarkdown("推导：\n\n$$\n\\int_0^1 x^2 \\, dx = \\frac{1}{3}\n$$\n\n结束");
    expect(container.querySelector(".katex-display")).not.toBeNull();
    // The raw markup is gone: what remains is typeset, not source. (KaTeX
    // keeps the TeX inside its MathML annotation for assistive tech, which
    // is why the check looks for the delimiters and not for "\frac".)
    expect(container.textContent).not.toContain("$$");
  });

  it("promotes a formula that owns its line to a display block", async () => {
    // Models write this single-line form constantly; the parser alone would
    // render it inline and wedge the formula into the paragraph flow.
    await renderMarkdown("推导：\n\n$$\\int_0^1 x^2 \\, dx = \\frac{1}{3}$$\n\n结束");
    expect(container.querySelector(".katex-display")).not.toBeNull();
  });

  it("typesets LaTeX `\\[ ... \\]` display math", async () => {
    // gpt/codex write display math with LaTeX delimiters; remark-math does
    // not know them, so before the fix the whole formula leaked as raw TeX.
    await renderMarkdown(
      "这个公式表示总的瞬时波动率：\n\n\\[\n\\sigma_{\\mathrm{总}}(t,S_t,X_t)\n\\]\n\n其中每一项……",
    );
    expect(container.querySelector(".katex-display")).not.toBeNull();
    expect(container.textContent).not.toContain("\\[");
    expect(container.textContent).not.toContain("\\]");
  });

  it("typesets LaTeX `\\( ... \\)` inline math", async () => {
    await renderMarkdown("当 \\(x > 0\\) 时收敛");
    expect(container.querySelector(".katex")).not.toBeNull();
    expect(container.textContent).not.toContain("\\(");
  });

  it("keeps math inline when it sits inside a sentence", async () => {
    await renderMarkdown("由 $a^2 + b^2 = c^2$ 可得结论");
    expect(container.querySelector(".katex")).not.toBeNull();
    expect(container.querySelector(".katex-display")).toBeNull();
  });

  it("renders a box command with nested math-mode dollars as one formula", async () => {
    await renderMarkdown(
      "颜色测试：$\\nabla_\\theta \\mathcal{L} 与 \\colorbox{yellow}{$\\displaystyle \\int_{-\\infty}^{\\infty} e^{-x^2} dx = \\sqrt{\\pi}$}$",
    );
    // One formula — the inner `$...$` must not split it into an error span
    // plus a raw-TeX text leak.
    expect(container.querySelectorAll(".katex").length).toBe(1);
    expect(container.querySelector(".katex-error")).toBeNull();
    const outside = [...container.querySelectorAll("*")]
      .filter((el) => !el.closest(".katex") && el.children.length === 0)
      .map((el) => el.textContent ?? "")
      .join("");
    expect(outside).not.toContain("\\int");
    expect(outside).not.toContain("\\colorbox");
  });

  it("renders nested box math in a display formula", async () => {
    await renderMarkdown(
      "$$\n\\hat{p} = \\mathrm{softmax}(Wh + b) \\quad \\colorbox{yellow}{$x^2$}\n$$",
    );
    expect(container.querySelector(".katex-display")).not.toBeNull();
    expect(container.querySelector(".katex-error")).toBeNull();
  });

  it("leaves dollar signs inside code blocks alone", async () => {
    await renderMarkdown("```sh\necho $HOME\n```");
    expect(container.querySelector(".katex")).toBeNull();
    expect(container.textContent).toContain("$HOME");
  });

  it("preserves KaTeX's inline positioning styles through the span override", async () => {
    // KaTeX lifts superscripts and stacks fractions with inline styles
    // (`style="top:-3.06em"`, strut heights). The host span override once
    // dropped every prop except className, collapsing the whole formula
    // onto the baseline with overlapping glyphs.
    await renderMarkdown("平方 $a^2 + \\frac{1}{\\ln x}$ 完");
    const styled = container.querySelectorAll<HTMLElement>(".katex span[style]");
    expect(styled.length).toBeGreaterThan(0);
    const tops = [...styled].map((el) => el.style.top).filter(Boolean);
    expect(tops.length).toBeGreaterThan(0);
  });

  it("keeps the formula whole while the row is streaming", async () => {
    // Reveal spans render text as a moving prefix; a formula must never be
    // truncated by that (the reveal-plan unit test guards the mechanism).
    await act(async () => {
      root.render(<Markdown text={"$a+b$ 以及 $c$"} workspacePath="/ws" streaming />);
    });
    const katex = container.querySelector(".katex");
    expect(katex).not.toBeNull();
    expect(katex?.textContent ?? "").toContain("a");
    expect(katex?.textContent ?? "").toContain("+");
  });
});

describe("GFM email autolinks (WKWebView lookbehind compatibility)", () => {
  it("autolinks an email at a word boundary", async () => {
    await renderMarkdown("联系 a@b.co 谢谢");
    const link = container.querySelector("a[href='mailto:a@b.co']");
    expect(link?.textContent).toBe("a@b.co");
  });

  it("still refuses an email glued to a preceding non-boundary character", async () => {
    // Boundary behavior the lookbehind used to contribute: an email glued to a
    // preceding "/" must not become a link. The tokenizer rejects it first
    // here, and `findEmail`'s own `previous(match, true)` check keeps rejecting
    // it on any transform-only path.
    await renderMarkdown("请发/a@b.co");
    expect(container.querySelector("a[href^='mailto:']")).toBeNull();
  });

  it("resolves a lookbehind-free email regex for Safari/WKWebView < 16.4", () => {
    // Regression: remark-gfm's email autolink regex used to carry the
    // lookbehind `(?<=^|\s|\p{P}|\p{S})`. JavaScriptCore before Safari 16.4
    // cannot parse lookbehind and throws
    // `SyntaxError: invalid group specifier name` on every Markdown parse,
    // which crashed the whole app on launch (chat restore / release notes).
    // The pnpm patch in patches/ removes it; keep this guard so a future
    // dependency bump cannot silently bring the crash back.
    const requireFromTest = createRequire(import.meta.url);
    const requireFromRemarkGfm = createRequire(requireFromTest.resolve("remark-gfm"));
    const requireFromGfm = createRequire(requireFromRemarkGfm.resolve("mdast-util-gfm"));
    const autolinkEntry = requireFromGfm.resolve("mdast-util-gfm-autolink-literal");
    const source = readFileSync(autolinkEntry, "utf8");
    expect(source).not.toMatch(/\(\?<[=!]/);
  });
});

describe("Markdown images", () => {
  const imagePath = "1live2d/references/claude-gpt-20261019/claude-candidates.jpg";
  const candidateUrl = "data:image/jpeg;base64,Y2FuZGlkYXRl";

  function imageFile(dataUrl: string) {
    return { kind: "image", text: null, dataUrl, truncated: false };
  }

  function dirEntry(name: string, mtimeMs = 1) {
    return { name, isDir: false, size: 12, mtimeMs };
  }

  async function renderIn(text: string, workspacePath: string) {
    await act(async () => {
      root.render(<Markdown text={text} workspacePath={workspacePath} />);
    });
  }

  async function remount(text: string) {
    await act(async () => root.unmount());
    root = createRoot(container);
    await renderMarkdown(text);
  }

  /** Every file IPC the image path triggered, in call order per command. */
  function fileCalls() {
    return [
      ...imageIpc.listDir.mock.calls.map(([path]) => `listDir ${path}`),
      ...imageIpc.listFileIndex.mock.calls.map(([path]) => `listFileIndex ${path}`),
      ...imageIpc.readFile.mock.calls.map(([path]) => `readFile ${path}`),
    ];
  }

  beforeEach(() => {
    resetMarkdownImageCaches();
  });

  it("loads a workspace-relative image file through the file reader", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("claude-candidates.jpg")]);
    imageIpc.readFile.mockResolvedValueOnce(imageFile(candidateUrl));

    await renderMarkdown(`![Claude 候选](${imagePath})`);

    await act(async () => {
      await vi.waitFor(() =>
        expect(imageIpc.readFile).toHaveBeenCalledWith(`/ws/${imagePath}`),
      );
    });

    const image = container.querySelector<HTMLImageElement>("img");
    expect(image?.getAttribute("src")).toBe(candidateUrl);
    expect(image?.alt).toBe("Claude 候选");
    expect(imageIpc.readFile).toHaveBeenCalledWith(`/ws/${imagePath}`);
  });

  it("keeps remote images on their original URL without reading local files", async () => {
    const url = "https://example.com/candidate.png";
    await renderMarkdown(`![Remote candidate](${url})`);

    expect(container.querySelector("img")?.getAttribute("src")).toBe(url);
    expect(imageIpc.readFile).not.toHaveBeenCalled();
  });

  it("renders a raster data URL directly", async () => {
    const url = "data:image/png;base64,cG5n";
    await renderMarkdown(`![Generated image](${url})`);

    expect(container.querySelector("img")?.getAttribute("src")).toBe(url);
    expect(imageIpc.readFile).not.toHaveBeenCalled();
  });

  it.each(["D:/private/secret.png", "/Users/me/secret.png"])(
    "does not touch the file system for %s outside the workspace and shows its alt text",
    async (src) => {
      await renderMarkdown(`![Private image](${src})`);
      await act(async () => {});

      expect(container.querySelector("img")).toBeNull();
      expect(container.textContent).toContain("Private image");
      expect(fileCalls()).toEqual([]);
    },
  );

  // `isPathUnder` compares strings, and the backend answers a `..` path that
  // resolves outside every root with the error that opens the grant dialog.
  it.each([
    "./../outside/secret.png",
    "assets/../../outside/secret.png",
    "/ws/../outside/secret.png",
    "assets/%2E%2E/%2E%2E/outside/secret.png",
    // Markdown needs `\\` for one literal backslash (`\.` is an escape).
    "assets\\\\..\\\\..\\\\outside\\\\secret.png",
  ])("never sends the dot-dot path %s to any file IPC", async (src) => {
    await renderMarkdown(`![Escaped image](${src})`);
    await act(async () => {});

    expect(container.querySelector("img")).toBeNull();
    expect(container.textContent).toBe("Escaped image");
    expect(fileCalls()).toEqual([]);
  });

  // A nested root matters: the parent of `/ws` is "" and would short-circuit.
  it.each([
    ["the workspace root itself", "/home/u/ws"],
    ["the root with a line suffix", "/home/u/ws:3"],
    ["another case on a case-sensitive file system", "/home/u/WS/x.png"],
    ["a Kelvin sign that lower-cases to k", "/home/u/\u212Aws/x.png"],
  ])("never sends %s to any file IPC", async (_label, src) => {
    const workspace = src.includes("\u212A") ? "/home/u/kws" : "/home/u/ws";
    await renderIn(`![Escaped image](${src})`, workspace);
    await act(async () => {});

    expect(container.querySelector("img")).toBeNull();
    expect(fileCalls()).toEqual([]);
  });

  it("matches a Windows workspace regardless of ASCII case", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("a.png")]);
    imageIpc.readFile.mockResolvedValue(imageFile("data:image/png;base64,d2lu"));

    await renderIn("![win](c:/Users/Me/ws/img/a.png)", "C:\\Users\\me\\WS");
    await act(async () => {});

    expect(imageIpc.readFile).toHaveBeenCalledWith("c:/Users/Me/ws/img/a.png");
  });

  it("uses the scoped image preview for a diagram beyond read_file's 5 MiB limit", async () => {
    imageIpc.listDir.mockResolvedValue([{ ...dirEntry("diagram.png"), size: 6 * 1024 * 1024 }]);
    await renderMarkdown("![diagram](/ws/diagram.png)");
    const image = container.querySelector("img")!;
    expect(image.getAttribute("src")).toContain(encodeURIComponent("/ws/diagram.png"));
    expect(imageIpc.readFile).not.toHaveBeenCalled();
    await act(async () => image.dispatchEvent(new Event("error")));
    expect(container.querySelector("img")).toBeNull();
    expect(container.textContent).toBe("diagram");
  });

  it("renders a Windows diagram with encoded filename characters and a URL suffix", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("流程 #1.svg")]);
    imageIpc.readFile.mockResolvedValue(imageFile(candidateUrl));

    await renderIn("![极早期紧急请求](C:\\ws\\流程%20%231.svg?v=2#start)", "C:\\ws");

    expect(imageIpc.readFile).toHaveBeenCalledWith("C:/ws/流程 #1.svg");
    expect(container.querySelector("img")?.getAttribute("src")).toBe(candidateUrl);
  });

  it.each(["C:\\outside\\a.png", "C:%5Cws%5C..%5Ca.png", "C:\\ws\\%2e%2e\\a.png"])(
    "does not read an out-of-workspace Windows image %s",
    async (path) => {
      await renderIn("![diagram](" + path + ")", "C:\\ws");
      expect(container.querySelector("img")).toBeNull();
      expect(fileCalls()).toEqual([]);
    },
  );

  it("shows local PDF attachments without probing them until the user acts", async () => {
    await renderIn("完成。\n\n[](C:\\ws\\设计%20v1.pdf)\n![](SDK.pdf)", "C:\\ws");

    const cards = container.querySelectorAll<HTMLElement>(".md-pdf");
    expect(Array.from(cards, card => card.textContent)).toEqual([
      expect.stringContaining("设计 v1.pdf"), expect.stringContaining("SDK.pdf"),
    ]);
    expect(fileCalls()).toEqual([]);
    expect(imageIpc.revealInFileManager).not.toHaveBeenCalled();

    imageIpc.listDir.mockResolvedValue([dirEntry("设计 v1.pdf")]);
    imageIpc.revealInFileManager.mockResolvedValue(undefined);
    await act(async () => cards[0].querySelector("button")!.click());
    expect(imageIpc.revealInFileManager).toHaveBeenCalledWith("C:/ws/设计 v1.pdf");
  });

  it("keeps one copy of each attachment when a streaming reply settles", async () => {
    vi.useFakeTimers();
    try {
      const first = "文档已生成。\n\n[设计](./design.pdf)";
      const complete = first + "  \n![接口](./sdk.pdf)";
      await renderStream(first);
      expect(container.querySelectorAll(".md-pdf")).toHaveLength(1);
      await renderStream(complete);
      await renderStream(complete, false);
      const links = container.querySelectorAll(".md-pdf .md-file-link");
      expect(Array.from(links, link => link.textContent)).toEqual(["设计", "接口"]);
      expect(fileCalls()).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the PDF label and filename on web without offering a host-side reveal", async () => {
    platform.isWeb = true;
    await renderMarkdown("[设计稿](./review.pdf)");
    const card = container.querySelector(".md-pdf")!;
    expect(card.textContent).toContain("设计稿");
    expect(card.textContent).toContain("review.pdf");
    expect(card.querySelector("button")).toBeNull();
    expect(fileCalls()).toEqual([]);
  });

  it("shows a failed PDF reveal on the card", async () => {
    await renderMarkdown("[报告](./review.pdf)");
    imageIpc.listDir.mockResolvedValue([dirEntry("review.pdf")]);
    imageIpc.revealInFileManager.mockRejectedValue(new Error("missing"));
    await act(async () => container.querySelector<HTMLButtonElement>(".md-pdf button")!.click());
    expect(container.querySelector('[role="alert"]')).not.toBeNull();
  });

  it("keeps inline prose, linked images, web URLs and code examples out of PDF cards", async () => {
    await renderMarkdown([
      "参见 [报告](./a.pdf) 的图。",
      "[![图](https://example.org/a.png)](./a.pdf)",
      "[PDF](https://example.org/a.pdf)",
      "[blocked](javascript:bad.pdf)",
      "    [code](./code.pdf)",
    ].join("\n\n"));
    expect(container.querySelector(".md-pdf")).toBeNull();
    expect(container.querySelector("a img")).not.toBeNull();
    expect(container.querySelector("a.md-file-link")?.textContent).toBe("报告");
    expect(fileCalls()).toEqual([]);
  });

  it("keeps Windows drive-letter link targets clickable", async () => {
    await renderIn("[a.ts](C:/ws/src/a.ts)", "C:\\ws");

    const link = container.querySelector("a.md-file-link");
    expect(link?.getAttribute("href")).toBe("C:/ws/src/a.ts");
  });

  it("reads a Windows drive-letter image inside the workspace", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("a.png")]);
    imageIpc.readFile.mockResolvedValue(imageFile("data:image/png;base64,d2lu"));

    await renderIn("![win](C:/ws/img/a.png)", "C:\\ws");
    await act(async () => {});

    expect(imageIpc.readFile).toHaveBeenCalledWith("C:/ws/img/a.png");
    expect(container.querySelector("img")?.getAttribute("src")).toBe("data:image/png;base64,d2lu");
  });

  it("turns a bare relative link target into a file link", async () => {
    await renderMarkdown("[main](src/main.ts)");

    expect(container.querySelector("a.md-file-link")?.getAttribute("href")).toBe("src/main.ts");
  });

  it("still blanks scheme-bearing link and image targets", async () => {
    await renderMarkdown("[a](javascript:alert(1)) [b](file:///etc/passwd) ![c](file:///etc/c.png)");
    await act(async () => {});

    expect(container.querySelector("a")).toBeNull();
    expect(container.querySelector("img")).toBeNull();
    expect(fileCalls()).toEqual([]);
  });

  it("paints the cached image on remount and skips the read while the file is unchanged", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("claude-candidates.jpg")]);
    imageIpc.readFile.mockResolvedValue(imageFile(candidateUrl));
    await renderMarkdown(`![Claude 候选](${imagePath})`);
    await act(async () => {});
    expect(imageIpc.readFile).toHaveBeenCalledTimes(1);

    // The parent listing stays pending: whatever shows now came from the cache.
    let releaseListing: (entries: unknown[]) => void = () => {};
    imageIpc.listDir.mockImplementation(
      () => new Promise((resolve) => { releaseListing = resolve; }),
    );
    await remount(`![Claude 候选](${imagePath})`);
    expect(container.querySelector("img")?.getAttribute("src")).toBe(candidateUrl);

    await act(async () => {
      releaseListing([dirEntry("claude-candidates.jpg")]);
    });
    expect(imageIpc.listDir).toHaveBeenCalledTimes(2);
    expect(imageIpc.readFile).toHaveBeenCalledTimes(1);
    expect(container.querySelector("img")?.getAttribute("src")).toBe(candidateUrl);
  });

  it("keeps a read that finished after its row unmounted", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("claude-candidates.jpg")]);
    let releaseRead: (file: unknown) => void = () => {};
    imageIpc.readFile.mockImplementationOnce(
      () => new Promise((resolve) => { releaseRead = resolve; }),
    );
    await renderMarkdown(`![Claude 候选](${imagePath})`);
    await act(async () => root.unmount());
    await act(async () => releaseRead(imageFile(candidateUrl)));

    root = createRoot(container);
    await renderMarkdown(`![Claude 候选](${imagePath})`);
    expect(container.querySelector("img")?.getAttribute("src")).toBe(candidateUrl);
    await act(async () => {});
    expect(imageIpc.readFile).toHaveBeenCalledTimes(1);
  });

  it("shares one listing and one read between copies of the same image", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("claude-candidates.jpg")]);
    imageIpc.readFile.mockResolvedValue(imageFile(candidateUrl));

    await renderMarkdown(`![a](${imagePath})\n\n![b](${imagePath})`);
    await act(async () => {});

    expect(container.querySelectorAll("img")).toHaveLength(2);
    expect(imageIpc.listDir).toHaveBeenCalledTimes(1);
    expect(imageIpc.readFile).toHaveBeenCalledTimes(1);
  });

  it("reads again on every mount when the parent listing fails", async () => {
    imageIpc.listDir.mockRejectedValue("cannot list");
    imageIpc.listFileIndex.mockResolvedValue([]);
    imageIpc.readFile.mockResolvedValue(imageFile(candidateUrl));
    await renderMarkdown(`![Claude 候选](${imagePath})`);
    await act(async () => {});
    await remount(`![Claude 候选](${imagePath})`);
    await act(async () => {});

    expect(imageIpc.readFile).toHaveBeenCalledTimes(2);
    expect(container.querySelector("img")?.getAttribute("src")).toBe(candidateUrl);
  });

  it("skips the index scan for a recent miss but still finds a file that appears", async () => {
    const now = vi.spyOn(Date, "now").mockReturnValue(1_000_000);
    try {
      imageIpc.listDir.mockResolvedValue([]);
      imageIpc.listFileIndex.mockResolvedValue([]);
      imageIpc.readFile.mockRejectedValue("not found");
      await renderMarkdown(`![Claude 候选](${imagePath})`);
      await act(async () => {});
      expect(imageIpc.listFileIndex).toHaveBeenCalledTimes(1);

      await remount(`![Claude 候选](${imagePath})`);
      await act(async () => {});
      expect(imageIpc.listFileIndex).toHaveBeenCalledTimes(1);
      expect(container.textContent).toBe("Claude 候选");

      now.mockReturnValue(1_000_000 + 16_000);
      await remount(`![Claude 候选](${imagePath})`);
      await act(async () => {});
      expect(imageIpc.listFileIndex).toHaveBeenCalledTimes(2);

      imageIpc.listDir.mockResolvedValue([dirEntry("claude-candidates.jpg")]);
      imageIpc.readFile.mockResolvedValue(imageFile(candidateUrl));
      await remount(`![Claude 候选](${imagePath})`);
      await act(async () => {});
      expect(container.querySelector("img")?.getAttribute("src")).toBe(candidateUrl);
    } finally {
      now.mockRestore();
    }
  });

  it("reads again when the agent regenerated the image under the same name", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("claude-candidates.jpg", 1)]);
    imageIpc.readFile.mockResolvedValueOnce(imageFile(candidateUrl));
    await renderMarkdown(`![Claude 候选](${imagePath})`);
    await act(async () => {});

    const regenerated = "data:image/jpeg;base64,bmV3";
    imageIpc.listDir.mockResolvedValue([dirEntry("claude-candidates.jpg", 2)]);
    imageIpc.readFile.mockResolvedValueOnce(imageFile(regenerated));
    await remount(`![Claude 候选](${imagePath})`);
    await act(async () => {});

    expect(imageIpc.readFile).toHaveBeenCalledTimes(2);
    expect(container.querySelector("img")?.getAttribute("src")).toBe(regenerated);
  });

  it("falls back to the alt text when the file is not an image or cannot be read", async () => {
    imageIpc.listDir.mockResolvedValue([dirEntry("main.ts"), dirEntry("big.png")]);
    imageIpc.readFile.mockImplementation(async (path: string) => {
      if (path.endsWith("main.ts")) return { kind: "text", text: "x", dataUrl: null, truncated: false };
      throw "image exceeds 5MB preview limit";
    });

    await renderMarkdown("![code](src/main.ts) ![big](img/big.png)");
    await act(async () => {});

    expect(container.querySelector("img")).toBeNull();
    expect(container.textContent).toBe("code big");
  });
});
