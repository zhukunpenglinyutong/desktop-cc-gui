import { container, root, renderMarkdown, renderStream } from "./markdown-test-driver";
import { describe, expect, it, vi } from "vitest";
import { act } from "react";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import ReactMarkdown from "react-markdown";
import { copyText } from "@/lib/clipboard";
import Markdown from "./Markdown";
import { TimelineVisibleContext } from "./timeline-visibility";
import { markdownRegistry } from "@ccgui/plugin-sdk";
import type { Disposer } from "@ccgui/plugin-sdk";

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
