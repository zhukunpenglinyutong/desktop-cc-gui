import { describe, expect, it } from "vitest";
import { typescriptSymbols } from "./typescript-symbols";

describe("source navigation", () => {
  it("follows a renamed import to the function and its other callers, excluding lookalikes", () => {
    const source = "import { markdown as draw } from '@/format';\nconsole.log(draw(result))";
    const files = [
      { rel: "src/main.ts", text: source },
      { rel: "src/format.ts", text: "export function markdown(text: string) { return text }" },
      { rel: "src/use.ts", text: "import {markdown} from './format';\n'🍊'; markdown('markdown'); markdown('two'); // markdown()" },
      { rel: "src/other.ts", text: "function markdown() {} markdown()" },
    ];
    const { items } = typescriptSymbols({ files, position: source.lastIndexOf("draw") });
    expect(items.filter(item => item.kind === "definition")).toMatchObject([
      { rel: "src/format.ts", line: 1, column: 16, name: "markdown" },
    ]);
    expect(items.filter(item => item.rel === "src/use.ts" && item.line === 2).map(item => item.column)).toEqual([6, 28]);
    expect(items).toContainEqual(expect.objectContaining({ kind: "import", rel: "src/use.ts", line: 1 }));
    expect(items.some(item => item.rel === "src/other.ts" || (item.rel === "src/main.ts" && item.line === 2))).toBe(false);
  });

  it("distinguishes two methods with the same name, including when clicked at their definition", () => {
    const text = "const a = { run() {} }; const b = { run() {} }; a.run(); b.run()";
    const files = [{ rel: "run.mjs", text }];
    const { items } = typescriptSymbols({ files, position: text.indexOf("run") });
    expect(items).toMatchObject([{ kind: "reference", column: text.indexOf("a.run") + 2 }]);
  });
});
