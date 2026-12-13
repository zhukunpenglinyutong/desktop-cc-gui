import assert from "node:assert/strict";
import test from "node:test";
import * as fc from "fast-check";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeHighlight from "rehype-highlight";
import { createCachedHighlighter } from "../src/features/chat/components/cached-highlight.ts";

function render(text: string, plugin = createCachedHighlighter(), streaming = false) {
  return renderToStaticMarkup(createElement(Markdown, {
    remarkPlugins: [remarkGfm], rehypePlugins: [[plugin, { streaming }]] }, text));
}
function reference(text: string, highlight = true) {
  return renderToStaticMarkup(createElement(Markdown, {
    remarkPlugins: [remarkGfm], rehypePlugins: highlight ? [rehypeHighlight] : [] }, text));
}

const fixtures = [
  "```js\nconst x = '<script>alert(1)</script>';\n```",
  "~~~typescript\nconst x: number = 1;\n~~~~",
  "````js\nconst x = `hello`;\n```\n````",
  "```unknown-language\nconst x=1;\n```",
  "```text\n<script>alert('x')</script>\n```",
  "```\n/tmp/file.ts\n```",
  "> ```js\n> const x=1;\n> ```",
  "- list\n\n  ```python\n  print('hi')\n  ```",
  "    const x = 1;\n\nparagraph",
  "```js\r\nconst x=1;\r\n```\r\n",
  "| Name | Value |\n| --- | --- |\n| x | `1` |\n\n[ref][r]\n\n[r]: https://example.com\n\n```js\nx()\n```",
];

test("settled output exactly matches original highlighter across Markdown syntax", () => {
  const plugin = createCachedHighlighter();
  for (const text of fixtures) {
    assert.equal(render(text, plugin), reference(text));
    assert.equal(render(text, plugin), reference(text));
  }
});

test("arbitrary streaming cuts and cache evictions preserve settled Markdown", () => {
  const fragment = fc.constantFrom(...fixtures, "你好👩‍💻", "[ref][late]", "[late]: https://example.com");
  fc.assert(fc.property(
    fc.array(fragment, { minLength: 2, maxLength: 6 }),
    fc.array(fc.nat(), { minLength: 1, maxLength: 4 }),
    (parts, cuts) => {
      const text = parts.join("\n\n");
      const plugin = createCachedHighlighter(undefined, { entries: 2, characters: 160 });
      const offsets = cuts.map(n => n % text.length).sort((a, b) => a - b);
      for (const end of offsets) render(text.slice(0, end), plugin, true);
      assert.equal(render(text, plugin), reference(text));
    },
  ), { seed: 710, numRuns: 32 });
});

test("complete fences highlight during streaming, incomplete fences remain plain and settle correctly", () => {
  for (const complete of fixtures.slice(0, 6)) {
    assert.equal(render(complete, createCachedHighlighter(), true), reference(complete));
  }
  for (const text of ["```js\nconst x=1", "````js\nconst x=1\n```", "~~~js\nconst x=1\n```", "> ```js\n> x()"]) {
    const plugin = createCachedHighlighter();
    assert.equal(render(text, plugin, true), reference(text, false));
    assert.equal(render(text, plugin, false), reference(text));
  }
});

test("later reference definitions and GFM tables still update the whole document", () => {
  const plugin = createCachedHighlighter();
  const prefix = "[reference][r]\n\n```js\nconst x=1;\n```\n\n";
  for (const suffix of ["", "[r]: https://example.com\n", "[r]: https://example.org\n\n|a|b|\n|-|-|\n|1|2|\n"]) {
    assert.equal(render(prefix + suffix, plugin, true), reference(prefix + suffix));
  }
});

test("unchanged blocks reuse highlighting, changed code/language invalidates it", () => {
  let calls = 0;
  const real = rehypeHighlight();
  const plugin = createCachedHighlighter((tree, file) => { calls++; return real(tree, file); });
  const code = "```js\nconst x=1;\n```";
  render(code, plugin, true);
  render(code + "\n\nmore text", plugin, true);
  render(code, plugin, false);
  assert.equal(calls, 1);
  render(code.replace("x=1", "x=2"), plugin, true);
  render(code.replace("js", "python"), plugin, true);
  assert.equal(calls, 3);
});

test("cache eviction and oversized blocks retain identical output", () => {
  let calls = 0;
  const real = rehypeHighlight();
  const plugin = createCachedHighlighter((tree, file) => { calls++; return real(tree, file); }, {entries:1, characters:100});
  const a = "```js\na()\n```", b = "```js\nb()\n```";
  for (const text of [a,b,a,"```js\n" + "const x=1;\n".repeat(100) + "```",a]) {
    assert.equal(render(text, plugin), reference(text));
  }
  assert.equal(calls, 4);
});

test("reveal wrapping preserves code cache, tables, inline paths and visible text", async () => {
  const { createRevealPlan } = await import("../src/features/chat/components/reveal-plan.ts");
  const cached = createCachedHighlighter();
  const text = "**你好 👩‍💻** `src/app.ts`\n\n```js\nconst x = '<script>';\n```\n\n|a|b|\n|-|-|\n|1|2|\n\n[link](https://example.com)";
  const plan = createRevealPlan();
  const html = renderToStaticMarkup(createElement(Markdown, {
    remarkPlugins: [remarkGfm], rehypePlugins: [[cached, {streaming:false}], plan.plugin] }, text));
  const unwrapped = html.replace(/<span data-stream-start="\d+">([^<]*(?:&[^;]+;[^<]*)*)<\/span>/g, "$1");
  assert.equal(unwrapped, reference(text));
  assert.ok(plan.text.includes("你好 👩‍💻"));
  assert.ok(plan.text.includes("src/app.ts"));
  assert.ok(plan.text.includes("const x = '<script>';"));
  // Wrapping must not modify shared highlighted children in the cache.
  assert.equal(render(text, cached), reference(text));
});

test("external mutating rehype plugins cannot accumulate changes with caching disabled", () => {
  const highlighter = createCachedHighlighter(undefined, { entries: 0, characters: 256_000 });
  const mutate = () => (tree: any) => {
    const code = tree.children.find((n: any) => n.tagName === "pre").children[0];
    code.children.push({ type: "text", value: " plugin suffix" });
  };
  const renderWithPlugin = () => renderToStaticMarkup(createElement(Markdown, {
    rehypePlugins: [highlighter, mutate] }, "```js\nconst x = 1;\n```"));
  const first = renderWithPlugin();
  assert.equal(renderWithPlugin(), first);
  assert.equal((first.match(/plugin suffix/g) ?? []).length, 1);
});

test("live Markdown parts preserve the full document's markup and reveal offsets after every update", async () => {
  const { planLiveMarkdown } = await import("../src/features/chat/components/live-markdown.ts");
  const { createRevealPlan } = await import("../src/features/chat/components/reveal-plan.ts");
  const renderPart = (source: string, plan: ReturnType<typeof createRevealPlan>) =>
    renderToStaticMarkup(createElement(Markdown, {
      remarkPlugins: [remarkGfm],
      rehypePlugins: [[createCachedHighlighter(), { streaming: true }], plan.plugin],
    }, source));
  function compare(...snapshots: string[]) {
    let previous: ReturnType<typeof planLiveMarkdown> | undefined;
    for (const source of snapshots) {
      const next = planLiveMarkdown(source, previous);
      const html = next.parts.map(part => renderPart(part.source, part.plan)).join("");
      const whole = createRevealPlan();
      assert.equal(html, renderPart(source, whole));
      assert.equal(next.text, whole.text);
      previous = next;
    }
    return previous!;
  }

  const intro = "文".repeat(1100) + " **👩‍💻 e\u0301**";
  const table = intro + "\n\n|a|b|\n|-|-|\n|中|`1`|";
  const code = table + "\n\n" + intro + "\n\n```js\nconst x = 1;\n```";
  const full = code + "\n\n最后 👋";
  // Require real splits so the equivalence check cannot pass by always
  // replaying the whole source. Edit and truncate already published parts.
  const split = compare(table, code, full);
  assert.equal(split.parts.length, 3);
  compare(table, code, full, full.replace("中", "改"), intro, intro + "\n\n续写");

  const refs = intro + " [x y] [link][r] 说明[^note]";
  // A provisional paragraph can disappear once it becomes a definition.
  // It must not leave a stray separator at the end of the document.
  const provisional = intro + "\n\n[late]";
  compare(intro, provisional, provisional + ": https://example.org", provisional + ": https://example.org\n\n末段");
  compare(intro, intro + "\n\n[^a]: unreferenced");
  const pending = refs + "\n\n下一段";
  for (const definition of ["[x\ny]: https://example.org", "> [r]: https://example.org", "[^note]: 注释"]) {
    compare(refs, pending, pending + "\n\n" + definition);
  }
  for (const [end, continuation] of [
    ["    one", "    two"], ["- item", "  continuation"], ["<script>", "text\n</script>"],
    ["````js\none\n```", "two\n````"], ["~~~ts\nx\n~~~\u00a0", "y\n~~~"], ["段落", "\uFEFF# heading"],
  ]) {
    const first = intro + "\n\n" + end;
    compare(first, first + "\n\n" + continuation);
  }
  // Packets may cut a CRLF pair or the indentation that turns the next
  // block into code. The split must not swallow those spaces.
  fc.assert(fc.property(
    fc.constantFrom("\n\n", "\r\n\r\n", "\n \n"),
    fc.constantFrom("    indented", "\tcode", "  - item", "   # heading"),
    fc.integer({ min: 0, max: 8 }),
    (gap, tail, cut) => {
      const suffix = gap + tail;
      compare(intro, intro + suffix.slice(0, cut), intro + suffix);
    },
  ), { seed: 823, numRuns: 16 });
});
