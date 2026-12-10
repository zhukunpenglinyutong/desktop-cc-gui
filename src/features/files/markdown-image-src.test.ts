import { describe, expect, it, vi } from "vitest";

// Tauri 2's asset protocol on Windows (tauri src/webview/mod.rs): absolute
// path → `http://asset.localhost/<encodeURIComponent(path)>`. `isWeb` is read
// when `@/lib/platform` is first imported, so the stub must exist before that
// import: `vi.hoisted` runs ahead of the module graph.
vi.hoisted(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {
    convertFileSrc: (path: string) => `http://asset.localhost/${encodeURIComponent(path)}`,
  };
});

import { resolveMarkdownImageSrc } from "./markdown-image-src";

const PREFIX = "http://asset.localhost/";
const SOURCE = "D:\\proj\\README.md";

/** Asset URL → the absolute file path the webview would read. */
function assetPath(src: string): string {
  expect(src.startsWith(PREFIX)).toBe(true);
  return decodeURIComponent(src.slice(PREFIX.length));
}

describe("resolveMarkdownImageSrc", () => {
  it("resolves every local image form next to the markdown file", () => {
    expect(assetPath(resolveMarkdownImageSrc("./pic.png", SOURCE))).toBe("D:/proj/pic.png");
    expect(assetPath(resolveMarkdownImageSrc("pic.png", SOURCE))).toBe("D:/proj/pic.png");
    expect(assetPath(resolveMarkdownImageSrc("../img/a.png", SOURCE))).toBe("D:/img/a.png");
    expect(assetPath(resolveMarkdownImageSrc("./assets/../../pic.png", SOURCE))).toBe("D:/pic.png");
  });

  it("keeps spaces and non-ASCII file names readable through the URL", () => {
    expect(assetPath(resolveMarkdownImageSrc("./my%20pic.png", SOURCE))).toBe("D:/proj/my pic.png");
    expect(assetPath(resolveMarkdownImageSrc("./我的图.png", SOURCE))).toBe("D:/proj/我的图.png");
  });

  it("leaves absolute file paths pointing at the file itself", () => {
    expect(assetPath(resolveMarkdownImageSrc("D:/proj/abs.png", SOURCE))).toBe("D:/proj/abs.png");
    expect(assetPath(resolveMarkdownImageSrc("D:\\proj\\abs.png", SOURCE))).toBe("D:/proj/abs.png");
  });

  it("does not rewrite remote, inline or asset URLs", () => {
    for (const src of [
      "https://example.com/a.png",
      "http://example.com/a.png",
      "asset://localhost/D%3A%5Cproj%5Cpic.png",
      "data:image/png;base64,AAAA",
      "blob:http://localhost/1234",
    ]) {
      expect(resolveMarkdownImageSrc(src, SOURCE)).toBe(src);
    }
  });

  it("leaves explicit schemes for the sanitizer to strip", () => {
    for (const src of ["file:///C:/x.png", "javascript:alert(1)", "vbscript:msgbox(1)"]) {
      expect(resolveMarkdownImageSrc(src, SOURCE)).toBe(src);
    }
  });

  it("ignores targets that are not images", () => {
    expect(resolveMarkdownImageSrc("./notes.txt", SOURCE)).toBe("./notes.txt");
    expect(resolveMarkdownImageSrc("./README.md", SOURCE)).toBe("./README.md");
  });

  it("cannot resolve without a directory to resolve against", () => {
    expect(resolveMarkdownImageSrc("./pic.png", "README.md")).toBe("./pic.png");
  });
});
