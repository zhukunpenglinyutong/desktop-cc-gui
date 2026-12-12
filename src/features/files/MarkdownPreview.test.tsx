import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

// Tauri 2's asset protocol on Windows (tauri src/webview/mod.rs): absolute
// path → `http://asset.localhost/<encodeURIComponent(path)>`. `isWeb` is read
// when `@/lib/platform` is first imported, so the stub must exist before that
// import: `vi.hoisted` runs ahead of the module graph. Local preview images
// no longer ride that protocol (the app serves them itself, see
// src-tauri/src/scoped_asset.rs), so the URLs below are built by `fileUrl` and
// the prefix is taken from it instead of hard-coded.
vi.hoisted(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
    convertFileSrc: (path: string) => `http://asset.localhost/${encodeURIComponent(path)}`,
    transformCallback: () => 1,
    invoke: () => Promise.resolve(null),
  };
});

import type { FileContent } from "@/lib/ipc";
import { fileUrl } from "@/lib/platform";
import { MarkdownPreview } from "./MarkdownPreview";
import { installFilesBridge, readRemoteAware } from "./remote-files";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const SOURCE_PATH = "D:\\proj\\README.md";

/** The markdown file lives next to `D:\proj`, so relative images resolve there. */
const DOC = `![bare](pic.png)

![dot](./pic.png)

![parent](../img/a.png)

![space](<./my pic.png>)

![cjk](./我的图.png)

![abs](D:/proj/abs.png)

![remote](https://example.com/a.png)

![titled](./pic.png "说明标题")

![script](javascript:alert(1))

![data](data:text/html;base64,PHNjcmlwdD4=)

<img src="vbscript:msgbox(1)" alt="vb">

<img src="file:///C:/x.png" alt="rawfile">

[文档](./plan.md)
`;

const ASSET_PREFIX = fileUrl("");

function assetPath(src: string | null): string | null {
  if (!src || !src.startsWith(ASSET_PREFIX)) return null;
  return decodeURIComponent(src.slice(ASSET_PREFIX.length));
}

describe("MarkdownPreview image sources", () => {
  let container: HTMLDivElement | null = null;
  let root: Root | null = null;

  afterEach(async () => {
    if (root) await act(async () => root?.unmount());
    container?.remove();
    root = null;
    container = null;
  });

  /** Mount one preview, let Streamdown's static pass run, then unmount. */
  async function mount(path: string, draft: string): Promise<HTMLDivElement> {
    const element = document.createElement("div");
    document.body.appendChild(element);
    const mounted = createRoot(element);
    await act(async () => {
      mounted.render(<MarkdownPreview path={path} draft={draft} />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 250));
    });
    if (root) await act(async () => root?.unmount());
    root = mounted;
    container = element;
    return element;
  }

  it("resolves local image paths next to the markdown file and keeps remote ones", async () => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root?.render(<MarkdownPreview path={SOURCE_PATH} draft={DOC} />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 250));
    });

    // Images whose src the sanitizer stripped (the dangerous ones below) are
    // not "rendered": only the loadable set counts here.
    const imgs = [...container.querySelectorAll("img")].filter((node) =>
      Boolean(node.getAttribute("src")),
    );
    const byAlt = new Map(imgs.map((node) => [node.getAttribute("alt"), node]));

    // Every local form the issue reported must now reach an asset URL; before
    // the fix `pic.png` / `D:/…` were replaced by "[Image blocked: …]" text and
    // `./pic.png` became the drive root `/pic.png`.
    expect(container.textContent).not.toContain("Image blocked");
    expect(imgs).toHaveLength(8);

    expect(assetPath(byAlt.get("bare")?.getAttribute("src") ?? null)).toBe("D:/proj/pic.png");
    expect(assetPath(byAlt.get("dot")?.getAttribute("src") ?? null)).toBe("D:/proj/pic.png");
    expect(assetPath(byAlt.get("parent")?.getAttribute("src") ?? null)).toBe("D:/img/a.png");
    expect(assetPath(byAlt.get("space")?.getAttribute("src") ?? null)).toBe("D:/proj/my pic.png");
    expect(assetPath(byAlt.get("cjk")?.getAttribute("src") ?? null)).toBe("D:/proj/我的图.png");
    expect(assetPath(byAlt.get("abs")?.getAttribute("src") ?? null)).toBe("D:/proj/abs.png");

    // Remote images are handed to the webview untouched.
    expect(byAlt.get("remote")?.getAttribute("src")).toBe("https://example.com/a.png");

    // alt / title survive the rewrite.
    expect(byAlt.get("titled")?.getAttribute("title")).toBe("说明标题");

    // Non-image nodes are untouched: the relative link keeps its own href and
    // resolves to the file next to the markdown file.
    const link = container.querySelector('a[href="./plan.md"]');
    expect(link?.getAttribute("title")).toBe("D:/proj/plan.md");
  }, 60_000);

  it("never lets dangerous image URLs reach the DOM", async () => {    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root?.render(<MarkdownPreview path={SOURCE_PATH} draft={DOC} />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 250));
    });

    const urls = [...container.querySelectorAll("[src]")].map((node) => node.getAttribute("src") ?? "");
    for (const url of urls) {
      expect(url).not.toMatch(/^(?:javascript:|vbscript:|file:|data:text)/i);
      expect(url).not.toContain("msgbox");
    }
  }, 60_000);

  // Switching files inside one preview instance (same tab, only `path` moves)
  // used to keep the first document's directory: every image and relative link
  // in the second file resolved against the first file's folder.
  it("re-resolves images and links when the same instance switches file", async () => {
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    const draft = "![p](./pic.png)\n\n[d](./plan.md)\n";

    await act(async () => {
      root?.render(<MarkdownPreview path="D:\\first\\intro.md" draft={draft} />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 250));
    });
    expect(assetPath(container.querySelector("img")?.getAttribute("src") ?? null)).toBe(
      "D:/first/pic.png",
    );

    await act(async () => {
      root?.render(<MarkdownPreview path="D:\\second\\README.md" draft={draft} />);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 250));
    });
    expect(assetPath(container.querySelector("img")?.getAttribute("src") ?? null)).toBe(
      "D:/second/pic.png",
    );
    expect(container.querySelector('a[href="./plan.md"]')?.getAttribute("title")).toBe(
      "D:/second/plan.md",
    );
  }, 60_000);

  // A document served by the remote (WSL) reader has no local directory the
  // images could live in, and remote images are not supported yet: the preview
  // must show the alt text instead of pointing a ccgui-asset URL at a path that
  // exists on the other host only.
  it("shows alt text instead of images for a remotely served document", async () => {
    const remotePath = "//wsl$/home/u/README.md";
    installFilesBridge(async () => {});
    const remoteText = (body: string): FileContent => ({
      kind: "text",
      text: body,
      dataUrl: null,
      truncated: false,
    });
    window.__ccguiFiles?.registerRemoteFileReader(async () => remoteText("remote"));
    await readRemoteAware(remotePath, async () => remoteText("local"));
    expect(window.__ccguiFiles?.isRemote(remotePath)).toBe(true);

    const element = await mount(remotePath, "![示意图](./pic.png)\n");
    expect(element.querySelector("img")).toBeNull();
    expect(element.textContent).toContain("示意图");

    window.__ccguiFiles?.registerRemoteFileReader(null);
  }, 60_000);

  // Streamdown 2.6 caches its unified processor per plugin *function name* + the
  // serialized options (dist/chunk-*.js `generateCacheKey`). A resolver closure
  // over the file path produced the same key for every document, so the second
  // preview of the same process rendered `./pic.png` against the *first*
  // document's directory — even when the first document had no images at all.
  it("resolves a second document's images against its own directory", async () => {
    await mount(
      "D:\\first\\intro.md",
      "没有任何图片的文档\n",
    );

    const second = await mount(
      "D:\\second\\README.md",
      "![p](./pic.png)\n",
    );
    const img = second.querySelector("img");
    expect(img).not.toBeNull();
    expect(assetPath(img?.getAttribute("src") ?? null)).toBe("D:/second/pic.png");
  }, 60_000);
});
