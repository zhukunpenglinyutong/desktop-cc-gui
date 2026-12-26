import { createPortal } from "react-dom";
import { createContext, useContext, type ReactNode, memo, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TFunction } from "i18next";
import { cx } from "@/utils/cx";
import { useGitStore } from "@/features/git/store";
import type { GitStatus, Message, TodoItem } from "@/lib/ipc";
import { useChatStore } from "../store";
import {
  deriveAgentTaskSteps,
  deriveEditedFiles,
  deriveTodoList,
  sameSummaryHistory,
  type AgentTaskStep,
} from "./agent-task-steps";
import { createEditLineStatsBuilder, type EditLineStat } from "./edit-line-stats";
import { RollingStat } from "./RollingStat";
import { useCoalescedValue } from "@/hooks/use-throttled";

const EMPTY_MESSAGES: Message[] = [];

/** A status summary does not need a per-token cadence; see the coalescing
 *  note at the message subscriptions. */
const STRIP_REFRESH_MS = 250;

/**
 * Run-status strip above the composer, ported from the reference app's
 * Composer run-status interaction contract:
 *
 * - Data surfaces as compact buttons (子代理 / 已编辑) on a toolbar row, not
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

/** Same shape as the session-derived stat; the two sources are interchangeable
 * at the render layer. */
type FileStat = EditLineStat;

function normalizeSlashes(path: string): string {
  return path.replace(/\\/g, "/");
}

/** Line stats for the session-edited files. The session's own edit payloads
 * are authoritative: git status misses gitignored targets (`.omp/**`),
 * non-repo workspaces and files already committed mid-session, which is why
 * the pill used to show no numbers at all. Git status is the fallback for
 * files the transcript recorded without usable args. One file may appear in
 * several git status lists (staged + unstaged) — take the per-side max
 * instead of double-counting. `total` is null only when no file resolved a
 * stat from either source, so stats stay hidden rather than showing zeros. */
function collectFileStats(
  files: string[],
  sessionStats: Map<string, FileStat>,
  status: GitStatus | undefined,
): { perFile: Map<string, FileStat>; total: FileStat | null } {
  const perFile = new Map<string, FileStat>();
  const byRel = new Map<string, FileStat>();
  for (const entry of status
    ? [...status.staged, ...status.unstaged, ...status.untracked]
    : []) {
    const rel = normalizeSlashes(entry.path);
    const prev = byRel.get(rel);
    byRel.set(rel, {
      additions: Math.max(prev?.additions ?? 0, entry.additions ?? 0),
      deletions: Math.max(prev?.deletions ?? 0, entry.deletions ?? 0),
    });
  }
  const total: FileStat = { additions: 0, deletions: 0 };
  let matched = false;
  for (const file of files) {
    const stat = sessionStats.get(file) ?? byRel.get(normalizeSlashes(file));
    if (!stat) continue;
    matched = true;
    perFile.set(file, stat);
    total.additions += stat.additions;
    total.deletions += stat.deletions;
  }
  return { perFile, total: matched ? total : null };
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

export function BreathingDot({
  active = true,
  className,
}: {
  active?: boolean;
  className?: string;
}) {
  if (!active) {
    return (
      <span
        aria-hidden="true"
        className={cx("inline-flex size-2.5 shrink-0 items-center justify-center", className)}
      >
        <span className="size-1.5 rounded-full bg-[var(--color-status-unseen)]" />
      </span>
    );
  }

  return (
    <span
      aria-hidden="true"
      className={cx("relative inline-flex size-2.5 shrink-0 items-center justify-center", className)}
    >
      <span className="absolute inline-flex size-full animate-ping rounded-full bg-blue-400 opacity-75 duration-1000" />
      <span className="relative inline-flex size-1.5 rounded-full bg-blue-500 shadow-[0_0_6px_rgba(59,130,246,0.9)]" />
    </span>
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
        "flex h-7 cursor-pointer items-center gap-1.5 rounded-md border px-2 text-caption-1-medium transition-colors duration-150",
        selected
          ? "border-foreground-icon-secondary bg-background-tertiary-default/60 text-text-primary"
          : "border-transparent text-text-secondary hover:bg-background-secondary-hover",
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

function BackIcon() {
  return (
    <svg aria-hidden viewBox="0 0 16 16" className="size-3.5" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
      <path d="M9.5 4 6 8l3.5 4" />
    </svg>
  );
}

/** One task's full assignment, overlaid on the list inside the same panel:
 *  allows drilling down into task details and execution status. */
function TodoStatusGlyph({
  status,
  live,
  wrap = false,
}: {
  status: TodoItem["status"];
  live: boolean;
  /** Row layout wraps the small glyphs in a sized grid cell; the detail
   *  header places them inline. */
  wrap?: boolean;
}) {
  const glyph =
    status === "complete" ? (
      <svg aria-hidden viewBox="0 0 14 14" className="size-3.5">
        <circle cx="7" cy="7" r="7" fill="var(--color-status-unseen)" />
        <path d="M4 7.5 5.646 9.146a.5.5 0 0 0 .708 0L10 5.5" fill="none" stroke="#fff" strokeWidth="1.5" strokeLinecap="round" />
      </svg>
    ) : status === "active" ? (
      <BreathingDot active={live} />
    ) : status === "blocked" ? (
      <span className="size-1.5 rounded-full bg-text-error-primary" />
    ) : (
      <span className="size-3.5 rounded-full border border-dashed border-border-checkbox-default" />
    );
  return wrap ? <span className="grid size-3.5 place-items-center">{glyph}</span> : glyph;
}

/** Status label for the todo list and detail header; `live` decides whether an
 *  active row reads "running" or is still waiting. */
function todoStatusLabel(
  t: TFunction,
  status: TodoItem["status"],
  live: boolean,
): string {
  if (status === "complete") return t("chat.agentStatusDone");
  if (status === "active") return live ? t("chat.agentStatusRunning") : t("chat.todoStatusPending");
  if (status === "blocked") return t("chat.todoStatusBlocked");
  if (status === "dropped") return "";
  return t("chat.todoStatusPending");
}

/** Text tone shared by the todo status label in both layouts. */
function todoStatusTone(status: TodoItem["status"], live: boolean): string {
  if (status === "complete") return "text-[var(--color-status-unseen)]";
  if (status === "blocked") return "text-text-error-primary";
  if (status === "active" && live) return "text-blue-500";
  return "text-text-secondary";
}

/** The detail body: the assignment, phase, live status, and long payloads. */
function TodoDetailFields({
  item,
  statusLabel,
  statusTone,
}: {
  item: TodoItem;
  statusLabel: string;
  statusTone: string;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-col gap-1.5 rounded bg-background-secondary-default p-2 text-caption-1-medium text-text-secondary">
      <div>
        <span className="text-text-tertiary">{t("chat.todoPill")}: </span>
        <span className="text-text-primary select-text font-medium">{item.content}</span>
      </div>
      {item.phase && (
        <div>
          <span className="text-text-tertiary">{t("chat.todoPhase")}: </span>
          <span className="text-text-primary select-text">{item.phase}</span>
        </div>
      )}
      <div>
        <span className="text-text-tertiary">{t("chat.todoExecutionStatus")}: </span>
        <span className={cx("font-medium", statusTone)}>{statusLabel}</span>
      </div>
      {item.reason && (
        <div className="rounded border border-red-500/20 bg-red-500/10 p-1.5 text-text-error-primary">
          <span className="font-medium">{t("chat.todoBlockReason")}: </span>
          <span className="select-text">{item.reason}</span>
        </div>
      )}
      {item.detail && (
        <pre className="max-h-40 overflow-y-auto rounded bg-background-tertiary-default/60 p-1.5 text-[12px] break-words whitespace-pre-wrap text-text-secondary select-text">
          {item.detail}
        </pre>
      )}
    </div>
  );
}

function TodoDetail({
  item,
  live,
  onBack,
}: {
  item: TodoItem;
  live: boolean;
  onBack: () => void;
}) {
  const { t } = useTranslation();
  const backRef = useRef<HTMLButtonElement>(null);
  useEffect(() => backRef.current?.focus(), []);

  const statusLabel = todoStatusLabel(t, item.status, live);
  const statusTone = todoStatusTone(item.status, live);
  const running = item.status === "active" && live;

  return (
    <div data-testid="todo-detail-overlay" className="flex flex-col gap-1 p-1">
      <div className="flex items-center gap-1.5 px-1">
        <button
          ref={backRef}
          type="button"
          onClick={onBack}
          aria-label={t("chat.todoDetailBack")}
          title={t("chat.todoDetailBack")}
          className="grid size-6 shrink-0 cursor-pointer place-items-center rounded text-foreground-icon-tertiary hover:bg-background-tertiary-hover hover:text-foreground-icon-primary"
        >
          <BackIcon />
        </button>
        <div className="flex min-w-0 items-center gap-1.5">
          {item.phase && (
            <span className="max-w-[40%] truncate text-caption-1-medium text-text-tertiary">
              {item.phase}
            </span>
          )}
          <span className="truncate text-caption-1-medium text-text-primary">{item.content}</span>
        </div>
        <span
          className={cx(
            "ml-auto flex shrink-0 items-center gap-1 text-caption-2-medium",
            statusTone,
            running && "font-medium",
          )}
        >
          <TodoStatusGlyph status={item.status} live={live} />
          <span>{statusLabel}</span>
        </span>
      </div>

      <TodoDetailFields item={item} statusLabel={statusLabel} statusTone={statusTone} />
    </div>
  );
}

function TodoRows({ items, live }: { items: TodoItem[]; live: boolean }) {
  const { t } = useTranslation();
  const [openKey, setOpenKey] = useState<string | null>(null);
  const restoreKey = useRef<string | null>(null);

  useEffect(() => {
    if (openKey !== null) {
      restoreKey.current = openKey;
      return;
    }
    const key = restoreKey.current;
    if (key === null) return;
    restoreKey.current = null;
    for (const button of document.querySelectorAll<HTMLButtonElement>("[data-todo-item-key]")) {
      if (button.dataset.todoItemKey === key) {
        button.focus();
        break;
      }
    }
  }, [openKey]);

  const openItem = openKey ? items.find((item) => (item.id ?? item.content) === openKey) : undefined;
  if (openItem) {
    return (
      <div data-testid="run-status-todos">
        <TodoDetail item={openItem} live={live} onBack={() => setOpenKey(null)} />
      </div>
    );
  }

  const statusText: Record<TodoItem["status"], string> = {
    pending: t("chat.todoStatusPending"),
    active: live ? t("chat.agentStatusRunning") : t("chat.todoStatusPending"),
    complete: t("chat.agentStatusDone"),
    blocked: t("chat.todoStatusBlocked"),
    dropped: "",
  };
  return (
    <ul className="flex flex-col gap-0.5 p-1" data-testid="run-status-todos">
      {items.map((item) => {
        const itemKey = item.id ?? item.content;
        return (
          <li key={itemKey}>
            <button
              type="button"
              data-todo-item-key={itemKey}
              onClick={() => setOpenKey(itemKey)}
              title={item.content}
              className="grid w-full cursor-pointer grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded px-2 py-1.5 text-left transition-colors hover:bg-background-tertiary-default/50"
            >
              <TodoStatusGlyph status={item.status} live={live} wrap />
              <div className="flex min-w-0 items-center gap-1.5">
                {item.phase && (
                  <span className="shrink-0 rounded border border-border-button-default bg-background-tertiary-default px-1 py-0.2 text-[10px] text-text-tertiary">
                    {item.phase}
                  </span>
                )}
                <span
                  className={cx(
                    "truncate text-caption-1-medium",
                    item.status === "complete" ? "text-text-tertiary" : "text-text-primary",
                  )}
                >
                  {item.content}
                </span>
              </div>
              <span
                className={cx(
                  "text-caption-2-medium shrink-0",
                  todoStatusTone(item.status, live),
                  item.status === "active" && live && "font-medium",
                )}
              >
                {statusText[item.status]}
              </span>
            </button>
          </li>
        );
      })}
    </ul>
  );
}

/** One agent's full assignment, overlaid on the list inside the same panel:
 *  task briefs run long, and leaving the strip to read one loses the panel. */
function SubagentDetail({ step, onBack }: { step: AgentTaskStep; onBack: () => void }) {
  const { t } = useTranslation();
  const complete = step.state === "complete";
  // The row that opened this overlay unmounted with the list; move focus
  // into the overlay instead of dropping it on document.body.
  const backRef = useRef<HTMLButtonElement>(null);
  useEffect(() => backRef.current?.focus(), []);
  return (
    <div data-testid="subagent-detail-overlay" className="flex flex-col gap-1 p-1">
      <div className="flex items-center gap-1.5 px-1">
        <button
          ref={backRef}
          type="button"
          onClick={onBack}
          aria-label={t("chat.agentDetailBack")}
          title={t("chat.agentDetailBack")}
          className="grid size-6 shrink-0 cursor-pointer place-items-center rounded text-foreground-icon-tertiary hover:bg-background-tertiary-hover hover:text-foreground-icon-primary"
        >
          <BackIcon />
        </button>
        <div className="flex min-w-0 items-center gap-1.5">
          {step.subagentType && (
            <span className="max-w-[40%] truncate text-caption-1-medium text-text-tertiary">
              {step.subagentType}
            </span>
          )}
          <span className="truncate text-caption-1-medium text-text-primary">{step.label}</span>
        </div>
        <span
          className={cx(
            "ml-auto shrink-0 text-caption-2-medium",
            complete ? "text-[var(--color-status-unseen)]" : "font-medium text-blue-500",
          )}
        >
          {complete ? t("chat.agentStatusDone") : t("chat.agentStatusRunning")}
        </span>
      </div>
      {step.actions?.length ? (
        <div className="px-2 py-2 text-caption-1-medium text-text-secondary">
          <div className="mb-2 text-text-tertiary">{t("chat.agentRecentActions")}</div>
          <ol className="space-y-2 border-l border-separator-border pl-3">
            {step.actions.slice().reverse().map((action, index) => (
              <li key={index} className="break-all first:text-text-primary">{action}</li>
            ))}
          </ol>
        </div>
      ) : null}
      <pre className="max-h-52 overflow-y-auto rounded bg-background-secondary-default px-2 py-1.5 text-caption-1-medium break-words whitespace-pre-wrap text-text-secondary">
        {step.detail ?? step.label}
      </pre>
    </div>
  );
}

function SubagentRows({ steps }: { steps: AgentTaskStep[] }) {
  const { t } = useTranslation();
  // Open detail lives here, not in the strip: closing the panel unmounts this
  // component, so reopening always starts on the list.
  const [openKey, setOpenKey] = useState<string | null>(null);
  // Hand focus back to the row that opened the detail once the list returns.
  const listRef = useRef<HTMLDivElement>(null);
  const restoreKey = useRef<string | null>(null);
  useEffect(() => {
    if (openKey !== null) {
      restoreKey.current = openKey;
      return;
    }
    const key = restoreKey.current;
    if (key === null) return;
    restoreKey.current = null;
    // No CSS.escape in every webview/jsdom: match by dataset instead.
    for (const button of listRef.current?.querySelectorAll<HTMLButtonElement>("[data-agent-step-key]") ?? []) {
      if (button.dataset.agentStepKey === key) {
        button.focus();
        break;
      }
    }
  }, [openKey]);
  const open = openKey ? steps.find((step) => step.key === openKey) : undefined;
  if (open) return (
    <div data-testid="run-status-subagents">
      <SubagentDetail step={open} onBack={() => setOpenKey(null)} />
    </div>
  );
  return (
    <div ref={listRef} data-testid="run-status-subagents">
      <ul className="flex flex-col gap-0.5 p-1">
        {steps.map((step) => {
          const complete = step.state === "complete";
          return (
            <li key={step.key}>
              <button
                type="button"
                data-agent-step-key={step.key}
                onClick={() => setOpenKey(step.key)}
                title={step.label}
                className="grid w-full cursor-pointer grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded-lg px-2 py-1.5 text-left outline-none transition-colors hover:bg-background-tertiary-default/50 focus-visible:ring-2 focus-visible:ring-border-focus-ring"
              >
                <div className="flex items-center justify-center">
                  <BreathingDot active={!complete} />
                </div>
                <div className="min-w-0">
                  <div className="flex min-w-0 items-center gap-1.5">
                    {step.subagentType && (
                      <span className="max-w-[40%] truncate text-caption-1-medium text-text-tertiary">
                        {step.subagentType}
                      </span>
                    )}
                    <span
                      className={cx(
                        "truncate text-caption-1-medium",
                        complete ? "text-text-secondary" : "text-text-primary",
                      )}
                    >
                      {step.label}
                    </span>
                  </div>
                  {(step.actions?.length || step.detail) ? (
                    <div className="mt-1 truncate text-caption-1-regular text-text-tertiary">
                      {step.actions?.at(-1) ?? step.detail}
                    </div>
                  ) : null}
                </div>
                <span
                  className={cx(
                    "text-caption-2-medium flex shrink-0 items-center gap-1",
                    complete
                      ? "text-[var(--color-status-unseen)]"
                      : "font-medium text-blue-500",
                  )}
                >
                  {complete ? t("chat.agentStatusDone") : t("chat.agentStatusRunning")}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
    </div>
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
          className="mb-1.5 max-h-[min(40vh,280px)] overflow-y-auto rounded-xl border border-separator-border bg-background-primary-default shadow-[0_8px_24px_rgba(0,0,0,0.08)]"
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
      className="grid size-7 shrink-0 cursor-pointer place-items-center rounded-md border border-transparent text-foreground-icon-tertiary transition-colors hover:bg-background-tertiary-default/60 hover:text-foreground-icon-secondary"
    >
      {open ? <PanelTopCloseIcon /> : <PanelTopIcon />}
    </button>
  );
}

const AgentDock = createContext<HTMLDivElement | null>(null);

/** Each split owns its portal. Size against the pane, not the window. */
export function ConversationWorkspace({ children }: { children: ReactNode }) {
  const [dock, setDock] = useState<HTMLDivElement | null>(null);
  return (
    <div className="@container flex min-h-0 min-w-0 flex-1">
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <AgentDock.Provider value={dock}>{children}</AgentDock.Provider>
      </div>
      <div ref={setDock} className="hidden min-h-0 empty:hidden @min-[1040px]:block" />
    </div>
  );
}

function AgentRail({ steps }: { steps: AgentTaskStep[] }) {
  const { t } = useTranslation();
  const [collapsed, setCollapsed] = useState(false);
  const [width, setWidth] = useState(288);
  const [drag, setDrag] = useState<{ pointerId: number; startX: number; preview: number } | null>(null);
  const displayedWidth = drag?.preview ?? width;
  const clamp = (value: number) => Math.max(240, Math.min(360, value));
  const dragging = drag !== null;
  useEffect(() => {
    if (!dragging) return;
    const cancel = () => setDrag(null);
    window.addEventListener("blur", cancel);
    return () => window.removeEventListener("blur", cancel);
  }, [dragging]);
  const active = steps.filter((step) => step.state === "active");
  if (!active.length) return null;
  return (
    <aside aria-label={t("chat.subagentPill")}
      style={{ width: collapsed ? 44 : displayedWidth }}
      className={cx(
        "relative flex h-full flex-col border-l border-separator-border/55 bg-background-secondary-default/40 pt-2.5",
        !dragging && "transition-[width] duration-200 ease-out motion-reduce:transition-none",
      )}>
      {!collapsed && (
        <div role="separator" aria-orientation="vertical" tabIndex={0}
          aria-label={t("chat.resizePanel")} aria-valuemin={240} aria-valuemax={360} aria-valuenow={displayedWidth}
          className="group absolute inset-y-0 -left-1 z-10 w-2 cursor-col-resize touch-none outline-none"
          onPointerDown={(event) => {
            if (event.button === 0 && !drag) {
              event.currentTarget.setPointerCapture(event.pointerId);
              setDrag({ pointerId: event.pointerId, startX: event.clientX, preview: width });
            }
          }}
          onPointerMove={(event) => {
            if (drag?.pointerId === event.pointerId) {
              setDrag({ ...drag, preview: clamp(width + drag.startX - event.clientX) });
            }
          }}
          onPointerUp={(event) => {
            if (drag?.pointerId !== event.pointerId) return;
            setWidth(clamp(width + drag.startX - event.clientX));
            setDrag(null);
          }}
          onPointerCancel={(event) => { if (drag?.pointerId === event.pointerId) setDrag(null); }}
          onLostPointerCapture={(event) => { if (drag?.pointerId === event.pointerId) setDrag(null); }}
          onKeyDown={(event) => {
            if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
            event.preventDefault();
            if (!drag) setWidth(clamp(width + (event.key === "ArrowLeft" ? 16 : -16)));
          }}
        >
          <span
            aria-hidden
            className={cx(
              "pointer-events-none absolute inset-y-3 left-1/2 w-0.5 -translate-x-1/2 rounded-full bg-border-focus-ring/70 opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100",
              dragging && "opacity-100",
            )}
          />
        </div>
      )}
      <button type="button" aria-expanded={!collapsed} aria-label={t("chat.subagentPill")}
        className="mx-2 flex h-8 shrink-0 cursor-pointer items-center justify-center gap-2 rounded-lg px-2 text-body-medium text-text-secondary outline-none transition-colors hover:bg-background-secondary-hover hover:text-text-primary focus-visible:ring-2 focus-visible:ring-border-focus-ring"
        onClick={() => { setDrag(null); setCollapsed(!collapsed); }}>
        <BotIcon />
        {!collapsed && <>
          {t("chat.subagentPill")}
          <span className="mr-auto rounded-full bg-background-tertiary-default/80 px-1.5 py-px text-caption-2-medium text-text-secondary">{active.length}</span>
          <span aria-hidden>›</span>
        </>}
      </button>
      {!collapsed && <div className="min-h-0 overflow-y-auto px-1 pt-2"><SubagentRows steps={active} /></div>}
    </aside>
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
  const dock = useContext(AgentDock);
  const liveMessages = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.messages ?? EMPTY_MESSAGES) : EMPTY_MESSAGES,
  );
  const liveSubagentHistory = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.subagentHistory ?? EMPTY_MESSAGES) : EMPTY_MESSAGES,
  );
  const streaming = useChatStore((s) =>
    sessionKey ? (s.bySession[sessionKey]?.streaming ?? false) : false,
  );
  const observedTurn = useChatStore((s) =>
    sessionKey ? s.bySession[sessionKey]?.observedTurn : undefined,
  );
  // Every fold below walks the whole loaded session. Stream flushes replace
  // the array per frame, so the summary republishes at most four times a
  // second instead of re-reading a long transcript on every token.
  // Never pair a new streaming flag with a stale transcript. A quick local
  // send after Stop has a new prompt but no observedTurn to fence old calls.
  // React can batch a stop and a queued send into a single streaming render.
  // The terminal receipt changes even when both sends share a clock tick.
  const lastSettledRun = useChatStore((s) => s.bySession[sessionKey]?.settledRunIds?.at(-1));
  const summaryKey = useMemo(
    () => ({ sessionKey, streaming, observedTurn, lastSettledRun }),
    [sessionKey, streaming, observedTurn, lastSettledRun],
  );
  const messages = useCoalescedValue(
    liveMessages,
    STRIP_REFRESH_MS,
    sameSummaryHistory,
    summaryKey,
  );
  const subagentHistory = useCoalescedValue(
    liveSubagentHistory,
    STRIP_REFRESH_MS,
    sameSummaryHistory,
    summaryKey,
  );
  const allHistory = useMemo(
    () => (subagentHistory.length ? [...subagentHistory, ...messages] : messages),
    [subagentHistory, messages],
  );
  const steps = useMemo(
    () => deriveAgentTaskSteps(allHistory, streaming, engine, observedTurn),
    [allHistory, streaming, engine, observedTurn],
  );
  const files = useMemo(() => deriveEditedFiles(messages, workspacePath), [messages, workspacePath]);
  const todos = useMemo(() => deriveTodoList(allHistory), [allHistory]);
  const buildEditLineStats = useMemo(() => createEditLineStatsBuilder(workspacePath), [sessionKey, workspacePath]);
  const sessionStats = useMemo(() => buildEditLineStats(messages), [buildEditLineStats, messages]);

  // git line stats are the fallback for files the session recorded without an
  // edit payload; force-refresh only when THIS session's turn just settled
  // (streaming: true -> false). Tab switches stay on the git store's 30s TTL.
  const gitStatus = useGitStore((s) =>
    workspacePath ? s.statusByWorkspace[workspacePath] : undefined,
  );
  const refreshGit = useGitStore((s) => s.refresh);
  const prevTurnRef = useRef({ sessionKey, streaming });
  useEffect(() => {
    const prev = prevTurnRef.current;
    prevTurnRef.current = { sessionKey, streaming };
    if (!workspacePath || files.length === 0) return;
    const justSettled = prev.sessionKey === sessionKey && prev.streaming && !streaming;
    void refreshGit(workspacePath, justSettled).catch(() => undefined);
  }, [sessionKey, workspacePath, streaming, files.length, refreshGit]);
  const { perFile, total } = useMemo(
    () => collectFileStats(files, sessionStats, gitStatus),
    [files, sessionStats, gitStatus],
  );

  const [chromeOpen, setChromeOpen] = useState(readChromeOpen);
  const [selection, setSelection] = useState<{ sessionKey: string; section: SectionId } | null>(null);
  const section = selection?.sessionKey === sessionKey ? selection.section : null;

  // Closing during render unmounts the detail's openKey before another
  // session can reuse the same row key. Chrome visibility is a user preference.
  const sectionData: Record<SectionId, number> = {
    todo: todos.length,
    subagent: steps.length,
    files: files.length,
  };
  if (selection && (!section || sectionData[section] === 0)) setSelection(null);

  // Esc collapses the open panel.
  useEffect(() => {
    if (!section) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setSelection(null);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [section]);

  if (steps.length === 0 && files.length === 0 && todos.length === 0) return null;

  const toggleSection = (id: SectionId) =>
    setSelection((current) => (current?.section === id ? null : { sessionKey, section: id }));
  const toggleChrome = () => {
    setSelection(null);
    const next = !chromeOpen;
    writeChromeOpen(next);
    setChromeOpen(next);
  };

  return (
    <div className="relative" data-testid="run-status-strip">
      {dock && steps.some((step) => step.state === "active") &&
        createPortal(<AgentRail key={sessionKey} steps={steps} />, dock)}
      <RunStatusPanel
        section={section}
        steps={steps}
        todos={todos}
        files={files}
        perFile={perFile}
        total={total}
        live={streaming}
      />
      {chromeOpen && !section && steps.some((step) => step.state === "active") && (
        <div className={cx("flex max-h-20 flex-col overflow-y-auto", dock && "@min-[1040px]:hidden")}>
          {steps.filter((step) => step.state === "active").map((step) => (
            <button key={step.key} type="button" onClick={() => toggleSection("subagent")}
              className="flex min-h-7 shrink-0 items-center gap-2 rounded-md px-2 text-caption-1-medium hover:bg-background-secondary-hover">
              <BotIcon />
              <span className="truncate text-text-secondary">{step.label}</span>
              <span className="min-w-0 truncate text-text-tertiary">{step.actions?.at(-1) ?? step.detail}</span>
            </button>
          ))}
        </div>
      )}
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
