import { LanguageDescription, syntaxTree } from "@codemirror/language";
import { languages } from "@codemirror/language-data";
import type { EditorState, Range } from "@codemirror/state";
import { Decoration, type EditorView, ViewPlugin, type ViewUpdate } from "@codemirror/view";
import type { SymbolQuery } from "@/lib/ipc";
import { collectLocations, type Lookup } from "./locations";

const scripts = ["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts"];
const families = [
  scripts, ["vue"], ["py", "pyw"], ["rs"], ["go"], ["java"], ["php", "phtml"],
  ["c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx"],
];

export function sourceExtensions(path: string) {
  const ext = path.slice(path.lastIndexOf(".") + 1).toLowerCase();
  return families.find(group => group.includes(ext));
}

export function isScript(path: string) {
  return sourceExtensions(path) === scripts;
}

type SyntaxNode = ReturnType<typeof syntaxTree>["topNode"];
const identifier = /^(?:VariableName|VariableDefinition|PropertyName|PropertyDefinition|Identifier|BoundIdentifier|FieldIdentifier|FieldName|DefName|Definition|Name|JSXIdentifier|TypeName)$/;
const declarations = /^(?:FunctionDeclaration|FunctionDefinition|FunctionItem|FunctionDecl|MethodDeclaration|MethodDecl|ConstructorDeclaration|ClassDeclaration|ClassDefinition)$/;

// Use the grammar's identifier nodes, never text matches in strings/comments.
// Keep ordinary variables editable without a popup on every caret placement.
function kindOf(node: SyntaxNode) {
  const parent = node.parent;
  if (!parent || !identifier.test(node.name) || node.from === node.to || node.to - node.from > 128) return;
  if (declarations.test(parent.name) && node.name !== "TypeName") return "definition";
  if (parent.name === "FunctionDeclarator" && parent.parent?.name === "FunctionDefinition") return "definition";
  if (parent.name === "ImportGroup" || parent.name === "ImportDeclaration" || parent.name === "ImportStatement") return "import";
  if (node.name === "VariableDefinition" || node.name === "PropertyDefinition") {
    const next = node.nextSibling;
    if (next?.name === "ParamList" ||
        (next?.name === "Equals" || next?.name === ":") &&
        /^(ArrowFunction|FunctionExpression)$/.test(next.nextSibling?.name ?? "")) return "definition";
  }
  if (parent.name === "MethodName" || node.name === "JSXIdentifier" && parent.name !== "JSXAttribute") return "reference";
  // foo(), obj.foo(), foo<T>(), foo?.(), std::foo(), new Foo().
  let target = node;
  while (target.parent && target.parent.to === target.to &&
    /^(MemberExpression|FieldExpression|SelectorExpr|ScopedIdentifier)$/.test(target.parent.name)) {
    target = target.parent;
  }
  if (/^(InstantiationExpression|GenericFunction)$/.test(target.parent?.name ?? "")) target = target.parent!;
  if (/^(CallExpression|CallExpr|NewExpression|ObjectCreationExpression)$/.test(target.parent?.name ?? "")) return "reference";
}

const link = Decoration.mark({ class: "cm-symbol-link cursor-pointer hover:underline underline-offset-2" });
function visibleLinks(view: EditorView) {
  const tree = syntaxTree(view.state);
  const marks: Range<Decoration>[] = [];
  for (const { from, to } of view.visibleRanges) {
    tree.iterate({ from, to, enter(ref) {
      if (identifier.test(ref.name) && kindOf(ref.node)) marks.push(link.range(ref.from, ref.to));
    } });
  }
  return Decoration.set(marks, true);
}

export const symbolLinks = ViewPlugin.fromClass(class {
  decorations;
  constructor(view: EditorView) { this.decorations = visibleLinks(view); }
  update(update: ViewUpdate) {
    if (update.viewportChanged || syntaxTree(update.startState) !== syntaxTree(update.state)) {
      this.decorations = visibleLinks(update.view);
    }
  }
}, { decorations: plugin => plugin.decorations });

export function symbolAt(state: EditorState, pos: number) {
  const tree = syntaxTree(state);
  for (const side of [1, -1] as const) {
    const node = tree.resolveInner(pos, side);
    if (identifier.test(node.name) && kindOf(node)) {
      return { name: state.sliceDoc(node.from, node.to), position: node.from };
    }
  }
}

function moduleStem(rel: string, specifier: string) {
  const parts = specifier.startsWith("@/") ? ["src"] : rel.split("/").slice(0, -1);
  if (!/^(\.{1,2}|@)\//.test(specifier)) return;
  for (const part of specifier.replace(/^@\//, "").split("/")) {
    if (part === "..") {
      if (!parts.pop()) return;
    } else if (part && part !== ".") parts.push(part);
  }
  return parts.join("/").replace(/\.[cm]?[jt]sx?$/i, "");
}

export function symbolQuery(state: EditorState, rel: string, name: string): SymbolQuery {
  const query: SymbolQuery = { extensions: sourceExtensions(rel)!, names: [name] };
  if (!isScript(rel)) return query;
  // Include the original name of "import { markdown as render }", and
  // prioritize the imported file even when the default export has no name.
  const read = (node: SyntaxNode) => state.sliceDoc(node.from, node.to);
  for (const decl of syntaxTree(state).topNode.getChildren("ImportDeclaration")) {
    const path = decl.getChild("String");
    if (!path) continue;
    const group = decl.getChild("ImportGroup");
    const binding = [...decl.getChildren("VariableDefinition"), ...(group?.getChildren("VariableDefinition") ?? [])]
      .find(node => read(node) === name);
    if (!binding) continue;
    const original = binding.prevSibling?.name === "as" ? binding.prevSibling.prevSibling : null;
    if (original?.name === "VariableName" && read(original) !== name) query.names.push(read(original));
    query.preferred = moduleStem(rel, read(path).slice(1, -1));
    break;
  }
  return query;
}

/** Syntax-only matches are explicitly labeled as candidates in the UI. */
export async function syntaxCandidates(lookup: Lookup, names: string[], signal: AbortSignal) {
  const locations = collectLocations(lookup);
  let deadline = performance.now() + 10;
  for (const file of lookup.files) {
    if (!names.some(name => file.text.includes(name))) continue;
    const desc = LanguageDescription.matchFilename(languages, file.rel);
    if (!desc) continue;
    const { language } = await desc.load();
    // Yield during large parses to keep scrolling, typing and cancellation responsive.
    const parse = language.parser.startParse(file.text);
    for (;;) {
      if (performance.now() > deadline) {
        await new Promise(resolve => setTimeout(resolve, 0));
        deadline = performance.now() + 10;
      }
      signal.throwIfAborted();
      const tree = parse.advance();
      if (!tree) continue;
      tree.iterate({ enter(ref) {
        if (!identifier.test(ref.name) || !names.includes(file.text.slice(ref.from, ref.to))) return;
        const kind = kindOf(ref.node);
        if (kind) locations.add(file, ref.from, ref.to, kind);
      } });
      break;
    }
  }
  return locations.finish();
}
