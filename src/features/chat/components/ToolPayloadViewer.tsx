import { memo, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import Terminal from "lucide-react/dist/esm/icons/terminal";
import FileDiff from "lucide-react/dist/esm/icons/file-diff";
import Copy from "lucide-react/dist/esm/icons/copy";
import Check from "lucide-react/dist/esm/icons/check";
import AlertCircle from "lucide-react/dist/esm/icons/alert-circle";
import CornerDownRight from "lucide-react/dist/esm/icons/corner-down-right";
import { cx } from "@/utils/cx";
import { resultFailed } from "../edit-results";
import { useCopied } from "@/hooks/use-copied";
import { MessageImages } from "./MessageImages";
import { toolImageSource } from "./raster-image";
import {
  parseEditArgs,
  previewEditLines,
  type BoundedDiffLines,
  type EditArgs,
} from "./edit-line-stats";

interface ToolPayloadViewerProps {
  toolName: string;
  path?: string | null;
  args?: unknown;
  result?: unknown;
}

/** Cap rendered payload size in DOM so MB-scale tool outputs (e.g. bash logs,
 *  big diffs) do not freeze layout/scrolling when expanded. */
const TOOL_TEXT_PREVIEW_CHARS = 32_000;
const TOOL_PREVIEW_PARTS = 128;
const TOOL_PREVIEW_IMAGES = 12;
const TOOL_DIFF_PREVIEW_LINES = 400;

/** A diff narrowed to the rendered window. Built once per tool-call args
 *  object: the store replaces a tool row instead of mutating its args, so the
 *  reference survives collapses and re-opening a panel reuses the window
 *  instead of re-materializing a line object per file line. */
interface DiffPreview extends BoundedDiffLines {
  edit: EditArgs;
}

const diffPreviewCache = new WeakMap<object, DiffPreview | null>();

function diffPreviewOf(args: unknown): DiffPreview | null {
  if (!args || typeof args !== "object") return null;
  const cached = diffPreviewCache.get(args);
  if (cached !== undefined) return cached;
  const edit = parseEditArgs(args);
  const preview = edit ? { ...previewEditLines(edit, TOOL_DIFF_PREVIEW_LINES), edit } : null;
  diffPreviewCache.set(args, preview);
  return preview;
}

/** Tool payloads never change in place, so their rendered text is cached per
 *  object identity: the same panel is re-expanded many times. The cache is
 *  skipped above the render cap so a multi-megabyte payload never pins a
 *  second full copy of itself in memory — re-serializing that rare case costs
 *  a few milliseconds, retaining it costs the session's budget. */
const CACHEABLE_TEXT_CHARS = TOOL_TEXT_PREVIEW_CHARS * 4;
const jsonTextCache = new WeakMap<object, string | null>();
const resultTextCache = new WeakMap<object, { text: string; isError: boolean } | null>();

function formatToolArgs(args: unknown): string | null {
  if (args == null) return null;
  if (typeof args === "string") return args;
  if (typeof args !== "object") return JSON.stringify(args, null, 2) ?? null;
  const cached = jsonTextCache.get(args);
  if (cached !== undefined) return cached;
  let text: string | null;
  try {
    const json = JSON.stringify(args, null, 2);
    text = json && json !== "{}" && json !== "[]" ? json : null;
  } catch {
    text = String(args);
  }
  if (text === null || text.length <= CACHEABLE_TEXT_CHARS) jsonTextCache.set(args, text);
  return text;
}

function truncatePreviewText(text: string, limit = TOOL_TEXT_PREVIEW_CHARS): {
  text: string;
  truncated: boolean;
} {
  if (text.length <= limit) {
    return { text, truncated: false };
  }
  // Do not split a surrogate pair (emoji) at the cut, or a stray "\uFFFD" shows.
  const end = /[\uD800-\uDBFF]/.test(text[limit - 1])
    ? limit - 1
    : limit;
  return {
    text: text.slice(0, end),
    truncated: true,
  };
}

function ShowAll({ shown, total, onClick }: { shown: number; total: number; onClick: () => void }) {
  const { t, i18n } = useTranslation();
  return (
    <div className="flex items-center justify-between border-t border-border-secondary/60 bg-background-secondary-default/40 px-3 py-1.5 text-[11px] text-text-tertiary">
      {shown < total && (
        <span>{t("chat.toolPayloadTruncated", {
          shown: shown.toLocaleString(i18n.language),
          total: total.toLocaleString(i18n.language),
        })}</span>
      )}
      <button type="button" onClick={onClick} className="cursor-pointer font-medium text-accent-500 hover:underline">
        {t("chat.toolPayloadShowAll")}
      </button>
    </div>
  );
}

function BoundedPre({ text, className }: { text: string; className?: string }) {
  const [showFull, setShowFull] = useState(false);
  const preview = useMemo(() => truncatePreviewText(text), [text]);
  return (
    <>
      <pre className={className}>{showFull ? text : preview.text}</pre>
      {preview.truncated && !showFull && (
        <ShowAll shown={preview.text.length} total={text.length} onClick={() => setShowFull(true)} />
      )}
    </>
  );
}

/** Check if the tool is an edit/diff operation. */
function isEditTool(name: string): boolean {
  const lower = name.toLowerCase();
  return (
    lower.includes("edit") ||
    lower.includes("write") ||
    lower.includes("patch") ||
    lower.includes("diff")
  );
}

/** Check if the tool is a bash/terminal command. */
function isBashTool(name: string): boolean {
  const lower = name.toLowerCase();
  return (
    lower === "bash" ||
    lower === "sh" ||
    lower === "shell" ||
    lower === "terminal" ||
    lower.includes("command") ||
    lower.includes("exec")
  );
}

/** Git Diff-style file change viewer. Renders the precomputed window so the
 *  panel opens on the click frame; the unbounded line set is built only when
 *  the user asks for every line. */
const FileDiffViewer = memo(function FileDiffViewer({
  preview,
  path,
}: {
  preview: DiffPreview;
  path?: string | null;
}) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();
  const [showAll, setShowAll] = useState(false);
  const { edit, total, addCount, delCount } = preview;
  const lines = useMemo(
    () => showAll ? previewEditLines(edit, Infinity).lines : preview.lines,
    [showAll, edit, preview.lines],
  );
  const filePath = edit.filePath ?? path ?? undefined;
  const copyText = edit.newString ?? edit.content ?? edit.patch ?? edit.oldString ?? "";

  return (
    <div className="mt-1.5 overflow-hidden rounded-md border border-border-secondary bg-background-primary-default text-[12px] font-mono leading-[1.6]">
      {/* Diff Header */}
      <div className="flex items-center justify-between border-b border-border-secondary bg-background-secondary-default px-2.5 py-1.5 text-caption-1-medium text-text-secondary">
        <div className="flex items-center gap-1.5 overflow-hidden">
          <FileDiff className="size-3.5 shrink-0 text-text-tertiary" aria-hidden />
          <span className="truncate" title={filePath}>
            {filePath || t("chat.editedFiles_one", { count: 1 })}
          </span>
          <div className="ml-1.5 flex items-center gap-1 tabular-nums text-[11px]">
            {addCount > 0 && (
              <span className="text-emerald-600 dark:text-emerald-400">+{addCount}</span>
            )}
            {delCount > 0 && (
              <span className="text-red-600 dark:text-red-400">-{delCount}</span>
            )}
          </div>
        </div>
        <button
          type="button"
          aria-label={t("chat.copy")}
          onClick={() => copy(copyText)}
          className="flex size-6 cursor-pointer items-center justify-center rounded text-foreground-icon-secondary transition-colors hover:bg-background-tertiary-hover hover:text-foreground-icon-primary"
        >
          {copied ? (
            <Check className="size-3.5 text-lime-500" aria-hidden />
          ) : (
            <Copy className="size-3.5" aria-hidden />
          )}
        </button>
      </div>

      {/* Diff Content */}
      <div className="max-h-72 overflow-auto py-1">
        {total === 0 ? (
          <div className="px-3 py-2 text-text-tertiary italic">
            {t("chat.diffEmpty")}
          </div>
        ) : (
          <>
            {lines.map((line, idx) => {
              const isAdd = line.type === "add";
              const isDel = line.type === "del";
              const isHdr = line.type === "header";
              return (
                <div
                  key={idx}
                  className={cx(
                    "flex items-baseline px-2 py-[1px] hover:bg-background-secondary-hover/40",
                    isAdd && "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
                    isDel && "bg-red-500/10 text-red-700 dark:text-red-300",
                    isHdr && "bg-background-tertiary-default/50 text-sky-600 dark:text-sky-400 font-semibold"
                  )}
                >
                  {/* Line Numbers */}
                  <span className="w-8 shrink-0 select-none text-right pr-2 text-[10px] text-text-quaternary tabular-nums">
                    {line.oldLineNo ?? ""}
                  </span>
                  <span className="w-8 shrink-0 select-none text-right pr-2 text-[10px] text-text-quaternary tabular-nums">
                    {line.newLineNo ?? ""}
                  </span>
                  {/* Sign */}
                  <span className="w-4 shrink-0 select-none text-center font-bold">
                    {isAdd ? "+" : isDel ? "-" : isHdr ? "@" : " "}
                  </span>
                  {/* Line text */}
                  <span className="flex-1 whitespace-pre-wrap break-all pl-1">
                    {line.text || " "}
                  </span>
                </div>
              );
            })}
            {!showAll && total > TOOL_DIFF_PREVIEW_LINES ? (
              <div className="flex items-center justify-between border-t border-border-secondary/60 bg-background-secondary-default/40 px-3 py-1.5 text-[11px] text-text-tertiary">
                <span>
                  {t("chat.toolDiffTruncated", {
                    shown: TOOL_DIFF_PREVIEW_LINES,
                    total,
                  })}
                </span>
                <button
                  type="button"
                  onClick={() => setShowAll(true)}
                  className="cursor-pointer font-medium text-accent-500 hover:underline"
                >
                  {t("chat.toolPayloadShowAll")}
                </button>
              </div>
            ) : null}
          </>
        )}
      </div>
    </div>
  );
});

/** Parse bash command string and description. */
interface BashArgs {
  command: string;
  description?: string;
  parameters?: string;
}

function parseBashArgs(args: unknown): BashArgs | null {
  if (!args) return null;
  if (typeof args === "string") {
    return args.trim() ? { command: args } : null;
  }
  if (typeof args === "object") {
    const obj = args as Record<string, unknown>;
    const key = ["command", "cmd", "script"].find((field) => typeof obj[field] === "string");
    if (key) {
      const { [key]: command, ...rest } = obj;
      const description = typeof rest.description === "string" ? rest.description : undefined;
      if (description !== undefined) delete rest.description;
      return { command: command as string, description, parameters: formatToolArgs(rest) ?? undefined };
    }
  }
  return null;
}

/** Format execution result to readable string or object format. */
function formatExecutionResult(result: unknown): {
  text: string;
  isError: boolean;
} | null {
  if (result == null) return null;
  if (typeof result === "string") {
    return { text: result, isError: false };
  }
  if (typeof result === "object") {
    const obj = result as Record<string, unknown>;
    // Check for standard stdout/stderr wrapper
    const stdout = typeof obj.stdout === "string" ? obj.stdout : "";
    const stderr = typeof obj.stderr === "string" ? obj.stderr : "";
    const isError = resultFailed(obj) || Boolean(stderr && !stdout);

    if (stdout && stderr) {
      return { text: `${stdout}\n--- stderr ---\n${stderr}`, isError };
    }
    if (stderr) return { text: stderr, isError: true };
    if (stdout) {
      const diagnostic = isError && typeof obj.text === "string" ? obj.text : "";
      return { text: diagnostic && diagnostic !== stdout ? `${stdout}\n${diagnostic}` : stdout, isError };
    }

    // Fallback to JSON serialization
    try {
      const text = JSON.stringify(result, null, 2);
      return text && text !== "{}" ? { text, isError } : null;
    } catch {
      return { text: String(result), isError: false };
    }
  }
  return { text: String(result), isError: false };
}

/** `formatExecutionResult` memoized per payload object (see `resultTextCache`). */
function executionResultOf(result: unknown): { text: string; isError: boolean } | null {
  if (result !== null && typeof result === "object") {
    const cached = resultTextCache.get(result);
    if (cached !== undefined) return cached;
    const formatted = formatExecutionResult(result);
    if (formatted === null || formatted.text.length <= CACHEABLE_TEXT_CHARS) {
      resultTextCache.set(result, formatted);
    }
    return formatted;
  }
  return formatExecutionResult(result);
}

type ToolResultPart =
  | { image: string }
  | { text: string; isError: boolean };

type Fields = Record<string, unknown>;

function fields(value: unknown): Fields | null {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Fields : null;
}

function imageSource(item: unknown): string | null {
  const block = fields(item);
  const src = block?.type === "input_image" ? block.image_url
    : block?.type === "inputImage" ? block.imageUrl
    : block?.type === "image" ? block.ccguiImage : null;
  return typeof src === "string" ? toolImageSource(src) : null;
}

/** Recognize known tool envelopes only. Arbitrary nested data stays inert text. */
function toolResultParts(result: unknown): ToolResultPart[] | null {
  const outer = fields(result);
  const nested = fields(outer?.result);
  const body = Array.isArray(nested?.content) ? nested : outer;
  const key = Array.isArray(body?.contentItems) ? "contentItems" : "content";
  const items = Array.isArray(result) ? result : body?.[key];
  if (!Array.isArray(items) || !items.some(imageSource)) return null;

  const parts: ToolResultPart[] = [];
  for (const item of items) {
    const image = imageSource(item);
    if (image) {
      parts.push({ image });
      continue;
    }
    const block = fields(item);
    if ((block?.type === "input_text" || block?.type === "inputText" || block?.type === "text")
        && typeof block.text === "string") {
      parts.push({ text: block.text, isError: resultFailed(block) });
    } else {
      const formatted = executionResultOf(item);
      if (formatted) parts.push(formatted);
    }
  }
  // Keep status, diagnostics and structured data without serializing the images again.
  if (body && outer) {
    const metadata = { ...body };
    delete metadata[key];
    const remaining = body === outer ? metadata : { ...outer, result: metadata };
    if (body !== outer && !Object.keys(metadata).length) delete remaining.result;
    const formatted = executionResultOf(remaining);
    if (formatted) parts.push({ ...formatted, isError: formatted.isError || resultFailed(body) });
  }
  return parts;
}

function ToolResultImage({ src }: { src: string }) {
  const images = useMemo(() => [src], [src]);
  return <MessageImages images={images} toolResult />;
}

function ToolResultContent({
  parts,
  formatted,
  className,
}: {
  parts: ToolResultPart[] | null;
  formatted: { text: string; isError: boolean } | null;
  className: string;
}) {
  const [showFull, setShowFull] = useState(false);
  if (!parts) {
    return formatted && <BoundedPre text={formatted.text}
      className={cx(className, formatted.isError && "text-red-600 dark:text-red-400")} />;
  }

  const total = parts.reduce((n, part) => n + ("text" in part ? part.text.length : 0), 0);
  const rows = [];
  let shown = 0;
  let images = 0;
  let truncated = false;
  for (const part of parts) {
    // A single preview budget covers the entire receipt. Cap initial loads
    // and element count even for arrays of only images or tiny text parts.
    if (!showFull && (rows.length >= TOOL_PREVIEW_PARTS || ("image" in part && images >= TOOL_PREVIEW_IMAGES))) {
      truncated = true;
      break;
    }
    if ("image" in part) {
      images++;
      rows.push(<ToolResultImage key={rows.length} src={part.image} />);
    } else {
      const text = showFull ? part.text : truncatePreviewText(part.text, TOOL_TEXT_PREVIEW_CHARS - shown).text;
      shown += text.length;
      rows.push(<pre key={rows.length} className={cx(className, part.isError && "text-red-600 dark:text-red-400")}>{text}</pre>);
      if (text.length < part.text.length) {
        truncated = true;
        break;
      }
    }
  }
  return <>{rows}{truncated && <ShowAll shown={shown} total={total} onClick={() => setShowFull(true)} />}</>;
}

/** Terminal-style Bash Command & Result Viewer. */
const BashCommandViewer = memo(function BashCommandViewer({
  toolName,
  command,
  description,
  parameters,
  result,
}: {
  toolName: string;
  command: string;
  description?: string;
  parameters?: string;
  result?: unknown;
}) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();
  const [showResult, setShowResult] = useState(true);

  const parts = useMemo(() => toolResultParts(result), [result]);
  const formattedResult = useMemo(() => parts ? null : executionResultOf(result), [parts, result]);
  const isError = formattedResult?.isError ?? parts?.some((part) => "isError" in part && part.isError) ?? false;

  return (
    <div className="mt-1.5 overflow-hidden rounded-md border border-border-secondary bg-background-primary-default text-[12px] font-mono leading-[1.55]">
      {/* Top Header Bar */}
      <div className="flex items-center justify-between border-b border-border-secondary bg-background-secondary-default px-2.5 py-1.5 text-caption-1-medium text-text-secondary">
        <div className="flex items-center gap-1.5 overflow-hidden">
          <Terminal className="size-3.5 shrink-0 text-text-tertiary" aria-hidden />
          <span className="font-semibold text-text-primary">{toolName}</span>
          {description && (
            <span className="truncate text-text-tertiary font-normal" title={description}>
              · {description}
            </span>
          )}
        </div>
        <button
          type="button"
          aria-label={t("chat.copy")}
          onClick={() => copy(command)}
          className="flex size-6 cursor-pointer items-center justify-center rounded text-foreground-icon-secondary transition-colors hover:bg-background-tertiary-hover hover:text-foreground-icon-primary"
        >
          {copied ? (
            <Check className="size-3.5 text-lime-500" aria-hidden />
          ) : (
            <Copy className="size-3.5" aria-hidden />
          )}
        </button>
      </div>

      {/* Command Block */}
      <div className="bg-background-secondary-default/50 px-3 py-2 text-text-primary">
        <div className="flex items-start gap-2">
          <span className="select-none font-bold text-emerald-600 dark:text-emerald-400">$</span>
          <div className="min-w-0 flex-1">
            <BoundedPre
              text={command}
              className="whitespace-pre-wrap break-all font-mono"
            />
          </div>
        </div>
      </div>

      {parameters && (
        <div className="border-t border-border-secondary px-3 py-2">
          <div className="mb-1 text-caption-1-medium text-text-tertiary">{t("chat.toolCallArgs")}</div>
          <BoundedPre text={parameters} className="whitespace-pre-wrap break-all text-text-secondary" />
        </div>
      )}

      {/* Execution Result Block */}
      {(parts || formattedResult) && (
        <div className="border-t border-border-secondary bg-background-primary-default">
          <div className="flex items-center justify-between px-2.5 py-1 bg-background-secondary-default/30 text-[11px] text-text-tertiary">
            <button
              type="button"
              onClick={() => setShowResult((v) => !v)}
              className="flex items-center gap-1 cursor-pointer hover:text-text-secondary transition-colors"
            >
              <CornerDownRight className="size-3" aria-hidden />
              <span>{t("chat.toolResult")}</span>
              {isError && (
                <span className="flex items-center gap-0.5 text-red-600 dark:text-red-400 font-semibold">
                  <AlertCircle className="size-3" aria-hidden />
                  {t("chat.toolFailed")}
                </span>
              )}
            </button>
          </div>
          {showResult && (
            <ToolResultContent
              parts={parts}
              formatted={formattedResult}
              className={cx(
                "max-h-60 overflow-auto whitespace-pre-wrap break-all px-3 py-2 text-[11px] leading-[1.5]",
                isError
                  ? "text-red-600 dark:text-red-400 bg-red-500/5"
                  : "text-text-secondary"
              )}
            />
          )}
        </div>
      )}
    </div>
  );
});

/** Generic Fallback Tool Args & Result Viewer. */
const GenericToolViewer = memo(function GenericToolViewer({
  args,
  result,
}: {
  args?: unknown;
  result?: unknown;
}) {
  const { t } = useTranslation();
  const [showResult, setShowResult] = useState(true);

  const formattedArgs = useMemo(() => formatToolArgs(args), [args]);

  const parts = useMemo(() => toolResultParts(result), [result]);
  const formattedResult = useMemo(() => parts ? null : executionResultOf(result), [parts, result]);

  if (formattedArgs === null && !parts && !formattedResult) return null;

  return (
    <div className="mt-1.5 overflow-hidden rounded-md border border-border-secondary bg-background-secondary-default text-[11px] font-mono leading-[1.5]">
      {formattedArgs !== null && (
        <div className="p-2">
          <div className="mb-1 text-caption-1-medium text-text-tertiary">
            {t("chat.toolCallArgs")}
          </div>
          <BoundedPre
            text={formattedArgs}
            className="max-h-56 overflow-auto whitespace-pre-wrap break-all text-text-secondary"
          />
        </div>
      )}
      {(parts || formattedResult) && (
        <div className="border-t border-border-secondary bg-background-primary-default p-2">
          <button
            type="button"
            onClick={() => setShowResult((v) => !v)}
            className="mb-1 flex items-center gap-1 text-caption-1-medium text-text-tertiary hover:text-text-secondary cursor-pointer"
          >
            <CornerDownRight className="size-3" aria-hidden />
            <span>{t("chat.toolResult")}</span>
          </button>
          {showResult && (
            <ToolResultContent
              parts={parts}
              formatted={formattedResult}
              className="max-h-56 overflow-auto whitespace-pre-wrap break-all text-text-secondary"
            />
          )}
        </div>
      )}
    </div>
  );
});

/** Unified Entry Point: Automatically dispatches to DiffViewer, BashViewer, or GenericViewer. */
export const ToolPayloadViewer = memo(function ToolPayloadViewer({
  toolName,
  path,
  args,
  result,
}: ToolPayloadViewerProps) {
  // A rejected edit's arguments are a proposal. Show the receipt too.
  if (resultFailed(result) && isEditTool(toolName)) {
    return <GenericToolViewer args={args} result={result} />;
  }
  // 1. Check if it is an edit tool with diffable args
  if (isEditTool(toolName)) {
    const preview = diffPreviewOf(args);
    if (preview) {
      return (
        <>
          <FileDiffViewer preview={preview} path={path} />
          {result != null && <GenericToolViewer result={result} />}
        </>
      );
    }
  }

  // 2. Check if it is a bash/terminal command
  if (isBashTool(toolName)) {
    const bashArgs = parseBashArgs(args);
    if (bashArgs) {
      return (
        <BashCommandViewer
          toolName={toolName}
          command={bashArgs.command}
          description={bashArgs.description}
          parameters={bashArgs.parameters}
          result={result}
        />
      );
    }
  }

  // 3. Fallback to generic viewer
  return <GenericToolViewer args={args} result={result} />;
});
