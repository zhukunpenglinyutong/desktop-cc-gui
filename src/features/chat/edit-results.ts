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
export function reportedEdits(result: unknown): Fields[] | null {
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

// Keep the original request on the timeline. Only the file list and line
// counts use these per-file projections. Unchanged rows retain cache identity.
const editRows = new WeakMap<Message, Message[]>();
const nonFile = /^[a-z][a-z0-9+.-]*:\/\//i;

function reportedPath(file: Fields | undefined): string | undefined {
  const raw = [file?.path, file?.file_path, file?.filePath, file?.resolvedPath]
    .find((v): v is string => typeof v === "string" && !!v.trim());
  return raw?.trim().replace(/^(["'])(.*)\1$/, "$2").trim().replace(/^(?:\.[/\\])+/, "");
}

export function editedFileRows(message: Message): Message[] {
  const cached = editRows.get(message);
  if (cached) return cached;
  const files = reportedEdits(message.result);
  const rows: Message[] = [];
  if (files === null) {
    const details = object(object(message.result)?.details);
    const path = reportedPath(details) || message.path;
    if (path && !nonFile.test(path)) {
      const diff = details?.diff;
      const args = typeof diff === "string" && diff.trim() ? { diff } : message.args;
      rows.push(path === message.path && args === message.args ? message : { ...message, path, args });
    }
  } else {
    const byPath = new Map<string, Message>();
    for (const file of files) {
      const path = reportedPath(file);
      if (!path || nonFile.test(path)) continue;
      const diff = [file.diff, file.patch].find(v => typeof v === "string" && v.trim());
      const prior = byPath.get(path);
      if (prior && (!diff || object(prior.args)?.diff)) continue;
      byPath.set(path, {
        ...message, path,
        args: { diff, oldString: file.oldText, newString: file.newText },
      });
    }
    for (const row of byPath.values()) rows.push(row);
  }
  editRows.set(message, rows);
  return rows;
}
