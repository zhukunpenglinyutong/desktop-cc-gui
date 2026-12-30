import { memo, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { cx } from "@/utils/cx";
import type { TodoItem } from "@/lib/ipc";
import type { AgentTaskStep } from "./agent-task-steps";
import type { EditLineStat as FileStat } from "./edit-line-stats";
import { RollingStat } from "./RollingStat";
import { BreathingDot, SubagentRows, TodoRows } from "./RunStatusDetails";
import { useRunSummary } from "./use-run-summary";

export { BreathingDot };

/**
 * Run-status strip above the composer, ported from the reference app's
 * Composer run-status interaction contract:
 *
 * - Data surfaces as dashed pills (子代理 / 已编辑) on a toolbar row, not
 *   stacked cards; the right edge holds a chrome toggle that hides the whole
 *   pill row (persisted in localStorage).
 * - Clicking a pill floats its panel ABOVE the strip (absolute, never pushes
 *   the message list). Single-open: clicking another pill switches, clicking
 *   the same pill or pressing Esc collapses.
 * - Pills never auto-hide after a turn completes — counts freeze until a
 *   newer turn contributes fresh data. A panel auto-collapses when its
 *   section's data disappears.
 * - The 已编辑 pill carries line stats (+/−) aggregated over the files this
 *   session edited, counted from the session's own edit tool payloads with
 *   workspace git status as a fallback. Each number rolls like an odometer as
 *   the tally grows (see RollingStat) instead of swapping text.
 */

const CHROME_OPEN_KEY = "ccgui.chat.runStatusChromeOpen";

function readChromeOpen(): boolean {
  try {
    return localStorage.getItem(CHROME_OPEN_KEY) !== "0";
  } catch {
    return true; // storage unavailable (private mode) — default to open
  }
}

function writeChromeOpen(open: boolean) {
  try {
    localStorage.setItem(CHROME_OPEN_KEY, open ? "1" : "0");
  } catch {
    // preference simply doesn't persist
  }
}

type SectionId = "todo" | "subagent" | "files";

function baseName(path: string): string {
  const trimmed = path.replace(/[/\\]+$/, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx < 0 ? trimmed : trimmed.slice(idx + 1);
}

function LineStats({ stat }: { stat: FileStat }) {
  // min-w + justify-end: one-digit values keep the pill from twitching, and a
  // growing digit count pushes leftward instead of shifting the label.
  return (
    <span className="inline-flex items-center gap-1 tabular-nums">
      <RollingStat
        className="min-w-[1.5ch] justify-end text-[var(--color-status-unseen)]"
        prefix="+"
        value={stat.additions}
        data-testid="run-status-edit-additions"
      />
      <RollingStat
        className="min-w-[1.5ch] justify-end text-text-error-primary"
        prefix="−"
        value={stat.deletions}
        data-testid="run-status-edit-deletions"
      />
    </span>
  );
}

function BotIcon() {
  return (
    <svg aria-hidden viewBox="0 0 16 16" className="size-3.5 shrink-0" fill="none" stroke="currentColor" strokeWidth="1.5">
      <rect x="3" y="5" width="10" height="8" rx="2" />
      <path d="M8 2v3M5.5 9h.01M10.5 9h.01" strokeLinecap="round" />
    </svg>
  );
}

function ListChecksIcon() {
  return (
    <svg aria-hidden viewBox="0 0 16 16" className="size-3.5 shrink-0" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
      <path d="M6 4h8M6 8h8M6 12h8" />
      <path d="M2 4l1 1 1.5-1.5M2 8l1 1 1.5-1.5M2 12l1 1 1.5-1.5" />
    </svg>
  );
}

function PencilIcon() {
  return (
    <svg aria-hidden viewBox="0 0 16 16" className="size-3.5 shrink-0" fill="currentColor">
      <path d="M11.013 1.427a1.75 1.75 0 0 1 2.474 0l1.086 1.086a1.75 1.75 0 0 1 0 2.474l-8.61 8.61c-.21.21-.47.364-.756.445l-3.251.93a.75.75 0 0 1-.927-.928l.929-3.25c.081-.286.235-.547.445-.758l8.61-8.61Zm.176 1.237-8.61 8.61a.25.25 0 0 0-.063.108l-.62 2.168 2.168-.62a.25.25 0 0 0 .108-.064l8.61-8.61a.25.25 0 0 0 0-.354l-1.086-1.086a.25.25 0 0 0-.354 0Z" />
    </svg>
  );
}

function PanelTopIcon() {
  return (
    <svg aria-hidden viewBox="0 0 16 16" className="size-3.5" fill="none" stroke="currentColor" strokeWidth="1.5">
      <rect x="2" y="2" width="12" height="12" rx="3" />
      <path d="M2 6h12" />
    </svg>
  );
}

function PanelTopCloseIcon() {
  return (
    <svg aria-hidden viewBox="0 0 16 16" className="size-3.5" fill="none" stroke="currentColor" strokeWidth="1.5">
      <rect x="2" y="2" width="12" height="12" rx="3" />
      <path d="M2 6h12M6.5 12.5 8 11l1.5 1.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function Pill({
  selected,
  running,
  label,
  count,
  stats,
  title,
  onClick,
  icon,
}: {
  selected: boolean;
  running?: boolean;
  label: string;
  count?: string;
  stats?: React.ReactNode;
  title?: string;
  onClick: () => void;
  icon: React.ReactNode;
}) {
  return (
    <button
      type="button"
      role="tab"
      aria-selected={selected}
      title={title}
      onClick={onClick}
      className={cx(
        "flex h-[26px] cursor-pointer items-center gap-1.5 rounded-[5px] border border-dashed px-2 text-caption-1-medium transition-colors duration-150",
        selected
          ? "border-foreground-icon-secondary bg-background-tertiary-default/60 text-text-primary"
          : "border-border-button-default text-text-secondary hover:bg-background-tertiary-default/60",
      )}
    >
      {running && <BreathingDot active={true} className="mr-0.5" />}
      {icon}
      <span>{label}</span>
      {count ? <span className="tabular-nums text-text-tertiary">{count}</span> : null}
      {stats}
    </button>
  );
}

function FileRows({
  files,
  perFile,
  total,
  live,
}: {
  files: string[];
  perFile: Map<string, FileStat>;
  total: FileStat | null;
  live: boolean;
}) {
  const { t } = useTranslation();
  return (
    <div data-testid="run-status-files">
      <div className="flex h-8 items-center gap-1.5 px-2.5 text-caption-1-medium text-text-secondary">
        <span>{t("chat.editedFiles", { count: files.length })}</span>
        {total ? <LineStats stat={total} /> : null}
        {live ? (
          <span className="size-1.5 animate-pulse rounded-full bg-foreground-icon-secondary" />
        ) : null}
      </div>
      <ul className="flex flex-col gap-0.5 px-1 pb-1">
        {files.map((file) => {
          const stat = perFile.get(file);
          return (
            <li
              key={file}
              title={file}
              className="flex h-7 items-center gap-2 rounded px-2 text-caption-1-medium"
            >
              <span className="size-1.5 shrink-0 rounded-full bg-background-quaternary-default" />
              <span className="min-w-0 flex-1 truncate text-text-primary">{baseName(file)}</span>
              {stat && <LineStats stat={stat} />}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** Floating panel anchored above the toolbar so it overlays the message
 * list instead of pushing it; collapses via grid-rows animation. */
function RunStatusPanel({
  section,
  steps,
  todos,
  files,
  perFile,
  total,
  live,
}: {
  section: SectionId | null;
  steps: AgentTaskStep[];
  todos: TodoItem[];
  files: string[];
  perFile: Map<string, FileStat>;
  total: FileStat | null;
  live: boolean;
}) {
  return (
    <div
      className={cx(
        "absolute inset-x-0 bottom-full z-20 grid transition-[grid-template-rows,opacity] duration-200 ease-out",
        section ? "grid-rows-[1fr] opacity-100" : "pointer-events-none grid-rows-[0fr] opacity-0",
      )}
    >
      <div className="min-h-0 overflow-hidden">
        <div
          role="tabpanel"
          className="mb-1.5 max-h-[min(40vh,280px)] overflow-y-auto rounded-md border border-dashed border-border-button-default bg-background-primary-default shadow-[0_8px_24px_rgba(0,0,0,0.08)]"
        >
          {section === "subagent" && <SubagentRows steps={steps} />}
          {section === "todo" && <TodoRows items={todos} live={live} />}
          {section === "files" && (
            <FileRows files={files} perFile={perFile} total={total} live={live} />
          )}
        </div>
      </div>
    </div>
  );
}

/** The dashed pill row: one pill per data section, hidden entirely when the
 * section has no data. Counts freeze after a turn completes. */
function RunStatusPills({
  section,
  steps,
  todos,
  files,
  stats,
  streaming,
  onToggle,
}: {
  section: SectionId | null;
  steps: AgentTaskStep[];
  todos: TodoItem[];
  files: string[];
  stats: FileStat | null;
  streaming: boolean;
  onToggle: (id: SectionId) => void;
}) {
  const { t } = useTranslation();
  const completedCount = steps.filter((step) => step.state === "complete").length;
  const anyRunning = streaming && completedCount < steps.length;
  const todosDone = todos.filter((item) => item.status === "complete").length;
  const todosRunning = streaming && todos.some((item) => item.status === "active");
  return (
    <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5" role="tablist">
      {todos.length > 0 && (
        <Pill
          selected={section === "todo"}
          running={todosRunning}
          label={t("chat.todoPill")}
          count={`${todosDone}/${todos.length}`}
          icon={<ListChecksIcon />}
          onClick={() => onToggle("todo")}
        />
      )}
      {steps.length > 0 && (
        <Pill
          selected={section === "subagent"}
          running={anyRunning}
          label={t("chat.subagentPill")}
          count={`${completedCount}/${steps.length}`}
          icon={<BotIcon />}
          onClick={() => onToggle("subagent")}
        />
      )}
      {files.length > 0 && (
        <Pill
          selected={section === "files"}
          label={t("chat.editedPill")}
          title={t("chat.editedFiles", { count: files.length })}
          icon={<PencilIcon />}
          stats={stats ? <LineStats stat={stats} /> : undefined}
          onClick={() => onToggle("files")}
        />
      )}
    </div>
  );
}

/** Right-edge chrome toggle: hides/shows the whole pill row. */
function ChromeToggle({ open, onToggle }: { open: boolean; onToggle: () => void }) {
  const { t } = useTranslation();
  const label = open ? t("chat.runStatusCollapse") : t("chat.runStatusExpand");
  return (
    <button
      type="button"
      onClick={onToggle}
      aria-label={label}
      title={label}
      className="grid size-7 shrink-0 cursor-pointer place-items-center rounded-[5px] border border-dashed border-border-button-default text-foreground-icon-tertiary transition-colors hover:bg-background-tertiary-default/60 hover:text-foreground-icon-secondary"
    >
      {open ? <PanelTopCloseIcon /> : <PanelTopIcon />}
    </button>
  );
}

export const RunStatusStrip = memo(function RunStatusStrip({
  sessionKey,
  engine,
  workspacePath,
}: {
  sessionKey: string;
  engine: string;
  workspacePath: string;
}) {
  const { streaming, steps, todos, files, perFile, total } = useRunSummary(sessionKey, engine, workspacePath);
  const [chromeOpen, setChromeOpen] = useState(readChromeOpen);
  const [section, setSection] = useState<SectionId | null>(null);

  // A section whose data vanished collapses itself.
  // Render-time adjustment (React re-renders before paint): an effect would
  // flash the stale panel for a frame first.
  const sectionData: Record<SectionId, number> = {
    todo: todos.length,
    subagent: steps.length,
    files: files.length,
  };
  if (section && sectionData[section] === 0) setSection(null);

  // Esc collapses the open panel.
  useEffect(() => {
    if (!section) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setSection(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [section]);

  if (steps.length === 0 && files.length === 0 && todos.length === 0) return null;

  const toggleSection = (id: SectionId) =>
    setSection((current) => (current === id ? null : id));
  const toggleChrome = () => {
    setSection(null);
    const next = !chromeOpen;
    writeChromeOpen(next);
    setChromeOpen(next);
  };

  return (
    <div className="relative" data-testid="run-status-strip">
      <RunStatusPanel
        section={section}
        steps={steps}
        todos={todos}
        files={files}
        perFile={perFile}
        total={total}
        live={streaming}
      />
      <div className="flex min-h-7 items-center gap-1.5">
        {chromeOpen ? (
          <RunStatusPills
            section={section}
            steps={steps}
            todos={todos}
            files={files}
            stats={total}
            streaming={streaming}
            onToggle={toggleSection}
          />
        ) : (
          <div className="flex-1" />
        )}
        <ChromeToggle open={chromeOpen} onToggle={toggleChrome} />
      </div>
    </div>
  );
});
