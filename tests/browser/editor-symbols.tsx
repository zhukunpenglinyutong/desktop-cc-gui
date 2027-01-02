// Open /tests/browser/editor-symbols.html on the Vite dev server. Click
// markdown on line 6, go to its definition, then find the other callers.
// The real language worker should exclude the unrelated function in other.js.
import { createRoot } from "react-dom/client";
import "../../src/index.css";
import "../../src/lib/i18n";
import { EditorPane } from "../../src/features/files/EditorPane";
import { useFilesStore } from "../../src/features/files/store";
import { ipc } from "../../src/lib/ipc";

const root = "/example";
const files = new Map([
  ["cli.mjs", `import { markdown } from './format.js';

export function printResult(result) {
  const { run } = result;
  if (process.stdout.isTTY && run.answer) {
    console.log(markdown(result));
  } else {
    console.log(run.answer);
  }
}

export function preview(result) {
  return markdown(result);
}
`],
  ["format.js", `// 格式化输出
export function markdown(result) {
  return result.run.answer.trim();
}
`],
  ["report.js", `import { markdown } from './format.js';

export function report(result) {
  const body = markdown(result);
  return body + '\\n';
}
`],
  ["other.js", "function markdown(x) { return x; }\nmarkdown(1);\n"],
]);
ipc.readFile = async (path) => {
  const text = files.get(path.slice(root.length + 1));
  if (text === undefined) throw new Error("Unknown fixture file");
  return { kind: "text", text, dataUrl: null, truncated: false, encoding: "utf-8" };
};
ipc.writeFile = async (path, text) => {
  files.set(path.slice(root.length + 1), text);
};
ipc.findSymbolSources = async () => ({
  files: [...files].map(([rel, text]) => ({ rel, text })), partial: false,
});

function Editors() {
  const paths = useFilesStore(s => s.openFiles);
  const active = useFilesStore(s => s.activeFilePath);
  return paths.map(path => (
    <div key={path} style={{ display: active === path ? "flex" : "none", flex: 1, minWidth: 0 }}>
      <EditorPane path={path} visible={active === path} />
    </div>
  ));
}

useFilesStore.setState({ root });
void useFilesStore.getState().openFile(root + "/cli.mjs");
createRoot(document.getElementById("fixture")!).render(<Editors />);
