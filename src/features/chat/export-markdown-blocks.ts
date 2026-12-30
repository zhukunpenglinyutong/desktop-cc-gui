import { visit } from "unist-util-visit";
import { unified } from "unified";
import remarkParse from "remark-parse";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";

// Match the reader's syntax so math and footnotes are recognized outside
// literal code. The parser is reused across all turns in the transcript.
const exportParser = unified().use(remarkParse).use(remarkGfm).use(remarkMath).freeze();

// A block that would leak into the next turn consumes the probe heading.
export function closeOpenFence(text: string, scope?: number): string {
  if (!/[\x60~<\[]|\$\$/.test(text)) return text;
  // remark consumes a document BOM, but a BOM inside a turn is literal.
  // Supply a disposable one so the offsets still index the original text.
  const source = text.startsWith("\uFEFF") ? "\uFEFF" + text : text;
  const tree = exportParser.parse(source + "\n\n---\n\n## end");
  const last = tree.children.at(-1);
  let closing = "";
  if (last?.type === "code" || last?.type === "math") {
    closing = /^(\x60{3,}|~{3,}|\${2,})/.exec(text.slice(last.position?.start.offset))?.[1] ?? "";
  } else if (last?.type === "html") {
    const tag = /^<(pre|script|style|textarea)\b/i.exec(last.value)?.[1];
    if (tag) closing = "</" + tag + ">";
    else if (last.value.startsWith("<!--")) closing = "-->";
    else if (last.value.startsWith("<?")) closing = "?>";
    else closing = last.value.startsWith("<![CDATA[") ? "]]>" : ">";
  }

  // Links and footnotes have document scope. Rename only parsed references and
  // definitions, preserving visible labels, inline code and literal examples.
  if (scope !== undefined && text.includes("]:")) {
    const edits: { start: number; end: number; value: string }[] = [];
    const ids = new Map<string, string>();
    visit(tree, (node) => {
      if (node.type !== "definition" && node.type !== "linkReference" && node.type !== "imageReference" &&
          node.type !== "footnoteDefinition" && node.type !== "footnoteReference") return;
      const start = node.position?.start.offset;
      const end = node.position?.end.offset;
      if (node.identifier && start !== undefined && end !== undefined && end <= text.length) {
        const id = ids.get(node.identifier) ?? "turn-" + scope + "-" + ids.size;
        ids.set(node.identifier, id);
        if (node.type === "footnoteReference") {
          edits.push({ start: start + 2, end: end - 1, value: id });
        } else if (node.type === "definition" || node.type === "footnoteDefinition") {
          // An escaped closing bracket can be part of the label itself.
          const label = /^\[(?:\\[\s\S]|[^\]\\])+\]:/.exec(text.slice(start, end));
          const prefix = node.type === "footnoteDefinition" ? 2 : 1;
          if (label) edits.push({ start: start + prefix, end: start + label[0].length - 2, value: id });
        } else {
          // The final label may contain an escaped opening bracket.
          const suffix = node.referenceType === "shortcut" ? ""
            : /\[(?:\\[\s\S]|[^\[\]\\])*\]$/.exec(text.slice(start, end))?.[0];
          if (suffix !== undefined) edits.push({ start: end - suffix.length, end, value: "[" + id + "]" });
        }
      }
    });
    let cursor = 0;
    const parts: string[] = [];
    for (const edit of edits.sort((a, b) => a.start - b.start)) {
      parts.push(text.slice(cursor, edit.start), edit.value);
      cursor = edit.end;
    }
    text = parts.join("") + text.slice(cursor);
  }
  return closing ? text + (text.endsWith("\n") ? "" : "\n") + closing : text;
}
