import type { NormalizedRuntimeEvent } from "@ccgui/plugin-sdk";
import type { EngineEventPayload } from "@/lib/events";

/**
 * Terminal facts resolved by the engine lifecycle, outside the event payload.
 * A raw `done` is intentionally insufficient: today it represents both a
 * completed turn and a user-killed process.
 */
export type EngineTerminalFact =
  | { status: "completed" }
  | { status: "cancelled" }
  | { status: "exited"; exitCode: number | null };

export interface RuntimeEventNormalizationContext {
  turnId: string;
  workspaceId: string;
  workspacePath: string;
  occurredAt: string;
  /** Clears all pending command identities for this run before normalization. */
  terminal?: EngineTerminalFact;
}

interface ToolMessageData {
  role?: unknown;
  text?: unknown;
  args?: unknown;
  result?: unknown;
  toolCallId?: unknown;
  partialResult?: unknown;
}

interface ToolMessage {
  /** Raw display text; a label (`name · intent`) or a bare tool name. */
  text: string;
  args: Record<string, unknown> | null;
  /** The engine's settled result, if the message carries one at all. */
  hasResult: boolean;
  result: unknown;
  toolCallId: string | null;
}

/** Tool names whose settled result means the engine wrote to a path. Matched
 *  case-insensitively — engines report `Edit`/`Write`, not `edit`. */
const MUTATING_TOOLS: Record<string, true> = {
  write: true,
  edit: true,
  multiedit: true,
  multi_edit: true,
  apply_patch: true,
  str_replace_editor: true,
  str_replace: true,
  create_file: true,
  notebook_edit: true,
  write_file: true,
};

/** Arg keys a mutating tool uses to name its target path, in priority order. */
const PATH_ARGS = ["path", "file_path", "filePath"] as const;

/** Arg keys an engine uses to carry the shell command text. */
const COMMAND_ARGS = ["command"] as const;

/** 展示用改动预览的上限：file-changed 会广播给所有插件，不能把整份
 *  大文件塞进事件（工具结果本身另有 64KB 上限）。 */
const MAX_FILE_CHANGE_PREVIEW_CHARS = 8 * 1024;
/** 参数与结果分两条消息到达时，按 toolCallId 暂存的预览条数上限。 */
const MAX_PENDING_FILE_CHANGES = 256;

interface PendingCommand {
  runId: string;
  command: string;
  cwd: string;
  startedAt: string;
  ambiguous: boolean;
}

interface PendingFileChange {
  runId: string;
  paths: string[];
  preview: string | null;
}

interface NormalizedBase {
  eventId: string;
  runId: string;
  turnId: string;
  engine: string;
  sessionId: string | null;
  workspaceId: string;
  workspacePath: string;
  occurredAt: string;
}

const MAX_PENDING_COMMANDS = 1_024;
const pendingCommands = new Map<string, PendingCommand>();
const pendingFileChanges = new Map<string, PendingFileChange>();

/**
 * Conservatively projects an engine event into the public plugin event model.
 * Missing or ambiguous source facts produce no event rather than a guess.
 */
export function normalizeEngineEvent(
  event: EngineEventPayload,
  context: RuntimeEventNormalizationContext,
): NormalizedRuntimeEvent | NormalizedRuntimeEvent[] | null {
  if (event.kind === "done" || event.kind === "error") {
    clearPendingCommands(event.runId);
    clearPendingFileChanges(event.runId);
  }
  const base = normalizedBase(event, context);
  if (!base) return null;

  if (event.kind === "error") {
    const error = typeof event.data === "string" ? event.data : undefined;
    return {
      ...base,
      kind: "turn-failed",
      ...(error === undefined ? {} : { error }),
    };
  }

  if (event.kind === "permission_denied") {
    const data = asRecord(event.data);
    if (!data || Array.isArray(event.data)) return null;
    return {
      ...base,
      kind: "permission-requested",
      tool: typeof data.tool === "string" && data.tool.trim() ? data.tool : null,
      path: typeof data.path === "string" && data.path.trim() ? data.path : null,
    };
  }

  if (event.kind === "message") {
    const data = asToolMessage(event.data);
    if (!data) return null;
    const label = data.text.trim();
    const args = data.args;
    const toolName = toolNameFromLabel(label).toLowerCase();

    // 参数与结果常分两条 message 到达（先 call，后 result）。结果行往往
    // 只有 toolCallId，路径与预览都要在 call 行按 id 暂存（OMP 的 hashline
    // edit 把路径写在 `input` 的 `[path#tag]` 头里）。
    if (Object.hasOwn(MUTATING_TOOLS, toolName) && !data.hasResult && data.toolCallId !== null) {
      const paths = collectFileChangePaths(args);
      const preview = fileChangePreview(args);
      if (paths.length > 0 || preview !== null) {
        rememberPendingFileChange(event.runId, data.toolCallId, paths, preview);
      }
    }

    // A mutating tool call may report its path in the call args, while OMP's
    // edit tool reports the authoritative path(s) in result.details.path or
    // result.details.perFileResults[]. Failed tool results (isError/is_error)
    // never emit `file-changed` — they fall through to `tool-finished`.
    if (Object.hasOwn(MUTATING_TOOLS, toolName) && data.hasResult) {
      const pending =
        data.toolCallId !== null ? takePendingFileChange(event.runId, data.toolCallId) : null;
      const resultRecord = asRecord(data.result);
      const failed = resultRecord?.isError === true || resultRecord?.is_error === true;
      if (!failed) {
        const perFile = resultPerFileChanges(data.result, context.workspacePath);
        if (perFile !== null) {
          // 多文件调用以引擎逐文件结果为准；某项没有 diff 时不回退到合并的
          // input 原文，避免把其他文件的改动串进当前文件。
          if (perFile.length === 1) {
            return {
              ...base,
              kind: "file-changed",
              change: "touched",
              path: perFile[0].path,
              ...(perFile[0].preview === null ? {} : { preview: perFile[0].preview }),
            };
          }
          if (perFile.length > 1) {
            return perFile.map((entry, index) => ({
              ...base,
              eventId: `${base.eventId}:file:${index}`,
              kind: "file-changed",
              change: "touched",
              path: entry.path,
              ...(entry.preview === null ? {} : { preview: entry.preview }),
            }));
          }
        } else {
          // 同包和分包使用同一份目标列表。单文件以引擎解析后的路径为准，
          // 多文件只回报一个路径时仍保留其他目标及其原始顺序。
          const requested = collectFileChangePaths(args, pending?.paths);
          const reported = cleanTargetPath(resultDetailsPath(data.result) ?? "");
          const paths = !reported ? requested
            : requested.length > 1 ? [...requested, reported] : [reported];
          const relativePaths = dedupeFilePaths(paths, context.workspacePath);
          if (relativePaths.length > 0) {
            // 过滤非文件目标后即使只剩一个文件，整段预览仍会包含其他目标的内容。
            const preview =
              relativePaths.length === 1 && !requested.some(path => NON_FILE_SCHEME_RE.test(path))
                ? (resultDetailsDiff(data.result) ??
                  (args ? fileChangePreview(args) : null) ??
                  pending?.preview ??
                  null)
                : null;
            const change = {
              ...base,
              kind: "file-changed" as const,
              change: "touched" as const,
              ...(preview === null ? {} : { preview }),
            };
            if (relativePaths.length === 1) {
              return { ...change, path: relativePaths[0] };
            }
            // 一次调用可改多个文件（hashline 的多 `[path#tag]` 段、apply_patch
            // 的多文件 patch）：每个路径一条事件，eventId 加稳定后缀避免被
            // 消费方当重复事件丢掉。
            return relativePaths.map((path, index) => ({
              ...change,
              eventId: `${base.eventId}:file:${index}`,
              path,
            }));
          }
        }
      }
    }

    // A non-blank command arg means the engine invoked this command. Calls
    // carrying an adapter identity are retained until the matching split
    // result arrives; same-message call+result remains a pure projection.
    const command = args ? firstString(args, COMMAND_ARGS) : null;
    if (command !== null) {
      if (!data.hasResult) {
        if (data.toolCallId !== null) {
          rememberPendingCommand(event.runId, data.toolCallId, {
            command,
            cwd: context.workspacePath,
            startedAt: context.occurredAt,
          });
        }
        return {
          ...base,
          kind: "command-started",
          command,
          cwd: context.workspacePath,
          startedAt: context.occurredAt,
        };
      }
      if (data.toolCallId !== null) takePendingCommand(event.runId, data.toolCallId);
      return commandFinished(base, command, context.workspacePath, data.result, context.occurredAt);
    }

    if (data.hasResult && data.toolCallId !== null) {
      const pending = takePendingCommand(event.runId, data.toolCallId);
      if (pending && !pending.ambiguous) {
        return commandFinished(
          base,
          pending.command,
          pending.cwd,
          data.result,
          context.occurredAt,
          pending.startedAt,
        );
      }
    }

    // Only a settled tool reports a completion fact; a bare call start with
    // nothing actionable in its args stays silent.
    if (!data.hasResult) return null;

    return {
      ...base,
      kind: "tool-finished",
      toolName: label,
      status: "unknown",
    };
  }

  if (event.kind !== "done" || !context.terminal) return null;

  switch (context.terminal.status) {
    case "completed":
      return { ...base, kind: "assistant-completed" };
    case "cancelled":
      return { ...base, kind: "turn-cancelled" };
    case "exited":
      if (
        context.terminal.exitCode !== null &&
        !Number.isSafeInteger(context.terminal.exitCode)
      ) {
        return null;
      }
      return {
        ...base,
        kind: "runtime-exited",
        exitCode: context.terminal.exitCode,
      };
  }
}

function normalizedBase(
  event: EngineEventPayload,
  context: RuntimeEventNormalizationContext,
) {
  if (
    !event.runId ||
    !event.engine ||
    !Number.isSafeInteger(event.seq) ||
    event.seq < 1 ||
    (event.sessionId !== null && typeof event.sessionId !== "string") ||
    !context.turnId ||
    !context.workspaceId ||
    !context.workspacePath ||
    !context.occurredAt ||
    !Number.isFinite(Date.parse(context.occurredAt))
  ) {
    return null;
  }

  return {
    eventId: `${event.runId}:${event.seq}`,
    runId: event.runId,
    turnId: context.turnId,
    engine: event.engine,
    sessionId: event.sessionId,
    workspaceId: context.workspaceId,
    workspacePath: context.workspacePath,
    occurredAt: context.occurredAt,
  };
}

/**
 * Leading token of a tool display label (`name · intent`, e.g.
 * `write · Creating smoke note`). Only the name addresses the mutating
 * allowlist; the intent never does. The full label stays on the message for
 * `tool-finished`.
 */
export function toolNameFromLabel(text: string): string {
  const label = text.trim();
  const separator = label.indexOf("·");
  return (separator === -1 ? label : label.slice(0, separator)).trim();
}

/**
 * A tool `message`: the engine sends the call (args, no result) and the
 * result (no args) as separate messages, each its own fact. A row that
 * carries neither payload says nothing.
 */
function asToolMessage(value: unknown): ToolMessage | null {
  if (typeof value !== "object" || value === null) return null;
  const data = value as ToolMessageData;
  if (
    data.role !== "tool" ||
    data.partialResult === true ||
    typeof data.text !== "string" ||
    !data.text.trim()
  ) {
    return null;
  }
  const hasResult = Object.prototype.hasOwnProperty.call(data, "result");
  const args = asRecord(data.args);
  if (!args && !hasResult) return null;
  const toolCallId =
    typeof data.toolCallId === "string" && data.toolCallId.trim()
      ? data.toolCallId
      : null;
  return { text: data.text, args, hasResult, result: data.result, toolCallId };
}

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null
    ? (value as Record<string, unknown>)
    : null;
}

/** 非文件路径的 URI 协议前缀（如 OMP 的 `proc://`、`xd://`、`agent://`）。
 *  Windows 盘符 `C:\` / `C:/` 不含 `://`，不会匹配。 */
const NON_FILE_SCHEME_RE = /^[a-z][a-z0-9+.-]+:\/\//i;

interface PerFileChange {
  path: string;
  preview: string | null;
}

/** OMP 多文件编辑在 `result.details.perFileResults[]` 里给出逐文件 path 与 diff。
 *  仅在字段存在且为数组时返回去重并过滤非文件 URI 后的数组（失败项跳过）；
 *  否则返回 null 走常规路径收集。 */
function resultPerFileChanges(
  result: unknown,
  workspacePath: string,
): PerFileChange[] | null {
  const details = asRecord(asRecord(result)?.details);
  const raw = details?.perFileResults;
  if (!Array.isArray(raw)) return null;
  const byPath = new Map<string, PerFileChange>();
  for (const item of raw) {
    const record = asRecord(item);
    if (!record || record.isError === true || record.is_error === true) continue;
    const rawPath = firstString(record, [...PATH_ARGS, "resolvedPath"]);
    if (!rawPath) continue;
    const cleaned = cleanTargetPath(rawPath);
    if (!cleaned || NON_FILE_SCHEME_RE.test(cleaned)) continue;
    const relative = workspaceRelative(cleaned, workspacePath);
    const diff = stringArg(record, ["diff", "patch"]);
    const preview = diff !== null && diff.trim() ? boundedPreview(diff) : null;
    const existing = byPath.get(relative);
    if (!existing) {
      byPath.set(relative, { path: relative, preview });
    } else if (existing.preview === null && preview !== null) {
      existing.preview = preview;
    }
  }
  return [...byPath.values()];
}

/** 过滤非文件 URI 并按工作区相对路径去重。 */
function dedupeFilePaths(paths: readonly string[], workspacePath: string): string[] {
  const relativePaths: string[] = [];
  for (const raw of paths) {
    const cleaned = cleanTargetPath(raw);
    if (!cleaned || NON_FILE_SCHEME_RE.test(cleaned)) continue;
    const relative = workspaceRelative(cleaned, workspacePath);
    if (!relativePaths.includes(relative)) relativePaths.push(relative);
  }
  return relativePaths;
}

/** OMP edit results report the authoritative target at result.details.path
 *  (`resolvedPath` for write); Claude-style results may carry neither. */
function resultDetailsPath(result: unknown): string | null {
  const details = asRecord(asRecord(result)?.details);
  return details ? firstString(details, [...PATH_ARGS, "resolvedPath"]) : null;
}

/** Engine-reported post-edit diff (OMP edit `details.diff`), when it is a
 *  displayable string; structured patch objects stay out of the event. */
function resultDetailsDiff(result: unknown): string | null {
  const details = asRecord(asRecord(result)?.details);
  const diff = details ? stringArg(details, ["diff", "patch"]) : null;
  return diff !== null && diff.trim() ? boundedPreview(diff) : null;
}

/** First arg whose value is a non-blank string, in declared priority order. */
function firstString(
  args: Record<string, unknown>,
  keys: readonly string[],
): string | null {
  for (const key of keys) {
    const value = args[key];
    if (typeof value === "string" && value.trim()) return value;
  }
  return null;
}

/** The engine's numeric exit code, or null — never parsed from prose. */
function readExitCode(result: unknown): number | null {
  const record = asRecord(result);
  if (!record) return null;
  for (const key of ["exit_code", "exitCode"] as const) {
    const value = record[key];
    if (typeof value === "number" && Number.isFinite(value)) return value;
  }
  return null;
}

function commandFinished(
  base: NormalizedBase,
  command: string,
  cwd: string,
  result: unknown,
  finishedAt: string,
  startedAt?: string,
): NormalizedRuntimeEvent {
  const exitCode = readExitCode(result);
  return {
    ...base,
    kind: "command-finished",
    command,
    cwd,
    exitCode,
    ...(startedAt === undefined ? {} : { startedAt }),
    finishedAt,
    status: exitCode === null ? "unknown" : exitCode === 0 ? "completed" : "failed",
  };
}

function commandIdentity(runId: string, toolCallId: string): string {
  return `${runId}\u0000${toolCallId}`;
}

function rememberPendingCommand(
  runId: string,
  toolCallId: string,
  command: Omit<PendingCommand, "runId" | "ambiguous">,
): void {
  const key = commandIdentity(runId, toolCallId);
  const existing = pendingCommands.get(key);
  pendingCommands.set(key, {
    runId,
    ...command,
    ambiguous: existing !== undefined,
  });
  if (existing !== undefined) return;
  while (pendingCommands.size > MAX_PENDING_COMMANDS) {
    const oldest = pendingCommands.keys().next().value as string | undefined;
    if (oldest === undefined) break;
    pendingCommands.delete(oldest);
  }
}

function takePendingCommand(runId: string, toolCallId: string): PendingCommand | null {
  const key = commandIdentity(runId, toolCallId);
  const pending = pendingCommands.get(key) ?? null;
  pendingCommands.delete(key);
  return pending;
}

function clearPendingCommands(runId: string): void {
  for (const [key, pending] of pendingCommands) {
    if (pending.runId === runId) pendingCommands.delete(key);
  }
}

/** 参数行携带的路径与预览按 toolCallId 暂存到结果行；结果到达后统一消费
 *  并删除（单文件发一条，多文件按文件拆成多条 `file-changed`）。 */
function fileChangeIdentity(runId: string, toolCallId: string): string {
  return `${runId}\u0000${toolCallId}`;
}

function rememberPendingFileChange(
  runId: string,
  toolCallId: string,
  paths: string[],
  preview: string | null,
): void {
  pendingFileChanges.set(fileChangeIdentity(runId, toolCallId), { runId, paths, preview });
  while (pendingFileChanges.size > MAX_PENDING_FILE_CHANGES) {
    const oldest = pendingFileChanges.keys().next().value as string | undefined;
    if (oldest === undefined) break;
    pendingFileChanges.delete(oldest);
  }
}

function takePendingFileChange(runId: string, toolCallId: string): PendingFileChange | null {
  const key = fileChangeIdentity(runId, toolCallId);
  const pending = pendingFileChanges.get(key) ?? null;
  pendingFileChanges.delete(key);
  return pending;
}

function clearPendingFileChanges(runId: string): void {
  for (const [key, pending] of pendingFileChanges) {
    if (pending.runId === runId) pendingFileChanges.delete(key);
  }
}

/** First arg whose value is a string (empty string counts: deleting a file's
 *  content is a real edit and still has a displayable payload). */
function stringArg(args: Record<string, unknown>, keys: readonly string[]): string | null {
  for (const key of keys) {
    const value = args[key];
    if (typeof value === "string") return value;
  }
  return null;
}

/** 按行拆分并去掉单个尾随换行（含 CRLF）造成的空串；空串不产出行。 */
function splitDisplayLines(text: string): string[] {
  if (text.length === 0) return [];
  const trimmed = text.endsWith("\r\n")
    ? text.slice(0, -2)
    : text.endsWith("\n")
      ? text.slice(0, -1)
      : text;
  return trimmed.length === 0 ? [] : trimmed.split(/\r?\n/);
}

function prefixLines(text: string, prefix: string): string {
  return splitDisplayLines(text)
    .map((line) => `${prefix}${line}`)
    .join("\n");
}

function pairPreview(oldString: string | null, newString: string | null): string {
  const lines: string[] = [];
  if (oldString !== null) {
    for (const line of splitDisplayLines(oldString)) lines.push(`-${line}`);
  }
  if (newString !== null) {
    for (const line of splitDisplayLines(newString)) lines.push(`+${line}`);
  }
  return lines.join("\n");
}

/** Clamp by code point so a surrogate pair is never split at the cut. */
function boundedPreview(text: string): string {
  if (text.length <= MAX_FILE_CHANGE_PREVIEW_CHARS) return text;
  let end = MAX_FILE_CHANGE_PREVIEW_CHARS;
  if (/[\uD800-\uDBFF]/.test(text[end - 1])) end -= 1;
  return `${text.slice(0, end)}\n…（预览已截断）`;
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
function inputFilePaths(args: Record<string, unknown> | null): string[] {
  if (!args) return [];
  const input = stringArg(args, ["input"]);
  if (input === null) return [];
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
function collectFileChangePaths(args: Record<string, unknown> | null, previous: string[] = []): string[] {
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
  add(firstString(args, PATH_ARGS));
  for (const path of inputFilePaths(args)) add(path);
  return paths;
}

/**
 * 展示用改动预览（不保证是合法 patch）：优先引擎给的 patch/diff，其次
 * patch 原文（apply_patch / OMP hashline 的 `input`），再次整份新内容，
 * 最后 old→new 片段；MultiEdit 的 edits 依次拼接。
 */
function fileChangePreview(args: Record<string, unknown> | null): string | null {
  if (!args) return null;
  const patch = stringArg(args, ["patch", "diff"]);
  if (patch !== null && patch.trim()) return boundedPreview(patch);

  const rawInput = stringArg(args, ["input"]);
  if (rawInput !== null && rawInput.trim()) return boundedPreview(rawInput);

  const content = stringArg(args, ["content"]);
  if (content !== null) {
    const formatted = prefixLines(content, "+");
    return formatted ? boundedPreview(formatted) : null;
  }

  const oldString = stringArg(args, ["old_string", "oldString"]);
  const newString = stringArg(args, ["new_string", "newString"]);
  if (oldString !== null || newString !== null) {
    const formatted = pairPreview(oldString, newString);
    return formatted ? boundedPreview(formatted) : null;
  }

  const edits = Array.isArray(args.edits) ? args.edits : null;
  if (edits !== null) {
    const chunks: string[] = [];
    for (const edit of edits) {
      const record = asRecord(edit);
      if (!record) continue;
      const oldEdit = stringArg(record, ["old_string", "oldString"]);
      const newEdit = stringArg(record, ["new_string", "newString"]);
      if (oldEdit === null && newEdit === null) continue;
      const formatted = pairPreview(oldEdit, newEdit);
      if (formatted) chunks.push(formatted);
    }
    if (chunks.length > 0) return boundedPreview(chunks.join("\n@@\n"));
  }
  return null;
}

/** Windows tools can mix relative backslashes and resolved absolute paths.
 * Keep absolute paths outside the workspace as reported. */
function workspaceRelative(path: string, workspacePath: string): string {
  const file = path.replace(/\\/g, "/");
  const root = workspacePath.replace(/\\/g, "/").replace(/\/+$/, "");
  if (!root) return path;
  const windows = /^[a-z]:($|\/)/i.test(root) || root.startsWith("//");
  if (windows && !/^(?:[a-z]:|\/)/i.test(file)) return file;
  const boundary = `${root}/`;
  const prefix = file.slice(0, boundary.length);
  const under = windows
    ? prefix.toLowerCase() === boundary.toLowerCase()
    : prefix === boundary;
  return under ? file.slice(boundary.length) : path;
}
