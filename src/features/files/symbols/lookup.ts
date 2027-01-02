import type { EditorView } from "@codemirror/view";
import { ipc, type SymbolSource, type SymbolSources } from "@/lib/ipc";
import { fileName, joinPath, useFilesStore } from "../store";
import { workspaceRelativePrefix } from "../file-search";
import { isTextReferencePath } from "../text-reference";
import { isScript, sourceExtensions, symbolQuery, syntaxCandidates } from "./syntax";
import type { Locations, Lookup } from "./locations";

export interface SymbolResult extends Locations {
  candidates: boolean;
  scope: "workspace" | "file" | "failed";
}

export function symbolWorkspace(path: string, roots: string[]) {
  return roots.filter(root => {
    const rel = workspaceRelativePrefix(root, path);
    return rel && isTextReferencePath(rel);
  }).sort((a, b) => b.length - a.length)[0];
}

// The editor owns the draft, not the file store. Keep only handles to mounted
// source editors so a query never navigates against an out-of-date disk copy.
const editors = new Map<string, EditorView>();

export function registerSourceEditor(path: string, view: EditorView) {
  editors.set(path, view);
  return () => {
    if (editors.get(path) === view) editors.delete(path);
  };
}

function analyzeScripts(lookup: Lookup, signal: AbortSignal) {
  const worker = new Worker(new URL("./typescript.worker.ts", import.meta.url), { type: "module" });
  let timeout: ReturnType<typeof setTimeout>;
  let abort: () => void;
  type Analysis = Locations & { resolved: boolean };
  return new Promise<Analysis>((resolve, reject) => {
    abort = () => reject(signal.reason);
    timeout = setTimeout(() => reject(new Error("Symbol analysis timed out")), 8000);
    signal.addEventListener("abort", abort, { once: true });
    worker.onmessage = (event: MessageEvent<Analysis>) => resolve(event.data);
    worker.onerror = () => reject(new Error("Symbol analysis unavailable"));
    worker.postMessage(lookup);
  }).finally(() => {
    clearTimeout(timeout);
    signal.removeEventListener("abort", abort);
    worker.terminate();
  });
}

export async function lookupSymbol(
  view: EditorView, path: string, root: string | undefined,
  name: string, position: number, signal: AbortSignal,
): Promise<SymbolResult> {
  const { state } = view;
  const rel = root ? workspaceRelativePrefix(root, path)! : fileName(path);
  const query = symbolQuery(state, rel, name);
  let scope: SymbolResult["scope"] = root ? "workspace" : "file";
  let disk: SymbolSources = { files: [], partial: false };
  if (root) {
    try {
      disk = await ipc.findSymbolSources(root, query);
    } catch {
      scope = "failed";
    }
  }
  signal.throwIfAborted();

  const files: SymbolSource[] = [{ rel, text: state.doc.toString() }];
  let partial = disk.partial;
  if (root) {
    const seen = new Set([rel]);
    let budget = 2 * 1024 * 1024;
    function add(source: SymbolSource) {
      if (files.length > 80 || source.text.length > budget) {
        partial = true;
        return;
      }
      budget -= source.text.length;
      files.push(source);
    }
    for (const [openPath, editor] of editors) {
      const key = workspaceRelativePrefix(root, openPath);
      if (!key || seen.has(key) || !isTextReferencePath(key) || sourceExtensions(key) !== query.extensions) continue;
      seen.add(key);
      add({ rel: key, text: editor.state.doc.toString() });
    }
    for (const file of disk.files) {
      if (!isTextReferencePath(file.rel) || seen.has(file.rel) || sourceExtensions(file.rel) !== query.extensions) continue;
      seen.add(file.rel);
      add({ rel: file.rel, text: file.text.replace(/\r\n?/g, "\n") });
    }
  }
  const lookup = { files, position };
  if (isScript(rel)) {
    try {
      const result = await analyzeScripts(lookup, signal);
      // An untyped member can have no binding at all. Still offer syntactic
      // candidates, but never merge unrelated names into a resolved result.
      if (result.resolved || result.items.length) {
        return { ...result, scope, partial: partial || result.partial, candidates: false };
      }
    } catch {
      // A webview may not support module workers. Keep navigation available
      // but label syntactic results so they never look like resolved symbols.
      signal.throwIfAborted();
    }
  }
  const result = await syntaxCandidates(lookup, query.names, signal);
  return { ...result, scope, partial: partial || result.partial, candidates: true };
}

export function symbolTarget(path: string, root: string | undefined, rel: string) {
  if (!root) return path;
  const openPath = useFilesStore.getState().openFiles.find(p => workspaceRelativePrefix(root, p) === rel);
  return openPath ?? joinPath(root, rel);
}
