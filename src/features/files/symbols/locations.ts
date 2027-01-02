import type { SymbolSource } from "@/lib/ipc";
import { Text } from "@codemirror/state";

/** The first file is always the clicked editor's current document. All paths
 * are relative, all offsets are UTF-16, and all line breaks are normalized. */
export interface Lookup {
  files: SymbolSource[];
  position: number;
}

export interface Location {
  rel: string;
  line: number;
  column: number;
  name: string;
  before: string;
  after: string;
  kind: "definition" | "import" | "reference";
}

export interface Locations {
  items: Location[];
  partial: boolean;
}

const order = { definition: 0, import: 1, reference: 2 };
const LIMIT = 200;

/** Keep matches on the same line separate. A definition is often reported a
 * second time as a reference, and an alias can be found via either name. */
export function collectLocations({ files: [origin], position }: Lookup) {
  const results = new Map<string, Location>();
  const documents = new Map<SymbolSource, Text>();
  let partial = false;
  return {
    add(file: SymbolSource, start: number, end: number, kind: Location["kind"]) {
      const { rel, text } = file;
      if (file === origin && start <= position && position < end) return;
      const key = rel + ":" + start;
      if (results.has(key) || end <= start || end - start > 128) return;
      if (results.size >= LIMIT) {
        partial = true;
        return;
      }
      const name = text.slice(start, end);
      if (name.includes("\n")) return;
      let doc = documents.get(file);
      if (!doc) {
        doc = Text.of(text.split("\n"));
        documents.set(file, doc);
      }
      const { from: lineStart, number, to: lineEnd } = doc.lineAt(start);
      const before = text.slice(Math.max(start - 42, lineStart), start);
      const after = text.slice(end, Math.min(end + 92, lineEnd));
      results.set(key, {
        rel, kind, name, column: start - lineStart,
        line: number,
        before: lineStart < start - 42 ? "…" + before : before.trimStart(),
        after: after.trimEnd(),
      });
    },
    finish(): Locations {
      const items = Array.from(results.values()).sort((a, b) =>
        order[a.kind] - order[b.kind] ||
        Number(b.rel === origin.rel) - Number(a.rel === origin.rel) ||
        a.rel.localeCompare(b.rel) || a.line - b.line || a.column - b.column);
      return { items, partial };
    },
  };
}
