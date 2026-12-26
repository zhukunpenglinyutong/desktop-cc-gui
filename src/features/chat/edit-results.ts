import { codexPatchPaths } from "./codex-patches";
import type { Message } from "@/lib/ipc";

type Fields = Record<string, unknown>;

function object(value: unknown): Fields | undefined {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Fields : undefined;
}

function rejected(value: Fields | undefined): boolean {
  return typeof value?.rejected === "string" && !!value.rejected.trim();
}

function failed(value: Fields | undefined): boolean {
  return value?.isError === true || value?.is_error === true ||
    value?.success === false || value?.status === "failed" || value?.status === "declined";
}

export function resultFailed(result: unknown): boolean {
  const record = object(result);
  const details = object(record?.details);
  return failed(record) || failed(details) || rejected(details);
}

/** OMP can reject some operations after applying others. Only a post-edit
 * result can prove a partial write. Arguments and the batch diff cannot. */
function confirmed(file: Fields, partialRejection: boolean): boolean {
  if (typeof file.oldText === "string" && typeof file.newText === "string") {
    return file.oldText !== file.newText;
  }
  // A failed batch can echo proposed diffs. Only OMP's explicit partial
  // rejection carries applied diffs alongside rejected operations.
  return file.success === true || file.status === "completed" ||
    (partialRejection && typeof file.diff === "string" && file.diff.trim() !== "");
}

/** null allows the ordinary single-call fallback. An empty array explicitly
 * suppresses it, including when every target was rejected. */
function reportedEdits(result: unknown): Fields[] | null {
  const details = object(object(result)?.details);
  const partialRejection = rejected(details);
  const failure = resultFailed(result);
  if (Array.isArray(details?.perFileResults)) {
    const files: Fields[] = [];
    for (const entry of details.perFileResults) {
      const file = object(entry);
      if (!file || failed(file) || file.op === "noop") continue;
      if ((failure || file.rejected) && !confirmed(file, partialRejection && !file.rejected)) continue;
      files.push(file);
    }
    return files;
  }
  if (details?.op === "noop") return [];
  // A single-file partial edit has no perFileResults. A generic failure
  // with a proposed path/diff is insufficient without OMP's rejection data.
  if (details && partialRejection && confirmed(details, true)) return [details];
  return failure ? [] : null;
}

const nonFile = /^[a-z][a-z0-9+.-]*:\/\//i;

function pathOf(file: Fields | undefined): string | undefined {
  return [file?.path, file?.file_path, file?.filePath]
    .find((v): v is string => typeof v === "string" && !!v.trim());
}

function reportedPath(file: Fields | undefined): string {
  return cleanTargetPath(pathOf(file) ?? (typeof file?.resolvedPath === "string" ? file.resolvedPath : ""));
}

function reportedDiff(file: Fields | undefined): string | undefined {
  return [file?.diff, file?.patch].find((v): v is string => typeof v === "string" && !!v.trim());
}

/** Windows tools can mix relative backslashes and resolved absolute paths.
 * Keep absolute paths outside the workspace as reported. */
function workspaceRelative(path: string, workspacePath: string): string {
  // Resolve explicit current-directory components only. Collapsing ".."
  // lexically here would change the meaning of paths through symlinks.
  const file = path.replace(/\\/g, "/").replace(/\/(?:\.\/)+/g, "/");
  const root = workspacePath.replace(/\\/g, "/").replace(/\/+$/, "");
  if (!root) return workspacePath === "/" && file.startsWith("/") ? file.slice(1) : path;
  const windows = /^[a-z]:($|\/)/i.test(root) || root.startsWith("//");
  if (windows && !/^(?:[a-z]:|\/)/i.test(file)) return file;
  const boundary = `${root}/`;
  const prefix = file.slice(0, boundary.length);
  const under = windows
    ? prefix.toLowerCase() === boundary.toLowerCase()
    : prefix === boundary;
  if (under) return file.slice(boundary.length);
  return windows ? file : path;
}

/** Strip header quotes and explicit current-directory prefixes before checking
 *  for URI targets or matching an argument against an engine-resolved path. */
function cleanTargetPath(value: string): string {
  let trimmed = value.trim();
  if (
    trimmed.length >= 2 &&
    ((trimmed.startsWith('"') && trimmed.endsWith('"')) ||
      (trimmed.startsWith("'") && trimmed.endsWith("'")))
  ) {
    trimmed = trimmed.slice(1, -1).trim();
  }
  return trimmed.replace(/^(?:\.[/\\])+/, "");
}

/**
 * Paths carried by OMP-style `input` patch strings: hashline sections
 * (`[path#TAG]`) and apply_patch / sloppy file headers. Structured `path`
 * args still win; this is the fallback for tools whose only path lives in
 * the patch text.
 */
function inputFilePaths(input: unknown): string[] {
  if (typeof input !== "string") return [];
  const paths: string[] = [];
  let inApplyPatch = false;
  for (const rawLine of input.split("\n")) {
    const line = rawLine.endsWith("\r") ? rawLine.slice(0, -1) : rawLine;
    if (/^[ \t]*\*\*\* Begin Patch[ \t]*$/.test(line)) {
      inApplyPatch = true;
      continue;
    }
    if (/^[ \t]*\*\*\* End Patch[ \t]*$/.test(line)) {
      inApplyPatch = false;
      continue;
    }
    const applyHeader = /^[ \t]*\*\*\* (?:Add|Update|Delete|Edit) File:[ \t]*(.+)$/.exec(line);
    if (applyHeader) {
      paths.push(applyHeader[1]);
      continue;
    }
    const moveHeader = /^[ \t]*\*\*\* Move to:[ \t]*(.+)$/.exec(line);
    if (moveHeader) {
      paths.push(moveHeader[1]);
      continue;
    }
    // apply_patch 内部上下文/改动行（如 ` [PR#12]: ...`）不是 hashline 段头；
    // hashline 段头固定为行首 `[<path>#<4-hex>]`，贪婪匹配最后一个 `#` 以支持
    // 含 `]` 或 `#` 的路径（如 `app/[id]/page.tsx`、`src/C#/Program.cs`）。
    if (!inApplyPatch) {
      const hashlineHeader = /^[ \t]*\[(.+)#[0-9A-Fa-f]{4}\][ \t]*$/.exec(line);
      if (hashlineHeader) {
        paths.push(hashlineHeader[1]);
      }
    }
  }
  return paths;
}

/** Collect requested targets separately from the engine's resolved path. */
export function collectFileChangePaths(args: Fields | null, previous: string[] = []): string[] {
  if (!args) return previous;
  const paths: string[] = [];
  const seen = new Set<string>();
  const add = (value: string | null | undefined) => {
    if (typeof value !== "string") return;
    const trimmed = cleanTargetPath(value);
    if (!trimmed) return;
    const key = trimmed.replace(/\\/g, "/");
    if (seen.has(key)) return;
    seen.add(key);
    paths.push(trimmed);
  };
  previous.forEach(add);
  add(pathOf(args));
  for (const path of inputFilePaths(args.input)) add(path);
  return paths;
}

export interface EditedFile {
  path: string;
  diff?: string;
  oldText?: unknown;
  newText?: unknown;
  /** A single ordinary write may use the request as its preview and stats. */
  useRequest?: boolean;
}

/** Prefer a reported diff, then before/after snapshots, then a bare path. */
function detailRank(file: EditedFile): number {
  if (file.diff) return 2;
  return typeof file.oldText === "string" && typeof file.newText === "string" ? 1 : 0;
}

/** One projection per tool call for both the edited-files panel and plugins.
 * Deduplicate aliases inside a receipt, never across separate writes. */
export function resolveEditedFiles(
  result: unknown,
  workspacePath: string,
  args: Fields | null,
  previous?: string[],
): EditedFile[] {
  const files = reportedEdits(result);
  if (files !== null) {
    const byPath = new Map<string, EditedFile>();
    for (const file of files) {
      const raw = reportedPath(file);
      if (!raw || nonFile.test(raw)) continue;
      const path = workspaceRelative(raw, workspacePath);
      const entry = { path, diff: reportedDiff(file), oldText: file.oldText, newText: file.newText };
      const prior = byPath.get(path);
      if (!prior || detailRank(entry) > detailRank(prior)) byPath.set(path, entry);
    }
    return [...byPath.values()];
  }

  // A single resolved target replaces its request alias. For a multi-target
  // patch, a lone reported path does not suppress the other requested files.
  const details = object(object(result)?.details);
  const requested = collectFileChangePaths(args, previous);
  const reported = reportedPath(details);
  const targets = !reported ? requested : requested.length > 1 ? [...requested, reported] : [reported];
  const paths = new Set<string>();
  for (const target of targets) {
    if (!nonFile.test(target)) paths.add(workspaceRelative(target, workspacePath));
  }
  // An aggregate diff can include other targets, even non-file URIs.
  const useRequest = paths.size === 1 && !requested.some(path => nonFile.test(path));
  const diff = useRequest ? reportedDiff(details) : undefined;
  return [...paths].map(path => ({ path, diff, useRequest }));
}

// Preserve original timeline rows. Bound each cached projection to one root
// so shared messages cannot reuse a path relative to the wrong workspace.
const editRows = new WeakMap<Message, { workspacePath: string; rows: Message[] }>();

export function editedFileRows(message: Message, workspacePath: string): Message[] {
  const cached = editRows.get(message);
  if (cached?.workspacePath === workspacePath) return cached.rows;
  // Legacy and pending rows retain their original chip without inferring
  // additional writes from an unconfirmed patch.
  const args = message.result === undefined ? undefined : object(message.args);
  const targets = { path: pathOf(args) ?? message.path, input: args?.input };
  const paths = codexPatchPaths(message);
  const files = resolveEditedFiles(message.result, workspacePath, paths ? {} : targets, paths);
  const rows = files.map(({ path, diff, useRequest, oldText, newText }) => {
    const args = useRequest && !diff ? message.args : { diff, oldString: oldText, newString: newText };
    return path === message.path && args === message.args ? message : { ...message, path, args };
  });
  editRows.set(message, { workspacePath, rows });
  return rows;
}
