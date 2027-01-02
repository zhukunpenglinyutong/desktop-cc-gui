import ts from "typescript";
import { collectLocations, type Lookup } from "./locations";

/** A fresh virtual project per lookup. There is no ts.sys fallback, config
 * loading, plugin execution, dependency installation or filesystem access. */
export function typescriptSymbols(lookup: Lookup) {
  const files = new Map(lookup.files.map(file => ["/" + file.rel, file]));
  const origin = "/" + lookup.files[0].rel;
  const service = ts.createLanguageService({
    getCompilationSettings: () => ({
      allowJs: true, noLib: true, jsx: ts.JsxEmit.Preserve,
      target: ts.ScriptTarget.Latest, module: ts.ModuleKind.ESNext,
      moduleResolution: ts.ModuleResolutionKind.Bundler,
      moduleDetection: ts.ModuleDetectionKind.Force,
      paths: { "@/*": ["/src/*", "/*"] },
    }),
    getScriptFileNames: () => Array.from(files.keys()),
    getScriptVersion: () => "1",
    getScriptSnapshot: path => {
      const file = files.get(path);
      return file && ts.ScriptSnapshot.fromString(file.text);
    },
    getCurrentDirectory: () => "/",
    getDefaultLibFileName: () => "lib.d.ts",
    fileExists: path => files.has(path),
    readFile: path => files.get(path)?.text,
  });
  try {
    const locations = collectLocations(lookup);
    const defs = service.getDefinitionAtPosition(origin, lookup.position) ?? [];
    for (const { fileName, textSpan, kind } of defs) {
      const file = files.get(fileName);
      if (file) locations.add(file, textSpan.start, textSpan.start + textSpan.length,
        kind === ts.ScriptElementKind.alias ? "import" : "definition");
    }
    const program = service.getProgram();
    function references(path: string, offset: number) {
      for (const { fileName, textSpan } of service.getReferencesAtPosition(path, offset) ?? []) {
        const file = files.get(fileName);
        if (!file) continue;
        const isImport = program?.getSourceFile(fileName)?.statements.some(statement =>
          ts.isImportDeclaration(statement) && statement.pos <= textSpan.start && textSpan.start < statement.end);
        locations.add(file, textSpan.start, textSpan.start + textSpan.length, isImport ? "import" : "reference");
      }
    }
    references(origin, lookup.position);
    // A renamed import can report only the local alias. Query the exported
    // symbol as well, so callers in other modules are included.
    const exported = defs.find(d => d.fileName !== origin && files.has(d.fileName));
    if (exported) references(exported.fileName, exported.textSpan.start);
    return { ...locations.finish(), resolved: defs.length > 0 };
  } finally {
    service.dispose();
  }
}
