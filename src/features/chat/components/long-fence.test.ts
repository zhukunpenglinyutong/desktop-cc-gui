import * as fc from "fast-check";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import { expect, it } from "vitest";
import { readLongFence } from "./long-fence";
import { prepareMathText } from "./math-delimiters";

function reference(text: string) {
  return renderToStaticMarkup(createElement(ReactMarkdown, {
    remarkPlugins: [remarkGfm, remarkMath],
  }, text));
}

function compare(source: string) {
  const text = prepareMathText(source);
  const fence = readLongFence(text);
  expect(fence).toBeDefined();
  const { language, value, closed, tail } = fence!;
  expect(tail.trim()).toBe("");
  const code = createElement("code", { className: "language-" + language }, value);
  expect(renderToStaticMarkup(createElement("pre", null, code))).toBe(reference(text));
  // A paragraph appended after the fence can only escape a closed block.
  expect(closed).toBe(reference(text + "\n\nprobe").endsWith("<p>probe</p>"));
}

it("matches ReactMarkdown for growing code, final newlines and trailing blank lines", () => {
  const piece = fc.constantFrom(
    "中文", "👩‍💻", "e\u0301", "\t", "\n", " ", "\\[x\\]", "$x$", "<img src=x>", "&amp;", "`x`",
  );
  fc.assert(fc.property(
    fc.constantFrom("```", "~~~"),
    fc.constantFrom("ts", "c++", "unknown-ccgui", "Lang_2"),
    fc.array(piece, { maxLength: 10 }),
    fc.integer({ min: 0, max: 3 }),
    (marker, lang, pieces, blankLines) => {
      const open = marker + lang + "\n代码" + pieces.join("") + "\n".repeat(blankLines);
      compare(open);
      compare(open + "\n" + marker + "\n".repeat(blankLines));
    },
  ), { seed: 771, numRuns: 40 });
});

it("matches the parser when a packet ends inside an emoji or a possible closer", () => {
  const tail = "🙂\n```x";
  for (let end = 1; end <= tail.length; end++) {
    compare("```ts\nconst x = 1; // " + tail.slice(0, end));
  }
});

it.each([
  "```math\nx", "```ts title\nx", "```ts\nx\r\ny", "```ts\nx\0", "```ts\nx\uE000",
])("defers special input to the full parser (%j)", source => {
  expect(readLongFence(prepareMathText(source))).toBeUndefined();
});

it.each(["```ts\nx\n```\n后文", "~~~ts\nx\n   ~~~~\t\n\n后文", "```ts\nx\n```\n[link][r]\n\n[r]: https://example.com"])(
  "preserves the following block and reference resolution (%j)", source => {
    const fence = readLongFence(source)!;
    expect(fence.closed).toBe(true);
    expect(fence.value).toBe("x\n");
    expect(reference(source)).toBe('<pre><code class="language-ts">x\n</code></pre>\n' + reference(fence.tail));
  },
);
