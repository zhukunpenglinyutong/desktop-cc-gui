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

import {
  markdownImageRehypePlugin,
  normalizePathSegments,
  resolveMarkdownImageSrc,
} from "./markdown-image-src";
import { fileUrl } from "@/lib/platform";

const PREFIX = fileUrl("");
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

  // A `#` inside the file name arrives percent-encoded. Stripping the query /
  // fragment from the *decoded* text turned `ch%231.png` into `ch`, so the
  // image was requested by a name that does not exist.
  it("keeps a percent-encoded # in the file name and still drops real suffixes", () => {
    expect(assetPath(resolveMarkdownImageSrc("./ch%231.png", SOURCE))).toBe("D:/proj/ch#1.png");
    expect(assetPath(resolveMarkdownImageSrc("./pic.png?v=2", SOURCE))).toBe("D:/proj/pic.png");
    expect(assetPath(resolveMarkdownImageSrc("./pic.png#frag", SOURCE))).toBe("D:/proj/pic.png");
  });

  // `//cdn.example.invalid/x.png?v=9` is a page-relative address the author
  // omitted the scheme on, not a Windows share: turning it into `\\\\host\\share`
  // made the backend canonicalize a network path before any authorization
  // check, and dropped the query. A bare `//name/...` (`//wsl$/u/a.png`) is how
  // the WSL plugin spells a real share and stays a local path.
  it("treats a scheme-relative web address as https and keeps its query", () => {
    expect(resolveMarkdownImageSrc("//cdn.example.invalid/assets/banner.png?v=9", SOURCE)).toBe(
      "https://cdn.example.invalid/assets/banner.png?v=9",
    );
    expect(resolveMarkdownImageSrc("//LOCALHOST:8443/a.png", SOURCE)).toBe(
      "https://LOCALHOST:8443/a.png",
    );
    // The port belongs to the host for every host name, not only localhost:
    // `cdn.example.invalid:8443` used to fail the dotted-host match (the `:`
    // is not a host character) and fell through to the file branch, which also
    // cut `?v=9` off.
    expect(resolveMarkdownImageSrc("//cdn.example.invalid:8443/assets/logo.png?v=9", SOURCE)).toBe(
      "https://cdn.example.invalid:8443/assets/logo.png?v=9",
    );
    // No dot and no localhost: a share spelled with forward slashes stays a file.
    expect(assetPath(resolveMarkdownImageSrc("//wsl$/u/a.png", SOURCE))).toBe("\\\\wsl$\\u\\a.png");
    expect(assetPath(resolveMarkdownImageSrc(String.raw`\\server\share\a.png`, SOURCE))).toBe(
      String.raw`\\server\share\a.png`,
    );
  });

  // The backend's extension allow-list also serves .ico and .jpe; the preview
  // used to leave those srcs unresolved, so the image 404'd against the app
  // origin even though the file was readable.
  it("resolves every extension the backend serves", () => {
    expect(assetPath(resolveMarkdownImageSrc("./favicon.ico", SOURCE))).toBe("D:/proj/favicon.ico");
    expect(assetPath(resolveMarkdownImageSrc("./pic.jpe", SOURCE))).toBe("D:/proj/pic.jpe");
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

  // Windows roots are not directories the cleaner may pop: a `..` chain must
  // stop at the drive letter, and a UNC path keeps its share as the root.
  // Both used to be mangled by the old segment walk (`D:/a/../../x.png` lost
  // `D:`, `\\server\share\pic.png` became `/server/share/pic.png`).
  // The plugin takes its directory from the options object, not a closure:
  // Streamdown caches its processor per plugin function name + serialized
  // options, so two closures produced identical keys and the second document
  // was rendered with the first one's directory.
  it("resolves each document's images from the plugin options", () => {
    const image = () => ({
      type: "root",
      children: [
        { type: "element", tagName: "img", properties: { src: "./pic.png" }, children: [] },
      ],
    });
    const first = image();
    const second = image();
    markdownImageRehypePlugin({ sourceFilePath: "D:\\first\\intro.md" })(first);
    markdownImageRehypePlugin({ sourceFilePath: "D:\\second\\README.md" })(second);
    const srcOf = (tree: { children: { properties?: { src?: string } }[] }) =>
      tree.children[0].properties?.src ?? "";
    expect(assetPath(srcOf(first))).toBe("D:/first/pic.png");
    expect(assetPath(srcOf(second))).toBe("D:/second/pic.png");
  });

  it("keeps the drive letter when .. walks up to the drive root", () => {
    expect(normalizePathSegments("D:/a/../../pic.png")).toBe("D:/pic.png");
    expect(normalizePathSegments("D:\\a\\..\\..\\pic.png")).toBe("D:/pic.png");
  });

  it("keeps the UNC share root when .. walks up to it", () => {
    const unc = String.raw`\\server\share\pic.png`;
    expect(normalizePathSegments(unc)).toBe(unc);
    expect(normalizePathSegments(String.raw`\\server\share\img\..\pic.png`)).toBe(unc);
    expect(normalizePathSegments(String.raw`\\server\share\..\pic.png`)).toBe(unc);
    // Forward-slash spelling of the same share.
    expect(normalizePathSegments("//server/share/pic.png")).toBe(unc);
  });
});
