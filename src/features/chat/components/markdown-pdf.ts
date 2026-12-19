import type rehypeHighlight from "rehype-highlight";
import { transformMarkdownUrl } from "./markdown-url";

type Transform = ReturnType<typeof rehypeHighlight>;
type Element = Extract<Parameters<Transform>[0]["children"][number], { type: "element" }>;

/** Only local PDF destinations. Never reinterpret a web URL or blocked
 * scheme as a path. Keep filename escapes until resolveFilePath. */
export function localPdfPath(url: string): string | null {
  const path = url.replace(/[?#].*$/, "");
  if (!/\.pdf$/i.test(path)) return null;
  let decoded: string;
  try {
    decoded = decodeURIComponent(path);
  } catch {
    return null;
  }
  if (/^[a-z][\w+.-]*:/i.test(decoded) && !/^[a-z]:\//i.test(decoded)) return null;
  if (/^(?:[/\\]{2}|~[/\\])|(^|[/\\])\.\.([/\\]|$)|[\0\r\n]/.test(decoded)) return null;
  return path;
}

/** Mark attachment-only paragraphs before streaming reveal wraps whitespace
 * in spans. Keep links embedded in sentences and linked thumbnails intact. */
export function chatPdfAttachments(): Transform {
  return (tree, file) => {
    if (!/\.pdf/i.test(String(file))) return;
    for (const block of tree.children) {
      if (block.type !== "element" || block.tagName !== "p") continue;
      const attachments: { node: Element; path: string }[] = [];
      const standalone = block.children.every(node => {
        if (node.type === "text") return !node.value.trim();
        if (node.type !== "element") return false;
        if (node.tagName === "br") return true;
        const image = node.tagName === "img";
        if (!image && (node.tagName !== "a" || node.children.some(c => c.type !== "text"))) return false;
        const url = image ? node.properties.src : node.properties.href;
        const path = typeof url === "string" && localPdfPath(transformMarkdownUrl(url));
        if (!path) return false;
        attachments.push({ node, path });
        return true;
      });
      if (!standalone) continue;
      for (const { node, path } of attachments) {
        if (node.properties.alt) node.children = [{ type: "text", value: String(node.properties.alt) }];
        node.tagName = "a";
        node.properties = { href: path, className: ["md-pdf-link"] };
      }
    }
  };
}
