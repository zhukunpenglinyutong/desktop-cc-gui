import { describe, expect, it } from "vitest";
import { transformMarkdownUrl } from "./markdown-url";

describe("transformMarkdownUrl", () => {
  it.each([
    "https://example.com/a.png",
    "HTTP://example.com",
    "mailto:a@example.com",
    "ccgui-file:%2Fws%2Fa.ts",
    "data:image/png;base64,cG5n",
    "#anchor",
    "/abs/path.ts",
    "./rel.png",
    "../up.png",
    "src/main.ts",
    "1live2d/references/a.jpg",
    "C:/ws/src/a.ts",
    "c:/ws/a.png",
  ])("keeps %s", (url) => {
    expect(transformMarkdownUrl(url)).toBe(url);
  });

  it.each([
    "javascript:alert(1)",
    "JaVaScRiPt:alert(1)",
    "vbscript:msgbox",
    "file:///etc/passwd",
    "data:image/svg+xml;base64,PHN2Zz4=",
    "data:text/html;base64,PGI+",
    "tel:123",
    "C:relative.png",
    "file:///C:/ws/a.png",
  ])("blanks %s", (url) => {
    expect(transformMarkdownUrl(url)).toBe("");
  });

  it.each(["C:%5Cws%5Ca.ts", "/C:%5cws%5ca.ts", "C:\\ws\\a.ts"])(
    "normalizes drive separators in %s before checking the scheme",
    (url) => expect(transformMarkdownUrl(url)).toBe("C:/ws/a.ts"),
  );
});
