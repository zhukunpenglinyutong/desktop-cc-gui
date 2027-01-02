import { EditorState } from "@codemirror/state";
import { LanguageDescription } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import { describe, expect, it } from "vitest";
import { symbolAt, symbolQuery, syntaxCandidates } from "./syntax";

async function stateFor(rel: string, doc: string) {
  const support = await LanguageDescription.matchFilename(languages, rel)!.load();
  return EditorState.create({ doc, extensions: [support] });
}

describe("clickable symbols", () => {
  it.each([
    ["file.mjs", "function markdown(x) { return x }\nconsole.log(markdown(result))"],
    ["file.ts", "const markdown = (x:string) => x;\nmarkdown(result)"],
    ["file.tsx", "class Markdown { markdown() { this.markdown() } }"],
    ["file.py", "def markdown(x):\n  self.markdown(x)"],
    ["file.rs", "fn markdown() { util::markdown(); }"],
    ["file.go", "package test\nfunc (s *S) markdown(){ s.markdown() }"],
    ["file.java", "class Example { void markdown(){ this.markdown(); } }"],
    ["file.cpp", "void markdown(){ obj.markdown(); }"],
    ["file.php", "<?php function markdown(){ $obj->markdown(); }"],
  ])("finds declarations and calls in %s", async (rel, text) => {
    const state = await stateFor(rel, text);
    const position = text.lastIndexOf("markdown");
    expect(symbolAt(state, position + 4)).toEqual({ name: "markdown", position });
    expect(symbolAt(state, text.indexOf("markdown"))?.name).toEqual("markdown");
    const { items } = await syntaxCandidates({ files: [{ rel, text }], position }, ["markdown"], new AbortController().signal);
    expect(items).toMatchObject([{ kind: "definition", name: "markdown" }]);
  });

  it("does not open on arbitrary variables, arguments, strings, comments, or a member's receiver", async () => {
    const state = await stateFor("main.ts", "const value = obj.markdown(result); 'literal()'; // comment()");
    for (const word of ["value", "obj", "result", "literal", "comment"]) {
      expect(symbolAt(state, state.doc.toString().indexOf(word) + 1)).toBeUndefined();
    }
  });

  it("uses syntax to read multiline named and default imports, without resolving out of the workspace", async () => {
    const rel = "src/views/main.ts";
    const state = await stateFor(rel, "import {markdown as\n draw} from '../render.js'; import sum from '@/util'; import fn from '../../../outside';");
    expect(symbolQuery(state, rel, "draw")).toMatchObject({ names: ["draw", "markdown"], preferred: "src/render" });
    expect(symbolQuery(state, rel, "sum").preferred).toEqual("src/util");
    expect(symbolQuery(state, rel, "fn").preferred).toBeUndefined();
  });
});
