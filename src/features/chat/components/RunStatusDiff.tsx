import { memo, useMemo } from "react";
import { useTranslation } from "react-i18next";
import type { Message } from "@/lib/ipc";
import { cx } from "@/utils/cx";
import { editToolRows } from "./agent-task-steps";
import { parseFileEditArgs, previewEditLines } from "./edit-line-stats";

const PREVIEW_LINES = 100;
const PREVIEW_CHARS = 32_000;

function excerpt(args: unknown, workspacePath: string, file: string) {
  const edit = parseFileEditArgs(args, workspacePath, file);
  if (!edit) return null;
  const { lines, total, addCount, delCount } = previewEditLines(edit, PREVIEW_LINES, 3);
  if (!addCount && !delCount) return { lines: [], truncated: false };

  // A single minified line can still be megabytes. The preview owns its
  // rows, so only the displayed copy is shortened, never the tool payload.
  let remaining = PREVIEW_CHARS;
  for (const [index, line] of lines.entries()) {
    if (line.text.length > remaining) {
      if (remaining && /[\uD800-\uDBFF]/.test(line.text[remaining - 1])) remaining--;
      line.text = line.text.slice(0, remaining);
      lines.length = index + (remaining ? 1 : 0);
      return { lines, truncated: true };
    }
    remaining -= line.text.length;
  }
  return { lines, truncated: total > lines.length };
}

export const RunStatusDiff = memo(function RunStatusDiff({
  messages,
  workspacePath,
  file,
}: {
  messages: Message[];
  workspacePath: string;
  file: string;
}) {
  const { t } = useTranslation();
  // Match the exact projections used by the file list, including confirmed
  // partial successes. A request without a receipt is not an applied diff.
  const latest = useMemo(
    () => editToolRows(messages, workspacePath).findLast(row => row.path === file && row.result != null),
    [messages, workspacePath, file],
  );
  const preview = useMemo(() => excerpt(latest?.args, workspacePath, file), [latest, workspacePath, file]);
  if (!preview?.lines.length) {
    return (
      <p className="px-4 py-3 text-caption-1-regular text-text-secondary">
        {t(preview ? "chat.diffEmpty" : "chat.runDiffUnavailable")}
      </p>
    );
  }

  return (
    <div className="border-t border-separator-border pt-2 pb-2.5 text-caption-1-regular">
      <div className="font-mono leading-[1.76] text-text-primary select-text">
        {preview.lines.map((line, index) => (
          <div
            key={index}
            className={cx(
              "grid grid-cols-[minmax(38px,auto)_18px_minmax(0,1fr)] px-2.5",
              line.type === "add" && "bg-status-green-label/10",
              line.type === "del" && "bg-foreground-icon-error/10",
              line.type === "header" && "bg-background-secondary-default text-text-secondary",
            )}
          >
            <span aria-hidden className="pr-2.5 text-right text-text-tertiary tabular-nums select-none">
              {line.newLineNo ?? line.oldLineNo}
            </span>
            <span className="font-medium select-none">
              {line.type === "add" && <span className="text-status-green-label">+</span>}
              {line.type === "del" && <span className="text-foreground-icon-error">−</span>}
            </span>
            <code className="whitespace-pre-wrap [overflow-wrap:anywhere]">{line.text}</code>
          </div>
        ))}
      </div>
      <p className="mt-2 px-4 text-text-secondary">
        {t("chat.runDiffLatest")}
        {preview.truncated && <span className="ml-2">{t("git.diffTooLarge")}</span>}
      </p>
    </div>
  );
});
