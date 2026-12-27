import { fileUrl } from "@/lib/platform";
import type { Plugin } from "unified";

/** A src the webview loads without help: remote, inline, blob, asset protocol. */
const BROWSER_LOADABLE_SRC_RE = /^(?:https?:|data:|blob:|asset:)/i;

/** Any explicit scheme (`file:`, `javascript:`, `vbscript:`, …) is not a path
 *  next to the markdown file. Leaving it unchanged lets the sanitizer decide
 *  whether it may stay (currently: it strips every one of them). */
const EXPLICIT_SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*:/;

/** Only these extensions are worth turning into a file URL — the same allow-list
 *  the backend serves (files::image_content_type), so a preview never asks for a
 *  type the reader will refuse. */
export const IMAGE_EXTENSION_RE = /\.(?:apng|avif|bmp|gif|ico|jpe?g|jpe|png|svg|webp)$/i;

/** Drive-letter, POSIX-root and UNC paths are files, not URL schemes. */
const ABSOLUTE_PATH_RE = /^([a-zA-Z]:[\\/]|\/|\\\\)/;

/**
 * `//host.tld/a.png` — a page address whose scheme the author omitted. Only a
 * dotted host (or `localhost`) counts: a bare `//name/a.png` is a Windows share
 * spelled with forward slashes (`//wsl$/u/a.png`, the WSL plugin's form) and
 * stays a local path. Treating a web address as `\\\\host\\share` sent the
 * backend off to canonicalize a network path before any authorization check and
 * dropped the query string.
 *
 * The port belongs to the host: `//cdn.example.invalid:8443/a.png` is the same
 * page address on another port, not a share called `cdn.example.invalid:8443`.
 * Dropping it turned the image into a file URL and cut `?v=9` off with it.
 */
const SCHEME_RELATIVE_WEB_RE =
  /^\/\/(?:localhost|[^\\/$?#:\s]+\.[^\\/$?#:\s]+)(?::\d+)?(?:[\\/]|$)/i;

/** `//cdn.example.invalid/a.png?v=9` → `https://cdn.example.invalid/a.png?v=9`;
 *  everything else (including a share-spelled `//wsl$/…`) is returned as is. */
export function schemeRelativeToHttps(src: string): string {
  return SCHEME_RELATIVE_WEB_RE.test(src) ? `https:${src}` : src;
}

/** `a/../b` → `b`, `./x` → `x`; keeps drive letters and UNC roots.
 *  Shared with the preview link resolver, which opens files next to the md. */
export function normalizePathSegments(path: string): string {
  // Split the root off before walking the segments: `..` must never delete a
  // drive letter, and a UNC share name (`\\server\share`) is part of the root,
  // not a directory `..` may pop (it used to become `/server/share/…`).
  const unc = path.match(/^[\\/]{2}([^\\/]+)[\\/]+([^\\/]+)(?:[\\/]+|$)/);
  const drive = !unc && path.match(/^[a-zA-Z]:([\\/]+|$)/);
  let root = "";
  let rest = path;
  if (unc) {
    root = `\\\\${unc[1]}\\${unc[2]}`;
    rest = path.slice(unc[0].length);
  } else if (drive) {
    root = drive[0].slice(0, 2);
    rest = path.slice(drive[0].length);
  } else if (path.startsWith("/") || path.startsWith("\\")) {
    root = "/";
  }
  const out: string[] = [];
  for (const seg of rest.split(/[\\/]+/)) {
    if (!seg || seg === ".") continue;
    if (seg === "..") {
      if (out.length > 0 && out[out.length - 1] !== "..") out.pop();
      else if (!root) out.push("..");
      continue;
    }
    out.push(seg);
  }
  if (!root) return out.join("/");
  const sep = unc ? "\\" : "/";
  if (out.length === 0) return root === "/" ? "/" : `${root}${sep}`;
  return `${root}${root.endsWith(sep) ? "" : sep}${out.join(sep)}`;
}

/**
 * Local relative image src → a URL the webview can load, resolved next to the
 * markdown file (`./pic.png`, `../img/a.png`, a bare `pic.png`, `D:/x.png`).
 * Remote, inline, blob and asset srcs pass through untouched, and so do
 * explicit schemes the sanitizer is meant to judge.
 */
export function resolveMarkdownImageSrc(src: string, sourceFilePath: string): string {
  // Loadable srcs come back byte-for-byte: decoding a `data:` or `asset:` URL
  // would rewrite what the webview already accepts.
  if (BROWSER_LOADABLE_SRC_RE.test(src)) return src;
  // A scheme-relative page address goes out as https, query intact — it is not
  // a local path and must never be spelled as one.
  const web = schemeRelativeToHttps(src);
  if (web !== src) return web;
  return localImageUrl(src, sourceFilePath) ?? src;
}

/** Only return URLs built by fileUrl. In particular, a srcset candidate must
 * never fall through as an arbitrary scheme or an app-relative URL. */
function localImageUrl(src: string, sourceFilePath: string): string | null {
  // Drop a real URL suffix from the raw src, *before* decoding: an unencoded
  // `?`/`#` is a query/fragment, while `%23` is a literal `#` in the file name
  // (`ch%231.png` is `ch#1.png`, and stripping after decoding cut it to `ch`).
  const raw = src.replace(/[?#].*$/, "");
  let cleaned: string;
  try {
    cleaned = decodeURIComponent(raw);
  } catch {
    cleaned = raw;
  }
  if (!IMAGE_EXTENSION_RE.test(cleaned)) return null;
  // Absolute before scheme: `D:/x.png` is a drive path, not a `d:` URL.
  if (ABSOLUTE_PATH_RE.test(cleaned)) {
    return fileUrl(normalizePathSegments(cleaned));
  }
  if (EXPLICIT_SCHEME_RE.test(cleaned) || !ABSOLUTE_PATH_RE.test(sourceFilePath)) return null;
  const sepIdx = Math.max(
    sourceFilePath.lastIndexOf("/"),
    sourceFilePath.lastIndexOf("\\"),
  );
  return fileUrl(normalizePathSegments(sourceFilePath.slice(0, sepIdx + 1) + cleaned));
}

interface MarkdownNode {
  type: string;
  url?: string;
  position?: { start: { offset?: number }; end: { offset?: number } };
  children?: MarkdownNode[];
}

/** CommonMark unescapes a pasted pair of leading backslashes to one. Restore
 * the pair only when the Markdown destination actually had it. Leave code,
 * raw HTML, single backslashes and already escaped shares alone. */
export const preserveMarkdownSharePaths: Plugin = () => (tree, file) => {
  const source = String(file);
  if (!source.includes("\\\\")) return;
  function visit(node: MarkdownNode) {
    if (
      (node.type === "image" || node.type === "definition") &&
      node.url && /^\\[^\\/]+[\\/]/.test(node.url) && node.position
    ) {
      const { start, end } = node.position;
      const raw = source.slice(start.offset, end.offset);
      const marker = node.type === "image" ? "](" : "]:";
      const startUrl = raw.indexOf(marker);
      if (startUrl >= 0 && /^\s*<?\\\\[^\\/]/.test(raw.slice(startUrl + marker.length))) {
        node.url = "\\" + node.url;
      }
    }
    node.children?.forEach(visit);
  }
  visit(tree);
};

/** srcset URLs end at whitespace, not at the first comma (queries and data
 * URLs may contain commas). Accept only a width or density descriptor. The
 * sanitizer checks src, but cannot check the URLs inside a srcset string. */
function resolveSrcSet(value: string, localFile: string | null): string {
  const candidates: string[] = [];
  const url = /[^,\s]\S*/g;
  let match;
  while ((match = url.exec(value))) {
    const token = match[0];
    let length = token.length;
    while (token[length - 1] === ",") length--;
    const src = token.slice(0, length);
    let descriptor = "";
    if (src === token) {
      const comma = value.indexOf(",", url.lastIndex);
      const end = comma < 0 ? value.length : comma;
      descriptor = value.slice(url.lastIndex, end).trim();
      url.lastIndex = end;
      if (descriptor && !/^(?:[1-9]\d*w|(?:\d+|\d*\.\d+)x)$/.test(descriptor)) continue;
    }
    const web = schemeRelativeToHttps(src);
    const resolved = /^https:\/\//i.test(web) ? web : localFile && localImageUrl(src, localFile);
    if (resolved) candidates.push(descriptor ? resolved + " " + descriptor : resolved);
  }
  return candidates.join(", ");
}

interface HastNode {
  type: string;
  tagName?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
  value?: string;
}

function resolveImages(node: HastNode, localFile: string | null) {
  let hasPictureSource = false;
  for (const child of node.children ?? []) {
    if (child.tagName !== "img" && child.tagName !== "source") {
      resolveImages(child, localFile);
      continue;
    }
    const props = child.properties ?? {};
    if (typeof props.srcSet === "string") {
      const candidates = resolveSrcSet(props.srcSet, localFile);
      if (candidates) props.srcSet = candidates;
      else delete props.srcSet;
    }
    if (child.tagName === "source") {
      if (node.tagName === "picture" && props.srcSet) hasPictureSource = true;
      continue;
    }
    const src = typeof props.src === "string" ? props.src : "";
    if (localFile !== null) {
      if (src) props.src = resolveMarkdownImageSrc(src, localFile);
      continue;
    }
    const web = schemeRelativeToHttps(src);
    if (/^https:\/\//i.test(web)) {
      props.src = web;
    } else {
      delete props.src;
      // A picture still needs its img for the browser to select a safe source.
      if (!hasPictureSource && !props.srcSet) {
        child.tagName = "span";
        child.children = [{ type: "text", value: String(props.alt ?? "") }];
        child.properties = {};
      }
    }
  }
}

/** Options of {@link markdownImageRehypePlugin}. */
export interface MarkdownImagePluginOptions {
  /** Absolute path of a local document, or null for a remote body. */
  sourceFilePath?: string | null;
}

/**
 * rehype plugin that resolves `img` srcs before the sanitizer runs. It has to
 * run first: Streamdown's default chain ends with `rehype-harden`, which turns
 * `./pic.png` into the drive root `/pic.png` and replaces bare relative or
 * absolute srcs with "[Image blocked: …]" text — before the React `img`
 * override could resolve them (#1502).
 *
 * The directory arrives as a *plugin option* and the function itself is stable
 * on purpose: Streamdown 2.6 caches its unified processor per plugin function
 * name + serialized options (`generateCacheKey`), so a factory closing over the
 * path produced one key for every document and the second preview of the same
 * process rendered `./pic.png` against the first document's directory.
 */
export function markdownImageRehypePlugin(options?: MarkdownImagePluginOptions) {
  const sourceFilePath = options?.sourceFilePath ?? null;
  return (tree: HastNode) => {
    resolveImages(tree, sourceFilePath);
  };
}
