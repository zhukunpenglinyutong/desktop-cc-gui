import { memo, useId, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import ChevronUp from "lucide-react/dist/esm/icons/chevron-up";
import CircleAlert from "lucide-react/dist/esm/icons/circle-alert";
import Files from "lucide-react/dist/esm/icons/files";
import ListChecks from "lucide-react/dist/esm/icons/list-checks";
import PanelTopClose from "lucide-react/dist/esm/icons/panel-top-close";
import PanelTopOpen from "lucide-react/dist/esm/icons/panel-top-open";
import Users from "lucide-react/dist/esm/icons/users";
import { cx } from "@/utils/cx";
import { useDismissOnOutsidePress } from "@/utils/use-dismiss-on-outside-press";
import { BreathingDot, LineStats, StatusButton, type SectionId } from "./RunStatusDetails";
import { RunStatusPanel } from "./RunStatusPanel";
import { useRunSummary, type RunSummary } from "./use-run-summary";

export { BreathingDot };

const CHROME_OPEN_KEY = "ccgui.chat.runStatusChromeOpen";

function readChromeOpen(): boolean {
  try {
    return localStorage.getItem(CHROME_OPEN_KEY) !== "0";
  } catch {
    return true;
  }
}

function writeChromeOpen(open: boolean) {
  try {
    localStorage.setItem(CHROME_OPEN_KEY, open ? "1" : "0");
  } catch {
    // Keep the in-memory preference when storage is unavailable.
  }
}

type Section = {
  id: SectionId;
  label: string;
  count: string;
  icon: ReactNode;
  title?: string;
  running?: boolean;
  alert?: boolean;
};

/** Share the transcript folds across panel switches. A session change resets
 * navigation immediately, without resetting the Git refresh history. */
export const RunStatusStrip = memo(function RunStatusStrip({
  sessionKey, engine, workspacePath,
}: {
  sessionKey: string;
  engine: string;
  workspacePath: string;
}) {
  const summary = useRunSummary(sessionKey, engine, workspacePath);
  if (!summary.files.length && !summary.steps.length && !summary.todos.length) return null;
  return <StatusBar key={sessionKey} {...summary} />;
});

const StatusBar = memo(function StatusBar(summary: RunSummary) {
  const { total, files, steps, todos, streaming } = summary;
  const { t } = useTranslation();
  const panelId = useId();
  const bar = useRef<HTMLDivElement>(null);
  const [chromeOpen, setChromeOpen] = useState(readChromeOpen);
  const [sortByChanges, setSortByChanges] = useState(false);
  const [section, setSection] = useState<SectionId | null>(null);
  const sections: Section[] = [];
  if (files.length) {
    sections.push({
      id: "files", label: t("chat.editedPill"), count: String(files.length),
      icon: <Files />, title: t("chat.editedFiles", { count: files.length }),
    });
  }
  if (steps.length) {
    const done = steps.filter(step => step.state === "complete" && !step.outcome).length;
    sections.push({
      id: "subagent", label: t("chat.subagentPill"), count: `${done}/${steps.length}`,
      icon: <Users />, running: steps.some(step => step.state === "active"),
      alert: steps.some(step => step.outcome),
    });
  }
  if (todos.length) {
    const done = todos.filter(item => item.status === "complete").length;
    sections.push({
      id: "todo", label: t("chat.todoPill"), count: `${done}/${todos.length}`,
      icon: <ListChecks />, running: streaming && todos.some(item => item.status === "active"),
    });
  }

  const active = sections.find(item => item.id === section);
  if (section && !active) setSection(null);
  useDismissOnOutsidePress(!!active, () => setSection(null), [bar]);

  function toggleChrome() {
    setSection(null);
    writeChromeOpen(!chromeOpen);
    setChromeOpen(!chromeOpen);
    bar.current?.querySelector<HTMLButtonElement>("[data-toggle-status]")?.focus({ preventScroll: true });
  }

  function close() {
    bar.current?.querySelector<HTMLButtonElement>('[aria-selected="true"]')?.focus({ preventScroll: true });
    setSection(null);
  }

  return (
    <div
      ref={bar}
      data-testid="run-status-strip"
      className="@container relative flex min-h-8 items-center gap-1"
      onBlur={event => {
        if (!active || !(event.relatedTarget instanceof Node) || event.currentTarget.contains(event.relatedTarget)) return;
        // The HTTP clipboard fallback temporarily focuses an offscreen
        // textarea, then synchronously restores focus to the copy button.
        queueMicrotask(() => {
          if (bar.current && !bar.current.contains(document.activeElement)) setSection(null);
        });
      }}
    >
      {chromeOpen && (
        <div
          role="tablist"
          aria-label={t("chat.runStatusLabel")}
          className="flex min-w-0 flex-1 flex-wrap items-center gap-y-0.5"
          onKeyDown={event => {
            if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.nativeEvent.isComposing) return;
            if (active && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
              const rows = bar.current?.querySelectorAll<HTMLButtonElement>("[data-run-key]");
              if (!rows?.length) return;
              event.preventDefault();
              rows[event.key === "ArrowDown" ? 0 : rows.length - 1].focus();
              return;
            }
            if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
            const tabs = [...event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
            const index = tabs.indexOf(event.target as HTMLButtonElement);
            const next = (index + (event.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length;
            event.preventDefault();
            tabs[next].focus();
            if (active) setSection(sections[next].id);
          }}
        >
          {sections.map(({ id, label, title, count, icon, running, alert }, i) => (
            <div key={id} className="flex max-w-full items-center">
              {i > 0 && <span aria-hidden className="mx-1.5 h-3.5 w-px bg-separator-border @max-[410px]:hidden" />}
              <button
                id={`${panelId}-${id}`}
                role="tab"
                type="button"
                aria-selected={section === id}
                aria-expanded={section === id}
                aria-controls={section === id ? panelId : undefined}
                title={title}
                onClick={() => setSection(section === id ? null : id)}
                className={cx(
                  "group flex min-h-8 min-w-0 cursor-pointer items-center gap-1.5 rounded-lg px-2 text-body-2-regular",
                  "outline-none transition-colors duration-150 focus-visible:ring-2 focus-visible:ring-border-focus-ring motion-reduce:transition-none",
                  "hover:bg-background-primary-hover hover:text-text-primary active:bg-background-primary-active",
                  "aria-selected:bg-background-tertiary-default/60 aria-selected:text-text-primary",
                  "@max-[410px]:gap-1 @max-[410px]:px-1.5",
                  section === id ? "text-text-primary" : "text-text-secondary",
                )}
              >
                {alert ? (
                  <CircleAlert aria-hidden className="size-4 shrink-0 text-foreground-icon-error" />
                ) : running ? (
                  <BreathingDot active={streaming} />
                ) : (
                  <span aria-hidden className="shrink-0 [&>svg]:size-4 @max-[335px]:hidden">{icon}</span>
                )}
                {id === "files" ? (
                  <>
                    <span className="truncate @max-[380px]:sr-only">{label}</span>
                    <span aria-hidden className="hidden truncate @max-[380px]:block">{t("files.tab")}</span>
                  </>
                ) : <span className="truncate">{label}</span>}
                <span className="text-text-secondary tabular-nums">{count}</span>
                {id === "files" && total && <LineStats stat={total} rolling />}
                <ChevronUp aria-hidden className="size-3.5 shrink-0 text-foreground-icon-secondary transition-transform duration-150 group-aria-selected:rotate-180 motion-reduce:transition-none @max-[410px]:hidden" />
              </button>
            </div>
          ))}
        </div>
      )}
      <StatusButton
        data-toggle-status=""
        className="ml-auto"
        label={t(chromeOpen ? "chat.runStatusCollapse" : "chat.runStatusExpand")}
        icon={chromeOpen ? PanelTopClose : PanelTopOpen}
        onClick={toggleChrome}
      />
      {active && (
        <RunStatusPanel
          key={active.id}
          id={panelId}
          section={active.id}
          summary={summary}
          sorted={sortByChanges}
          onToggleSort={() => setSortByChanges(value => !value)}
          onClose={close}
          onHide={toggleChrome}
        />
      )}
    </div>
  );
});
