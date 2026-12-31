import { useTranslation } from "react-i18next";
import Check from "lucide-react/dist/esm/icons/check";
import Circle from "lucide-react/dist/esm/icons/circle";
import CircleAlert from "lucide-react/dist/esm/icons/circle-alert";
import CircleCheck from "lucide-react/dist/esm/icons/circle-check";
import CircleMinus from "lucide-react/dist/esm/icons/circle-minus";
import Copy from "lucide-react/dist/esm/icons/copy";
import LoaderCircle from "lucide-react/dist/esm/icons/loader-circle";
import { IconButton, type IconButtonProps } from "@/components/base/buttons/icon-button";
import { getFileTreeIconSvg } from "@/features/files/fileIcons";
import { useCopied } from "@/hooks/use-copied";
import type { TodoItem } from "@/lib/ipc";
import { cx } from "@/utils/cx";
import type { AgentTaskStep } from "./agent-task-steps";
import type { EditLineStat } from "./edit-line-stats";
import { formatDuration } from "./format-duration";
import { RollingStat } from "./RollingStat";
import { RunStatusDiff } from "./RunStatusDiff";
import type { RunSummary } from "./use-run-summary";

export type StatusEntry =
  | { kind: "files"; key: string; label: string; directory?: string; stat?: EditLineStat }
  | { kind: "subagent"; key: string; label: string; step: AgentTaskStep }
  | { kind: "todo"; key: string; label: string; item: TodoItem };
export type SectionId = StatusEntry["kind"];

export function statusEntries(section: SectionId, summary: RunSummary, sorted: boolean): StatusEntry[] {
  if (section === "todo") {
    // OMP phase snapshots can contain several identically titled tasks,
    // including repeated tasks in a single phase, without any task id.
    const seen = new Map<string, number>();
    return summary.todos.map(item => {
      const identity = item.id ? `id:${item.id}` : JSON.stringify([item.phase, item.content]);
      const occurrence = seen.get(identity) ?? 0;
      seen.set(identity, occurrence + 1);
      return { kind: "todo", key: `${occurrence}:${identity}`, label: item.content, item };
    });
  }
  if (section === "subagent") {
    return summary.steps.map(step => {
      // Some unnamed dispatches carry the role in both the label and the
      // structured field. Keep the assignment first and the type in detail.
      const prefix = step.subagentType ? `[${step.subagentType}] ` : "";
      const label = step.label.startsWith(prefix) ? step.label.slice(prefix.length) : step.label;
      return { kind: "subagent", key: step.key, label, step };
    });
  }
  const names = new Set<string>();
  const duplicates = new Set<string>();
  const files = summary.files.map(key => {
    const label = key.split(/[\\/]/).pop() || key;
    if (names.has(label)) duplicates.add(label);
    names.add(label);
    return { kind: "files" as const, key, label, stat: summary.perFile.get(key) };
  });
  const count = (stat?: EditLineStat) => stat ? stat.additions + stat.deletions : -1;
  if (sorted) files.sort((a, b) => count(b.stat) - count(a.stat));
  return duplicates.size ? files.map(file => duplicates.has(file.label)
    ? { ...file, directory: file.key.slice(0, -file.label.length) || "./" }
    : file) : files;
}

export function StatusButton({ label, className, ...props }: Omit<IconButtonProps, "aria-label"> & { label: string }) {
  return (
    <IconButton
      size="small"
      title={label}
      aria-label={label}
      className={cx(
        "rounded-lg border-0 bg-transparent text-foreground-icon-secondary shadow-none hover:text-text-primary",
        "focus-visible:ring-inset focus-visible:ring-offset-0 disabled:bg-transparent motion-reduce:transition-none",
        className,
      )}
      {...props}
    />
  );
}

export function BreathingDot({ active = true }: { active?: boolean }) {
  return (
    <span aria-hidden className="relative grid size-4 shrink-0 place-items-center text-[var(--color-status-streaming)]">
      {active && <span className="absolute size-2 animate-ping rounded-full bg-current opacity-50 motion-reduce:animate-none" />}
      <span className="size-1.5 rounded-full bg-current" />
    </span>
  );
}

/** Only the summary rolls. The list keeps two static, right-aligned number columns. */
export function LineStats({ stat, rolling }: { stat: EditLineStat; rolling?: boolean }) {
  if (rolling) {
    return (
      <span className="inline-flex shrink-0 items-center gap-1.5 text-body-2-medium tabular-nums">
        <RollingStat className="text-status-green-label" prefix="+" value={stat.additions} data-testid="run-status-edit-additions" />
        <RollingStat className="text-foreground-icon-error" prefix="−" value={stat.deletions} data-testid="run-status-edit-deletions" />
      </span>
    );
  }
  return (
    <span className="ml-auto flex shrink-0 gap-2.5 text-right text-body-2-medium tabular-nums">
      <span className={cx("min-w-[4ch]", stat.additions ? "text-status-green-label" : "text-text-secondary")}>+{stat.additions}</span>
      <span className={cx("min-w-[3.5ch]", stat.deletions ? "text-foreground-icon-error" : "text-text-secondary")}>−{stat.deletions}</span>
    </span>
  );
}

type TaskEntry = Exclude<StatusEntry, { kind: "files" }>;

function taskStatus(entry: TaskEntry, live: boolean) {
  if (entry.kind === "subagent") {
    return entry.step.outcome ?? entry.step.state;
  }
  return entry.item.status === "active" && !live ? "pending" : entry.item.status;
}

const statusKeys = {
  active: "chat.agentStatusRunning",
  complete: "chat.agentStatusDone",
  blocked: "chat.todoStatusBlocked",
  pending: "chat.todoStatusPending",
  failed: "chat.toolFailed",
  stopped: "chat.agentStatusStopped",
  timeout: "chat.agentStatusTimeout",
  dropped: "chat.agentStatusStopped",
} as const;

function StatusMark({ status }: { status: keyof typeof statusKeys }) {
  const size = "size-4 shrink-0";
  switch (status) {
    case "complete": return <CircleCheck aria-hidden className={cx(size, "text-status-green-label")} />;
    case "active": return <LoaderCircle aria-hidden className={cx(size, "animate-spin text-[var(--color-status-streaming)] motion-reduce:animate-none")} />;
    case "pending": return <Circle aria-hidden className={cx(size, "text-foreground-icon-tertiary")} />;
    case "stopped":
    case "dropped": return <CircleMinus aria-hidden className={cx(size, "text-text-secondary")} />;
    default: return <CircleAlert aria-hidden className={cx(size, "text-foreground-icon-error")} />;
  }
}

function statusTone(status: keyof typeof statusKeys) {
  if (status === "failed" || status === "timeout" || status === "blocked") return "text-foreground-icon-error";
  return status === "active" ? "text-[var(--color-status-streaming)]" : "text-text-secondary";
}

export function FileIcon({ name }: { name: string }) {
  // The file tree resolves the extension to a built-in icon, never file contents.
  return (
    <span
      aria-hidden
      className="shrink-0 text-foreground-icon-secondary [&>svg]:size-[18px]"
      dangerouslySetInnerHTML={{ __html: getFileTreeIconSvg(name, false) }}
    />
  );
}

export function EntryRow({ entry, live }: { entry: StatusEntry; live: boolean }) {
  const { t } = useTranslation();
  if (entry.kind === "files") {
    return (
      <>
        <FileIcon name={entry.label} />
        <span className="truncate">{entry.label}</span>
        {entry.directory && <span className="max-w-[40%] truncate text-caption-1-regular text-text-secondary">{entry.directory}</span>}
        {entry.stat && <LineStats stat={entry.stat} />}
      </>
    );
  }
  const status = taskStatus(entry, live);
  const duration = entry.kind === "subagent" ? formatDuration(entry.step.durationMs) : null;
  return (
    <>
      <StatusMark status={status} />
      <span className="min-w-0 flex-1 truncate">{entry.label}</span>
      {entry.kind === "subagent" && entry.step.subagentType && <span className="sr-only">{entry.step.subagentType}</span>}
      {entry.kind === "todo" && entry.item.phase && (
        <span className="max-w-[30%] truncate text-caption-1-regular text-text-secondary">{entry.item.phase}</span>
      )}
      {duration && <time className="shrink-0 text-caption-1-regular text-text-secondary tabular-nums">{duration}</time>}
      <span className={cx("shrink-0 text-caption-1-medium", statusTone(status), status === "complete" && "sr-only")}>
        {t(statusKeys[status])}
      </span>
    </>
  );
}

function FileDetail({ entry, summary }: { entry: Extract<StatusEntry, { kind: "files" }>; summary: RunSummary }) {
  const { t } = useTranslation();
  const { copied, copy } = useCopied();
  return (
    <div data-testid="run-file-detail">
      <div className="flex items-center gap-1 px-4 py-2 text-caption-1-regular text-text-secondary">
        <span className="min-w-0 select-text [overflow-wrap:anywhere]">{entry.key}</span>
        <StatusButton
          icon={copied ? Check : Copy}
          label={t(copied ? "common.copied" : "files.copyPath")}
          onClick={() => copy(entry.key)}
        />
        {entry.stat && <LineStats stat={entry.stat} />}
      </div>
      <RunStatusDiff messages={summary.messages} workspacePath={summary.workspacePath} file={entry.key} />
    </div>
  );
}

export function EntryDetail({ entry, summary }: { entry: StatusEntry; summary: RunSummary }) {
  const { t } = useTranslation();
  if (entry.kind === "files") return <FileDetail entry={entry} summary={summary} />;

  const status = taskStatus(entry, summary.streaming);
  const agent = entry.kind === "subagent" ? entry.step : null;
  const task = entry.kind === "todo" ? entry.item : null;
  const duration = formatDuration(agent?.durationMs);
  return (
    <div
      className="space-y-3 px-4 py-3 text-body-2-regular text-text-primary select-text [overflow-wrap:anywhere]"
      data-testid={agent ? "subagent-detail-overlay" : "todo-detail-overlay"}
    >
      <div className="flex flex-wrap items-center gap-2 text-caption-1-regular text-text-secondary">
        <StatusMark status={status} />
        <span className={statusTone(status)}>{t(statusKeys[status])}</span>
        {duration && <time className="tabular-nums">{duration}</time>}
        {agent?.agentId && agent.agentId !== entry.label && <span>{agent.agentId}</span>}
        {agent?.subagentType && <span>{agent.subagentType}</span>}
        {task?.phase && <span>{t("chat.todoPhase")} · {task.phase}</span>}
      </div>
      <div>
        <div className="mb-1 text-caption-1-medium text-text-secondary">{t("chat.todoPill")}</div>
        <pre className="font-sans whitespace-pre-wrap">{agent?.detail || entry.label}</pre>
        {task?.detail && task.detail !== entry.label && <div className="mt-1 whitespace-pre-wrap">{task.detail}</div>}
      </div>
      {task?.reason && (
        <p className="text-foreground-icon-error">{t("chat.todoBlockReason")} · {task.reason}</p>
      )}
    </div>
  );
}
