import { fileUrl } from "@/lib/platform";

/** A src the webview loads without help: remote, inline, blob, asset protocol. */
const BROWSER_LOADABLE_SRC_RE = /^(?:https?:|data:|blob:|asset:)/i;

/** Any explicit scheme (`file:`, `javascript:`, `vbscript:`, …) is not a path
 *  next to the markdown file. Leaving it unchanged lets the sanitizer decide
 *  whether it may stay (currently: it strips every one of them). */
const EXPLICIT_SCHEME_RE = /^[a-zA-Z][a-zA-Z0-9+.-]*:/;

/** Only these extensions are worth turning into a file URL. */
const IMAGE_EXTENSION_RE = /\.(?:apng|avif|bmp|gif|jpe?g|png|svg|webp)(?:[?#].*)?$/i;

/** Drive-letter, POSIX-root and UNC paths are files, not URL schemes. */
const ABSOLUTE_PATH_RE = /^([a-zA-Z]:[\\/]|\/|\\\\)/;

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
  let cleaned: string;
  try {
    cleaned = decodeURIComponent(src);
  } catch {
    cleaned = src;
  }
  if (!IMAGE_EXTENSION_RE.test(cleaned)) return cleaned;
  const pathOnly = cleaned.replace(/[?#].*$/, "");
  // Absolute before scheme: `D:/x.png` is a drive path, not a `d:` URL.
  if (ABSOLUTE_PATH_RE.test(pathOnly)) {
    return fileUrl(normalizePathSegments(pathOnly));
  }
  // `file:`, `javascript:`, `vbscript:` … are the sanitizer's call, not ours.
  if (EXPLICIT_SCHEME_RE.test(cleaned)) return cleaned;
  const sepIdx = Math.max(
    sourceFilePath.lastIndexOf("/"),
    sourceFilePath.lastIndexOf("\\"),
  );
  if (sepIdx <= 0) return cleaned;
  try {
    return fileUrl(
      normalizePathSegments(`${sourceFilePath.slice(0, sepIdx)}/${pathOnly}`),
    );
  } catch {
    return cleaned;
  }
}

interface HastNode {
  type: string;
  tagName?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
}

function resolveImages(node: HastNode, sourceFilePath: string) {
  if (node.type === "element" && node.tagName === "img") {
    const src = node.properties?.src;
    if (typeof src === "string") {
      node.properties = { ...node.properties, src: resolveMarkdownImageSrc(src, sourceFilePath) };
    }
  }
  for (const child of node.children ?? []) resolveImages(child, sourceFilePath);
}

/**
 * rehype plugin that resolves `img` srcs before the sanitizer runs. It has to
 * run first: Streamdown's default chain ends with `rehype-harden`, which turns
 * `./pic.png` into the drive root `/pic.png` and replaces bare relative or
 * absolute srcs with "[Image blocked: …]" text — before the React `img`
 * override could resolve them (#1502).
 */
export function markdownImageRehypePlugin(sourceFilePath: string) {
  return () => (tree: HastNode) => {
    resolveImages(tree, sourceFilePath);
  };
}
