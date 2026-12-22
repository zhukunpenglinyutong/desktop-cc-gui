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
  async function mount(
    path: string,
    draft: string,
    remote = false,
  ): Promise<HTMLDivElement> {
    const element = document.createElement("div");
    document.body.appendChild(element);
    const mounted = createRoot(element);
    await act(async () => {
      mounted.render(<MarkdownPreview path={path} draft={draft} remote={remote} />);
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

  it("never lets dangerous image URLs reach the DOM", async () => {
    container = document.createElement("div");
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

  it("changes the image source policy even when the file and text stay identical", async () => {
    const draft = "![nearby](./pic.png)";
    const element = await mount(SOURCE_PATH, draft);
    const src = () => element.querySelector("img")?.getAttribute("src");
    expect(src()).toBe(fileUrl("D:/proj/pic.png"));
    await act(async () => {
      root?.render(<MarkdownPreview path={SOURCE_PATH} draft={draft} remote />);
    });
    expect(src()).toBeUndefined();
    expect(element.textContent).toContain("nearby");
    await act(async () => {
      root?.render(<MarkdownPreview path={SOURCE_PATH} draft={draft} />);
    });
    expect(src()).toBe(fileUrl("D:/proj/pic.png"));
  });

  it("resolves picture and img candidates without splitting commas inside URLs", async () => {
    const element = await mount(SOURCE_PATH, [
      '<picture>',
      '<source media="(min-width: 1px)" type="image/webp" srcset="./a.webp 1x, ../图%202.webp 2x">',
      '<source srcset="./logo.png, https://example.invalid/p?a=1,2 2x">',
      '<img alt="fallback" src="./pic.png" sizes="50vw" srcset="./a.png 400w, ./b.png 800w">',
      '</picture>',
    ].join(""));
    const [first, second] = element.querySelectorAll("source");
    expect(first.getAttribute("srcset")).toBe(
      fileUrl("D:/proj/a.webp") + " 1x, " + fileUrl("D:/图 2.webp") + " 2x",
    );
    expect(first.getAttribute("media")).toBe("(min-width: 1px)");
    expect(first.getAttribute("type")).toBe("image/webp");
    expect(second.getAttribute("srcset")).toBe(
      fileUrl("D:/proj/logo.png") + ", https://example.invalid/p?a=1,2 2x",
    );
    const img = element.querySelector("img")!;
    expect(img.getAttribute("src")).toBe(fileUrl("D:/proj/pic.png"));
    expect(img.getAttribute("sizes")).toBe("50vw");
    expect(img.getAttribute("srcset")).toBe(
      fileUrl("D:/proj/a.png") + " 400w, " + fileUrl("D:/proj/b.png") + " 800w",
    );
  });

  it("drops unusable candidates so that a valid fallback can load", async () => {
    const element = await mount(SOURCE_PATH, [
      '<picture><source srcset="file:///tmp/a.png, data:image/png;base64,AAAA 2x">',
      '<source srcset="asset://localhost/a.png, ./note.txt 2x, ./bad.png bogus">',
      '<img src="./fallback.png" srcset="javascript:alert(1) 1x, blob:abc 2x"></picture>',
    ].join(""));
    expect(element.querySelector("[srcset]")).toBeNull();
    expect(element.querySelector("img")?.getAttribute("src")).toBe(fileUrl("D:/proj/fallback.png"));
  });

  it("keeps only HTTPS candidates and fallback URLs in remote pictures", async () => {
    const element = await mount(SOURCE_PATH, [
      '<picture><source srcset="pic.png 1x, //cdn.example.invalid:8443/dark.png?v=2 2x">',
      '<img src="https://example.invalid/fallback.png" srcset="/tmp/a.png 2x"></picture>',
    ].join(""), true);
    expect(element.querySelector("source")?.getAttribute("srcset")).toBe(
      "https://cdn.example.invalid:8443/dark.png?v=2 2x",
    );
    const img = element.querySelector("img")!;
    expect(img.getAttribute("src")).toBe("https://example.invalid/fallback.png");
    expect(img.hasAttribute("srcset")).toBe(false);
  });

  it("keeps the img needed by a remote picture without loading its local fallback", async () => {
    const element = await mount(SOURCE_PATH, [
      '<picture><source srcset="https://example.invalid/logo.png">',
      '<img alt="logo" src="./fallback.png"></picture>',
      '<picture><source srcset="./alt.png"><img alt="local only" src="/local.png"></picture>',
    ].join(""), true);
    const [online, blocked] = element.querySelectorAll("picture");
    expect(online.querySelector("source")?.getAttribute("srcset")).toBe("https://example.invalid/logo.png");
    expect(online.querySelector("img")?.alt).toBe("logo");
    expect(online.querySelector("[src]")).toBeNull();
    expect(blocked.querySelector("[src], [srcset]")).toBeNull();
    expect(blocked.textContent).toBe("local only");
  });

  it("preserves pasted UNC destinations, including references, without promoting a single slash", async () => {
    const unc = "\\\\server\\share\\pic.png";
    const element = await mount(SOURCE_PATH, [
      '![paste](' + unc + ' "title")',
      "![brackets](<" + unc + ">)",
      "![escaped](\\\\" + unc + ")",
      "![reference][logo]",
      "[logo]: " + unc,
      "![single](\\server\\share\\pic.png)",
      "![forward](//server/share/pic.png)",
      '<img alt="raw" src="' + unc + '">',
    ].join("\n\n"));
    const paths = [...element.querySelectorAll("img")].map((img) => assetPath(img.getAttribute("src")));
    expect(paths).toEqual([unc, unc, unc, unc, "D:/proj/server/share/pic.png", unc, unc]);
  });

  const remoteText = (body: string): FileContent => ({
    kind: "text",
    text: body,
    dataUrl: null,
    truncated: false,
  });

  // A document served by the remote (WSL) reader has no local directory the
  // images could live in, and remote images are not supported yet: the preview
  // shows the alt text instead of pointing a ccgui-asset URL at a path that
  // exists on the other host only.
  //
  // Which surface a document gets decides *from that document*, not from a
  // path-keyed reader set: unregistering the reader (or having it decline a
  // path it served before) left `remotePaths` and the body out of step, and the
  // preview then picked the wrong one for whichever body was actually on
  // screen. `EditorPane` passes `content.readOnly` — the source the reader
  // stamped on the body it returned.
  it("keeps the remote body's images as alt text after the reader is gone", async () => {
    const remotePath = "//wsl$/home/u/README.md";
    installFilesBridge(async () => {});
    window.__ccguiFiles?.registerRemoteFileReader(async () => remoteText("remote"));
    const loaded = await readRemoteAware(remotePath, async () => remoteText("local"));
    expect(loaded.readOnly).toBe(true);
    window.__ccguiFiles?.registerRemoteFileReader(null);
    expect(window.__ccguiFiles?.isRemote(remotePath)).toBe(false);

    const element = await mount(remotePath, "![示意图](./pic.png)\n", loaded.readOnly === true);
    expect(element.querySelector("img")).toBeNull();
    expect(element.textContent).toContain("示意图");
  }, 60_000);

  it("shows local images once the reader stops claiming the path", async () => {
    const path = "D:\\proj\\README.md";
    installFilesBridge(async () => {});
    let serve = true;
    window.__ccguiFiles?.registerRemoteFileReader(async () =>
      serve ? remoteText("remote") : null,
    );
    const remoteLoad = await readRemoteAware(path, async () => remoteText("local"));
    expect(remoteLoad.readOnly).toBe(true);

    serve = false;
    const localLoad = await readRemoteAware(path, async () => remoteText("local"));
    expect(localLoad.readOnly).toBeUndefined();
    expect(window.__ccguiFiles?.isRemote(path)).toBe(true);

    const element = await mount(path, "![示意图](./pic.png)\n", localLoad.readOnly === true);
    expect(assetPath(element.querySelector("img")?.getAttribute("src") ?? null)).toBe(
      "D:/proj/pic.png",
    );

    window.__ccguiFiles?.registerRemoteFileReader(null);
  }, 60_000);

  // One source per image: a remote document's *relative* images move to alt
  // text, but an https address was always loaded by the webview itself and keeps
  // rendering. Replacing every `img` in a remote document removed images that
  // the target branch still showed.
  it("keeps https images inside a remotely served document", async () => {
    const doc = [
      "![远程](https://cdn.example.com/a.png)",
      "![相对](./pic.png)",
      "![端口](//cdn.example.invalid:8443/assets/logo.png?v=9)",
      "",
      "[带端口的链接](//cdn.example.invalid:8443/doc.html?q=1)",
      "",
    ].join("\n");
    const element = await mount("//wsl$/home/u/README.md", doc, true);

    const srcs = [...element.querySelectorAll("img")].map((node) => node.getAttribute("src"));
    expect(srcs).toEqual([
      "https://cdn.example.com/a.png",
      "https://cdn.example.invalid:8443/assets/logo.png?v=9",
    ]);
    expect(element.textContent).toContain("相对");

    // A clickable link keeps host, port and query too — it opens in the
    // browser, not as a file next to the markdown.
    expect(
      element.querySelector("a")?.getAttribute("href"),
    ).toBe("https://cdn.example.invalid:8443/doc.html?q=1");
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
