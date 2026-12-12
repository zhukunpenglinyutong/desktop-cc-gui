import type rehypeHighlight from "rehype-highlight";
import { closedFence } from "./cached-highlight.ts";
type Transform = ReturnType<typeof rehypeHighlight>;
type Tree = Parameters<Transform>[0];
type Element = Extract<Tree["children"][number], { type: "element" }>;

// A late link or footnote definition can rewrite an earlier reference.
// Keep potential references and their definitions in the growing tree.
// Skip top-level code, where brackets can only be literal.
function mayHaveReferences(tree: Tree, source: string) {
  let bracket = source.indexOf("[");
  if (bracket < 0) return false;
  for (const node of tree.children) {
    if (node.type !== "element" || node.tagName !== "pre") continue;
    const start = node.position?.start.offset;
    const end = node.position?.end.offset;
    if (start == null || end == null || bracket < start) return true;
    if (bracket < end) bracket = source.indexOf("[", end);
    if (bracket < 0) return false;
  }
  return true;
}

/** This plan belongs to one committed Markdown snapshot. Clone highlighted
 * trees before wrapping: their children may be shared by the highlight cache.
 * Never insert spans between table rows/cells or other structural elements.
 */
export function createRevealPlan(start = 0, prependSeparator = false) {
  const plan = { text: "", blockEnd: undefined as number | undefined, plugin: () => transform };
  const textParents = new Set(["p", "span", "strong", "em", "del", "a", "code", "h1", "h2", "h3", "h4", "h5", "h6", "li", "td", "th", "blockquote", "div"]);
  /** Typeset math must not be touched: wrapping text inside KaTeX's own spans
   *  injects elements its layout CSS does not expect (it addresses children
   *  by position and class), and a formula is atomic — it can never be
   *  revealed character by character anyway. */
  const isOpaque = (node: Element) => {
    const classes = (node.properties?.className as unknown[]) ?? [];
    return classes.some(
      (name) => name === "katex" || name === "katex-display" || name === "katex-html",
    );
  };
  const transform: Transform = (tree, file) => {
    // Only record a boundary the parser actually recognized at the root.
    // Lists, indented code and unclosed fences can continue across blanks.
    const last = tree.children.at(-1);
    const stable = last?.type === "element" && (
      last.tagName === "p" || last.tagName === "table" || /^h[1-6]$/.test(last.tagName) ||
      (last.tagName === "pre" && typeof file.value === "string" && closedFence(last, file.value))
    );
    plan.blockEnd = stable && typeof file.value === "string" && !mayHaveReferences(tree, file.value)
      ? last.position?.end.offset : undefined;
    let offset = start;
    const parts: string[] = [];
    function children(parent: Tree | Element): Element["children"] {
      return parent.children.map(node => {
        if (node.type === "element") {
          if (isOpaque(node)) return node;
          return { ...node, children: children(node) };
        }
        if (node.type !== "text" || parent.type !== "element" || !textParents.has(parent.tagName)) return node;
        const start = offset;
        offset += node.value.length;
        parts.push(node.value);
        return { type: "element", tagName: "span", properties: { dataStreamStart: start }, children: [node] } as Element;
      }) as Element["children"];
    }
    tree.children = children(tree);
    // ReactMarkdown separates top-level blocks with a newline. A tail
    // containing only definitions renders nothing and needs no separator.
    if (prependSeparator && tree.children.length) {
      tree.children.unshift({ type: "text", value: "\n" });
    }
    plan.text = parts.join("");
  };
  return plan;
}
