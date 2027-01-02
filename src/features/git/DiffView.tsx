import { memo, useEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer, type ReactVirtualizer } from "@tanstack/react-virtual";
import { useTranslation } from "react-i18next";
import ArrowLeft from "lucide-react/dist/esm/icons/arrow-left";
import { IconButton } from "@/components/base/buttons/icon-button";
import { EmptyState } from "@/components/base/empty-state";
import { ImageLightbox } from "@/components/base/image-lightbox";
import {
  ipc,
  type GitFileEntry,
  type GitImageDiff,
  type GitStatus,
} from "@/lib/ipc";
import { errorText } from "@/lib/errors";
import { cx } from "@/utils/cx";
import { useGitStore, type DiffTarget } from "./store";

/* -------------------------------------------------------------------------- */

const DIFF_TRUNCATE_LINES = 2000;
const DIFF_VIRTUALIZE_LINES = 500;

/** Mirrors `files::is_image` in the backend, which also serves the bytes. */
const IMAGE_FILE_RE = /\.(?:png|jpe?g|gif|webp|svg|bmp|ico)$/i;

interface DiffSource {
  workspacePath: string;
  target: DiffTarget;
  status: GitStatus | undefined;
}

function useDiffSource({ workspacePath, target, status }: DiffSource) {
  const [diffText, setDiffText] = useState<string | null>(null);
  const [imageDiff, setImageDiff] = useState<GitImageDiff | null>(null);
  const [error, setError] = useState<string | null>(null);
  const checkedTarget = useRef<DiffTarget | null>(null);
  const isImage = IMAGE_FILE_RE.test(target.file);

  // Each row click supplies a new target. Background status refreshes keep
  // that target, so only changes to this file's side or stats reload it.
  const { staged, entry } = useMemo(() => resolveDiffEntry(status, target), [status, target]);
  const entrySig = entrySignature(entry);
  const statusError = useGitStore((s) => s.errorByWorkspace[workspacePath]);

  useEffect(() => {
    let cancelled = false;
    setError(null);
    // Binary images have no meaningful patch text — libgit2 only reports
    // "Binary files … differ" — so fetch both revisions as data URLs.
    if (isImage) {
      setImageDiff(null);
      ipc
        .gitDiffImages(workspacePath, target.file, staged)
        .then((sides) => {
          if (!cancelled) setImageDiff(sides);
        })
        .catch((err: unknown) => {
          if (!cancelled) setError(errorText(err));
        });
    } else if (!entrySig && checkedTarget.current === target) {
      // The status check removed this row (or reported an error).
      setDiffText("");
    } else {
      setDiffText(null);
      ipc
        .gitDiff(workspacePath, target.file, staged)
        .then(async (text) => {
          if (cancelled) return;
          // An external stage or commit can invalidate the cached row.
          // Check once per click, even if the refreshed row still has no patch.
          if (!text && entrySig && checkedTarget.current !== target) {
            checkedTarget.current = target;
            await useGitStore.getState().refresh(workspacePath, true);
          }
          if (!cancelled) setDiffText(text);
        })
        .catch((err: unknown) => {
          if (!cancelled) setError(errorText(err));
        });
    }
    return () => {
      cancelled = true;
    };
  }, [workspacePath, target, staged, entrySig, isImage]);

  return { diffText, imageDiff, error, statusError, isImage, entry, staged };
}

function useDiffRows(diffText: string | null) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const { lines, truncated } = useMemo<{ lines: AnnotatedLine[] | null; truncated: boolean }>(() => {
    if (diffText === null) return { lines: null, truncated: false };
    if (!diffText) return { lines: [], truncated: false };
    const all = diffText.split("\n");
    const over = all.length > DIFF_TRUNCATE_LINES;
    return { lines: annotateDiff(over ? all.slice(0, DIFF_TRUNCATE_LINES) : all), truncated: over };
  }, [diffText]);

  const virtualize = lines !== null && lines.length > DIFF_VIRTUALIZE_LINES;

  const rowVirtualizer = useVirtualizer({
    count: virtualize && lines ? lines.length : 0,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 20,
    overscan: 30,
  });

  return { lines, truncated, virtualize, rowVirtualizer, scrollRef };
}

export function DiffView({
  workspacePath,
  target,
  status,
  onBack,
}: DiffSource & { onBack: () => void }) {
  const { diffText, imageDiff, error, statusError, isImage, entry, staged } =
    useDiffSource({ workspacePath, target, status });
  const { lines, truncated, virtualize, rowVirtualizer, scrollRef } = useDiffRows(diffText);

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <DiffViewHeader file={target.file} staged={staged} onBack={onBack} />
      {isImage ? (
        <ImageDiffBody file={target.file} sides={imageDiff} error={error} />
      ) : (
        <div ref={scrollRef} className="min-h-0 flex-1 overflow-auto">
          <DiffContent
            error={error ?? (lines?.length === 0 ? statusError : null)}
            clean={status !== undefined && !entry}
            lines={lines}
            truncated={truncated}
            virtualize={virtualize}
            rowVirtualizer={rowVirtualizer}
          />
        </div>
      )}
    </div>
  );
}

/** Back button + file path + staged/unstaged label above the diff. */
function DiffViewHeader({
  file,
  staged,
  onBack,
}: {
  file: string;
  staged: boolean;
  onBack: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center gap-1 border-b border-separator-border px-2 py-1.5">
      <IconButton
        icon={ArrowLeft}
        size="small"
        aria-label={t("git.back")}
        onClick={onBack}
      />
      <span
        className="min-w-0 flex-1 truncate font-mono text-xs text-text-secondary"
        title={file}
      >
        {file}
      </span>
      <span className="shrink-0 text-xs text-text-tertiary">
        {staged ? t("git.staged") : t("git.unstaged")}
      </span>
    </div>
  );
}

/** Error / loading / virtualized / plain render branches of the diff body. */
function DiffContent({
  error,
  clean,
  lines,
  truncated,
  virtualize,
  rowVirtualizer,
}: {
  error: string | null;
  clean: boolean;
  lines: AnnotatedLine[] | null;
  truncated: boolean;
  virtualize: boolean;
  rowVirtualizer: ReactVirtualizer<HTMLDivElement, Element>;
}) {
  const { t } = useTranslation();
  return (
    <>
      {error ? (
        <p role="alert" className="p-3 text-xs text-text-error-primary">{error}</p>
      ) : lines === null ? (
        <p className="p-3 text-body-medium text-text-tertiary">{t("common.loading")}</p>
      ) : lines.length === 0 ? (
        <EmptyState className="h-full p-3 text-center text-body-medium" role="status">
          {clean ? t("git.noChanges") : t("git.diffUnavailable")}
        </EmptyState>
      ) : virtualize ? (
        <div style={{ height: rowVirtualizer.getTotalSize(), position: "relative" }}>
          {rowVirtualizer.getVirtualItems().map((row) => (
            <div
              key={row.key}
              data-index={row.index}
              ref={rowVirtualizer.measureElement}
              style={{
                position: "absolute",
                top: 0,
                left: 0,
                transform: `translateY(${row.start}px)`,
              }}
              className="w-full"
            >
              <DiffLine line={lines[row.index]} />
            </div>
          ))}
        </div>
      ) : (
        <div className="py-1">
          {/* Unnumbered rows (file headers, `\ No newline` markers) can repeat
              their text, so the row position is the only stable key. */}
          {lines.map((line, index) => (
            <DiffLine key={index} line={line} />
          ))}
        </div>
      )}
      {truncated && lines !== null && (
        <p className="sticky bottom-0 bg-background-primary-default px-3 py-1.5 text-xs text-text-tertiary">
          {t("git.diffTooLarge")}
        </p>
      )}
    </>
  );
}

/** Before / after image preview. Sides that do not exist in a revision are
 *  dropped, so a newly added image shows one pane, not an empty compare. */
function ImageDiffBody({
  file,
  sides,
  error,
}: {
  file: string;
  sides: GitImageDiff | null;
  error: string | null;
}) {
  const { t } = useTranslation();
  const [zoom, setZoom] = useState<{ src: string; label: string } | null>(null);

  if (error) {
    return <p className="p-3 text-xs text-text-error-primary">{error}</p>;
  }
  if (sides === null) {
    return <p className="p-3 text-body-medium text-text-tertiary">{t("common.loading")}</p>;
  }
  const both = sides.old !== null && sides.new !== null;
  const panes: { key: string; label: string; src: string }[] = [];
  if (sides.old !== null) {
    panes.push({
      key: "old",
      label: both ? t("git.imageBefore") : t("git.deleted"),
      src: sides.old,
    });
  }
  if (sides.new !== null) {
    panes.push({
      key: "new",
      label: both ? t("git.imageAfter") : t("git.newFile"),
      src: sides.new,
    });
  }
  if (panes.length === 0) {
    return <p className="p-3 text-body-medium text-text-tertiary">{t("git.noChanges")}</p>;
  }

  return (
    <>
      <div className="flex min-h-0 flex-1 gap-2 p-2">
        {panes.map((pane) => (
          <div
            key={pane.key}
            className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden rounded-lg border border-separator-border bg-background-secondary-default"
          >
            <div className="shrink-0 border-b border-separator-border px-2 py-1 text-caption-1-medium text-text-tertiary">
              {pane.label}
            </div>
            <div className="min-h-0 flex-1 overflow-auto p-2">
              <button
                type="button"
                onClick={() => setZoom({ src: pane.src, label: pane.label })}
                aria-label={`${pane.label}: ${file}`}
                title={t("chat.zoomIn")}
                className="flex h-full w-full cursor-zoom-in items-center justify-center"
              >
                <img
                  src={pane.src}
                  alt=""
                  className="max-h-full max-w-full object-contain"
                />
              </button>
            </div>
          </div>
        ))}
      </div>
      {zoom && (
        <ImageLightbox
          src={zoom.src}
          name={`${zoom.label} · ${file}`}
          onClose={() => setZoom(null)}
        />
      )}
    </>
  );
}

interface AnnotatedLine {
  text: string;
  oldNo: number | null;
  newNo: number | null;
}

/** Follow a file moved between groups. A partially staged file has two
 *  different patches, so the clicked side always wins when it still exists. */
function resolveDiffEntry(
  status: GitStatus | undefined,
  target: DiffTarget,
): { staged: boolean; entry: GitFileEntry | undefined } {
  const matches = (e: GitFileEntry) => e.path === target.file;
  const staged = status?.staged.find(matches);
  const worktree = status?.unstaged.find(matches) ?? status?.untracked.find(matches);
  if (staged && (target.staged || !worktree)) return { staged: true, entry: staged };
  if (worktree) return { staged: false, entry: worktree };
  return { staged: target.staged, entry: undefined };
}

/** Changes when the file's status row does — used to retrigger the diff load. */
function entrySignature(entry: GitFileEntry | undefined): string {
  return entry
    ? `${entry.status}:${entry.additions ?? ""}:${entry.deletions ?? ""}`
    : "";
}

/** Assign old/new line numbers from @@ hunk headers (unified diff). */
function annotateDiff(lines: string[]): AnnotatedLine[] {
  let oldLine = 0;
  let newLine = 0;
  let inHunk = false;
  return lines.map((text) => {
    const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(text);
    if (hunk) {
      oldLine = Number(hunk[1]);
      newLine = Number(hunk[2]);
      inHunk = true;
      return { text, oldNo: null, newNo: null };
    }
    // `\ No newline at end of file` annotates the line above it; it is not
    // a line of either file.
    if (!inHunk || text.startsWith("\\")) return { text, oldNo: null, newNo: null };
    if (text.startsWith("+")) return { text, oldNo: null, newNo: newLine++ };
    if (text.startsWith("-")) return { text, oldNo: oldLine++, newNo: null };
    return { text, oldNo: oldLine++, newNo: newLine++ };
  });
}

/** Classify a unified-diff line; `+++`/`---` file headers are not add/del. */
function diffLineKind(text: string): "add" | "del" | "hunk" | null {
  if (text.startsWith("+") && !text.startsWith("+++")) return "add";
  if (text.startsWith("-") && !text.startsWith("---")) return "del";
  if (text.startsWith("@@")) return "hunk";
  return null;
}

const DiffLine = memo(function DiffLine({ line }: { line: AnnotatedLine }) {
  const text = line.text;
  const kind = diffLineKind(text);
  return (
    <div
      className={cx(
        "code-typography flex whitespace-pre-wrap break-all font-mono leading-[1.6]",
        kind === "add" && "bg-green-500/10",
        kind === "del" && "bg-red-500/10",
      )}
    >
      <span className="w-9 shrink-0 pr-2 text-right text-text-tertiary select-none">
        {line.oldNo ?? ""}
      </span>
      <span className="w-9 shrink-0 pr-2 text-right text-text-tertiary select-none">
        {line.newNo ?? ""}
      </span>
      <span
        className={cx(
          "min-w-0 flex-1 pr-3",
          kind === "add" && "text-state-success-text",
          kind === "del" && "text-text-error-primary",
          kind === "hunk" && "text-status-blue-text",
          kind === null && "text-text-secondary",
        )}
      >
        {text.length > 0 ? text : " "}
      </span>
    </div>
  );
});
