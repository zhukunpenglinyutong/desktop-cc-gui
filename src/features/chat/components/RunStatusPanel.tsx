import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import ArrowLeft from "lucide-react/dist/esm/icons/arrow-left";
import Check from "lucide-react/dist/esm/icons/check";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import ChevronUp from "lucide-react/dist/esm/icons/chevron-up";
import Ellipsis from "lucide-react/dist/esm/icons/ellipsis";
import X from "lucide-react/dist/esm/icons/x";
import { cx } from "@/utils/cx";
import { useDismissOnOutsidePress } from "@/utils/use-dismiss-on-outside-press";
import { EntryDetail, EntryRow, FileIcon, StatusButton, statusEntries, type SectionId } from "./RunStatusDetails";
import type { RunSummary } from "./use-run-summary";

const sections = {
  files: { testId: "run-status-files", back: "chat.runFileBack", title: "chat.editedFiles" },
  todo: { testId: "run-status-todos", back: "chat.todoDetailBack", title: "chat.todoPill" },
  subagent: { testId: "run-status-subagents", back: "chat.agentDetailBack", title: "chat.subagentPill" },
} as const;

const rowStyle = [
  "flex w-full cursor-pointer items-center gap-2 rounded-lg px-2.5 text-left text-body-2-regular text-text-primary",
  "outline-none transition-colors duration-150 hover:bg-background-primary-hover active:bg-background-primary-active",
  "focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-focus-ring motion-reduce:transition-none",
].join(" ");

function AgentSummary({ steps }: Pick<RunSummary, "steps">) {
  const { t } = useTranslation();
  const issues = steps.filter(step => step.outcome).length;
  const active = steps.filter(step => step.state === "active").length;
  return (
    <span className={cx("shrink-0 text-caption-1-regular", issues ? "text-foreground-icon-error" : "text-text-secondary")}>
      {issues ? t("chat.runExceptionCount", { count: issues })
        : active ? t("chat.runActiveCount", { count: active }) : t("chat.runAllDone")}
    </span>
  );
}

type PanelProps = {
  id: string;
  section: SectionId;
  summary: RunSummary;
  sorted: boolean;
  onToggleSort: () => void;
  onClose: () => void;
  onHide: () => void;
};

export function RunStatusPanel({ id, section, summary, sorted, onToggleSort, onClose, onHide }: PanelProps) {
  const { t } = useTranslation();
  const [menuOpen, setMenuOpen] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const panel = useRef<HTMLDivElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const restore = useRef<{ key: string; top: number } | null>(null);
  const entries = useMemo(() => statusEntries(section, summary, sorted), [section, summary, sorted]);
  const index = selected === null ? -1 : entries.findIndex(entry => entry.key === selected);
  const current = entries[index];
  const labels = sections[section];
  if (selected !== null && !current) setSelected(null);

  useDismissOnOutsidePress(menuOpen, () => setMenuOpen(false), [menu]);

  function dismissMenu() {
    setMenuOpen(false);
    menu.current?.querySelector("button")?.focus({ preventScroll: true });
  }

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      if (menuOpen) dismissMenu();
      else if (selected !== null) setSelected(null);
      else onClose();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [menuOpen, selected, onClose]);

  // The split pane clips overflow. A tall composer can leave less than 48vh
  // above the strip. Observe only while open and never shift the timeline.
  useLayoutEffect(() => {
    const element = panel.current!;
    const anchor = element.parentElement!;
    const pane = anchor.closest("[data-split-pane]");
    const footer = anchor.parentElement?.parentElement;
    function measure() {
      const top = Math.max(0, pane?.getBoundingClientRect().top ?? 0);
      const room = anchor.getBoundingClientRect().top - top - 16;
      element.style.setProperty("--run-room", `${Math.max(112, room)}px`);
    }
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(pane ?? document.documentElement);
    if (footer) observer.observe(footer);
    return () => observer.disconnect();
  }, []);

  // Resolve selections by identity rather than position. Rows can be
  // reordered by live edits, pagination or newly arrived tool results.
  useLayoutEffect(() => {
    const body = scroll.current!;
    if (selected !== null) {
      body.scrollTop = 0;
      panel.current?.querySelector<HTMLButtonElement>("[data-run-back]")?.focus({ preventScroll: true });
    } else if (restore.current) {
      const { key, top } = restore.current;
      const row = [...body.querySelectorAll<HTMLButtonElement>("[data-run-key]")].find(b => b.dataset.runKey === key);
      restore.current = null;
      body.scrollTop = top;
      row?.focus({ preventScroll: true });
      if (row) {
        const bounds = body.getBoundingClientRect();
        const rect = row.getBoundingClientRect();
        if (rect.top < bounds.top) body.scrollTop += rect.top - bounds.top;
        else if (rect.bottom > bounds.bottom) body.scrollTop += rect.bottom - bounds.bottom;
      }
    }
  }, [selected]);

  function selectItem(position: number) {
    const entry = entries[position];
    if (!entry) return;
    setMenuOpen(false);
    restore.current = { key: entry.key, top: restore.current?.top ?? scroll.current!.scrollTop };
    setSelected(entry.key);
  }

  return (
    <div
      id={id}
      ref={panel}
      role="tabpanel"
      aria-labelledby={`${id}-${section}`}
      data-testid={labels.testId}
      className={cx(
        "absolute bottom-full left-0 z-20 mb-2 flex w-[465px] max-w-full flex-col rounded-xl border border-separator-border bg-background-primary-default shadow-lg",
        "max-h-[min(48vh,376px,var(--run-room))] origin-bottom-left transition-[opacity,scale,translate] duration-150 ease-out",
        "starting:translate-y-1 starting:scale-[0.98] starting:opacity-0 motion-reduce:transition-none",
      )}
      onKeyDown={event => {
        if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.nativeEvent.isComposing) return;
        if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
        const delta = event.key === "ArrowDown" ? 1 : -1;
        event.preventDefault();
        if (current) return selectItem(index + delta);
        const buttons = [...event.currentTarget.querySelectorAll<HTMLButtonElement>(menuOpen ? "[data-run-option]" : "[data-run-key]")];
        const at = buttons.indexOf(event.target as HTMLButtonElement);
        const next = at < 0 ? (delta === 1 ? 0 : buttons.length - 1) : (at + delta + buttons.length) % buttons.length;
        buttons[next]?.focus();
      }}
    >
      <div className="flex min-h-11 shrink-0 items-center gap-1 border-b border-separator-border px-2 py-1.5">
        {current && <StatusButton data-run-back="" label={t(labels.back)} icon={ArrowLeft} onClick={() => setSelected(null)} />}
        {current?.kind === "files" && <span className="mr-1 @max-[335px]:hidden"><FileIcon name={current.label} /></span>}
        <span title={current?.label} className={cx("min-w-0 flex-1 truncate text-body-semibold text-text-primary", !current && "pl-2")}>
          {current ? current.label : t(labels.title, { count: entries.length })}
        </span>
        {current ? (
          <div className="flex shrink-0 items-center text-caption-1-regular text-text-secondary tabular-nums">
            <StatusButton icon={ChevronUp} label={t("chat.runPrevious")} disabled={index === 0} onClick={() => selectItem(index - 1)} />
            {index + 1} / {entries.length}
            <StatusButton icon={ChevronDown} label={t("chat.runNext")} disabled={index === entries.length - 1} onClick={() => selectItem(index + 1)} />
          </div>
        ) : section === "files" ? (
          <div
            className="relative"
            ref={menu}
            onBlur={event => {
              if (event.relatedTarget instanceof Node && !event.currentTarget.contains(event.relatedTarget)) setMenuOpen(false);
            }}
          >
            <StatusButton
              icon={Ellipsis}
              label={t("chat.runFileOptions")}
              aria-expanded={menuOpen}
              onClick={() => setMenuOpen(!menuOpen)}
            />
            {menuOpen && (
              <div className="absolute top-full right-0 z-10 mt-1 w-max max-w-[calc(100cqw-64px)] rounded-xl border border-separator-border bg-background-primary-default p-1 shadow-lg">
                <button type="button" data-run-option="" className={cx(rowStyle, "min-h-8")} aria-pressed={sorted}
                  onClick={() => { onToggleSort(); dismissMenu(); }}>
                  {t("chat.runSortByChanges")}
                  {sorted && <Check className="ml-auto size-4 shrink-0" aria-hidden />}
                </button>
                <button type="button" data-run-option="" className={cx(rowStyle, "min-h-8")} onClick={onHide}>
                  {t("chat.runHide")}
                </button>
              </div>
            )}
          </div>
        ) : section === "subagent" ? <AgentSummary steps={summary.steps} /> : null}
        <StatusButton label={t("common.close")} icon={X} onClick={onClose} />
      </div>
      <div ref={scroll} className="min-h-0 overflow-y-auto overscroll-contain rounded-b-xl">
        {current ? (
          <EntryDetail key={current.key} entry={current} summary={summary} />
        ) : (
          <ul className="p-1.5">
            {entries.map((entry, position) => (
              <li key={entry.key}>
                <button
                  type="button"
                  className={cx(rowStyle, section === "files" ? "min-h-[33px]" : "min-h-[38px]")}
                  title={entry.kind === "files" ? entry.key : entry.label}
                  data-run-key={entry.key}
                  data-run-file={entry.kind === "files" ? entry.key : undefined}
                  data-agent-step-key={entry.kind === "subagent" ? entry.key : undefined}
                  data-todo-item-key={entry.kind === "todo" ? entry.key : undefined}
                  onClick={() => selectItem(position)}
                >
                  <EntryRow entry={entry} live={summary.streaming} />
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
