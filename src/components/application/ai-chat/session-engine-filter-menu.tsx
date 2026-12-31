"use client";

import { useLayoutEffect, useMemo, useRef, type ReactNode, type Ref } from "react";
import { useTranslation } from "react-i18next";
import ArrowDown from "lucide-react/dist/esm/icons/arrow-down";
import ArrowUp from "lucide-react/dist/esm/icons/arrow-up";
import Check from "lucide-react/dist/esm/icons/check";
import ListFilter from "lucide-react/dist/esm/icons/list-filter";
import { Dropdown, DropdownPopover, DropdownTrigger } from "@/components/base/dropdown/dropdown";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { cx } from "@/utils/cx";
import type { AiChatRepo } from "./sidebar-types";
import { engineDisplayName, engineSessionCounts, toggleFilterEngine, type SessionEngineFilter } from "./session-engine-filter";

interface EngineFilterMenuProps {
  repos: readonly AiChatRepo[];
  filter: SessionEngineFilter;
  onChange: (change: Partial<SessionEngineFilter>) => void;
}

interface Choice {
  text: string;
  hint?: string;
  icon?: ReactNode;
  selected: boolean;
  onSelect: () => void;
}

const focusRing = "outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring";
const rowLabel = "min-w-8 pl-0.5 text-text-secondary";

function ChoiceRow({ label, choices, selectedRef }: {
  label: string;
  choices: Choice[];
  selectedRef?: Ref<HTMLButtonElement>;
}) {
  return (
    <>
      <span className={rowLabel}>{label}</span>
      <div role="group" aria-label={label} className="flex gap-px rounded-lg bg-background-tertiary-default/65 p-0.5 dark:bg-background-tertiary-hover/40">
        {choices.map(({ text, hint, icon, selected, onSelect }) => (
          <button
            key={text}
            ref={selected ? selectedRef : undefined}
            type="button"
            title={hint}
            aria-pressed={selected}
            onClick={onSelect}
            className={cx(
              focusRing,
              "flex min-h-[25px] min-w-0 flex-1 cursor-pointer items-center justify-center gap-1 rounded-md py-0.5 transition-colors duration-150 motion-reduce:transition-none",
              selected
                ? "bg-background-primary-default text-caption-1-semibold text-text-primary shadow-sm dark:bg-background-tertiary-hover"
                : "text-text-secondary hover:text-text-primary",
            )}
          >
            {icon}
            <span className="truncate">{text}</span>
          </button>
        ))}
      </div>
    </>
  );
}

/** The check shares its space with “Only” on hover or keyboard focus.
 *  Keep both buttons as siblings so either action works independently. */
function EngineChoice({
  engine, count, checked, locked, onToggle, onOnly,
}: {
  engine: string;
  count: number;
  checked: boolean;
  locked: boolean;
  onToggle: () => void;
  onOnly: () => void;
}) {
  const { t } = useTranslation();
  const name = engineDisplayName(engine);
  const summary = t("chat.engineFilterCount", { engine: name, count });
  const hint = locked ? `${summary}\n${t("chat.engineFilterKeepOne")}` : summary;
  return (
    <div
      className={cx(
        "group/engine flex min-w-0 items-center rounded-[7px] transition-colors duration-150 motion-reduce:transition-none",
        checked
          ? "bg-background-tertiary-default/65 text-text-primary dark:bg-background-tertiary-hover/40"
          : "text-text-secondary ring-1 ring-border-button-default ring-inset",
      )}
    >
      <button
        type="button"
        aria-label={name}
        aria-pressed={checked}
        aria-disabled={locked || undefined}
        title={hint}
        onClick={locked ? undefined : onToggle}
        className={cx(
          focusRing,
          "flex min-h-7 min-w-0 flex-1 items-center gap-0.5 rounded-[7px] px-1 py-1 text-left text-caption-2-medium tracking-normal",
          locked ? "cursor-not-allowed" : "cursor-pointer",
        )}
      >
        <EngineIcon engine={engine} size={12} className={cx("size-3 shrink-0", !checked && "opacity-55")} />
        <span className="truncate">{engineDisplayName(engine, true)}</span>
        {checked && (
          <Check
            aria-hidden
            className={cx("ml-auto size-[11px] shrink-0", !locked && "group-focus-within/engine:hidden group-hover/engine:hidden")}
          />
        )}
      </button>
      {count > 0 && !locked && (
        <button
          type="button"
          onClick={onOnly}
          title={t("chat.engineFilterOnlyHint", { engine: name })}
          className={cx(
            focusRing,
            "mr-[3px] hidden min-h-[22px] shrink-0 cursor-pointer items-center rounded-[5px] bg-background-primary-default px-[3px] text-caption-2-medium text-button-ghost-foreground group-focus-within/engine:inline-flex group-hover/engine:inline-flex",
          )}
        >
          {t("chat.engineFilterOnly")}
        </button>
      )}
    </div>
  );
}

/** One persistent menu for the whole tree. Sorting stays available even
 *  when there is only one engine and there is nothing to filter. */
export function SessionEngineFilterMenu({ repos, filter, onChange }: EngineFilterMenuProps) {
  const { t } = useTranslation();
  const { hidden, grouped, sortBy, direction } = filter;
  const sortChoice = useRef<HTMLButtonElement>(null);
  // “All”, “Only” or a zero-count engine can disappear on activation.
  // Keep Escape/Tab inside the dialog even before the next focus-scope frame.
  useLayoutEffect(() => {
    if (document.activeElement === document.body) sortChoice.current?.focus({ preventScroll: true });
  }, [filter]);
  const counts = useMemo(() => engineSessionCounts(repos, hidden), [repos, hidden]);
  const available = counts.map(({ engine }) => engine);
  const shown = available.filter(engine => !hidden.includes(engine));
  const filtering = hidden.length > 0;
  const showEngines = counts.length > 1 || filtering;
  const created = sortBy === "createdAt";
  const ascending = direction === "asc";
  const active = filtering || grouped || created || ascending;
  const label = t("chat.engineFilter");
  const hint = [
    label,
    [t("chat.sessionSortScope"), created ? t("chat.sessionSortCreated") : t("chat.sessionSortUpdated"),
      ascending ? t("chat.sessionOldestFirst") : t("chat.sessionNewestFirst")].join(" · "),
    filtering && t("chat.engineFilterActive", { engines: shown.map(engine => engineDisplayName(engine)).join(", ") }),
    grouped && t("chat.sessionLayoutGrouped"),
  ].filter(Boolean).join("\n");

  return (
    <Dropdown>
      <span title={hint} className="flex">
        <DropdownTrigger
          aria-label={label}
          className={cx(
            "relative flex size-7 items-center justify-center rounded-full transition-colors duration-150 hover:bg-background-tertiary-hover/55",
            active ? "text-button-ghost-foreground" : "text-foreground-icon-secondary hover:text-foreground-icon-primary",
          )}
        >
          <ListFilter className="size-4" aria-hidden />
          {active && <span aria-hidden className="absolute top-1 right-1 size-1.5 rounded-full bg-current" />}
        </DropdownTrigger>
      </span>
      <DropdownPopover
        aria-label={label}
        placement="bottom end"
        className="w-fit rounded-[13px] p-[11px] data-[placement=bottom]:origin-top-right data-[placement=top]:origin-bottom-right"
        // Size the two choices independently of translated row labels.
        dialogClassName="grid grid-cols-[max-content_minmax(0,calc(203px*max(1,var(--ui-font-scale,1))))] items-center gap-x-[7px] gap-y-2 text-caption-1-medium whitespace-nowrap"
      >
        <ChoiceRow label={t("chat.sessionSort")} selectedRef={sortChoice} choices={[
          { text: t("chat.sessionSortUpdated"), selected: !created, onSelect: () => onChange({ sortBy: "updatedAt" }) },
          { text: t("chat.sessionSortCreated"), selected: created, onSelect: () => onChange({ sortBy: "createdAt" }) },
        ]} />
        <ChoiceRow label={t("chat.sessionDirection")} choices={[
          {
            text: t("chat.sessionSortDesc"), hint: t("chat.sessionNewestFirst"), icon: <ArrowDown size={13} aria-hidden />,
            selected: !ascending, onSelect: () => onChange({ direction: "desc" }),
          },
          {
            text: t("chat.sessionSortAsc"), hint: t("chat.sessionOldestFirst"), icon: <ArrowUp size={13} aria-hidden />,
            selected: ascending, onSelect: () => onChange({ direction: "asc" }),
          },
        ]} />
        {showEngines && (
          <>
            <div className={cx(rowLabel, "relative flex min-h-7 items-center self-start")}>
              <span className={filtering ? "invisible" : undefined}>{t("chat.engineFilterLabel")}</span>
              {filtering && (
                <button
                  type="button"
                  title={t("chat.clearEngineFilter")}
                  className={cx(focusRing, "absolute inset-0 cursor-pointer rounded-md pl-0.5 text-left text-button-ghost-foreground")}
                  onClick={() => onChange({ hidden: [] })}
                >
                  {t("chat.engineFilterAll")}
                </button>
              )}
            </div>
            <div role="group" aria-label={t("chat.engineFilterTitle")} className="grid grid-cols-2 gap-[5px]">
              {counts.map(({ engine, count }) => {
                const checked = !hidden.includes(engine);
                return (
                  <EngineChoice
                    key={engine}
                    engine={engine}
                    count={count}
                    checked={checked}
                    locked={checked && shown.length === 1}
                    onToggle={() => onChange({ hidden: toggleFilterEngine(hidden, engine, available) })}
                    onOnly={() => onChange({ hidden: available.filter(item => item !== engine) })}
                  />
                );
              })}
            </div>
          </>
        )}
        {(showEngines || grouped) && (
          <ChoiceRow label={t("chat.sessionLayout")} choices={[
            { text: t("chat.sessionLayoutMixed"), selected: !grouped, onSelect: () => onChange({ grouped: false }) },
            { text: t("chat.sessionLayoutGrouped"), selected: grouped, onSelect: () => onChange({ grouped: true }) },
          ]} />
        )}
      </DropdownPopover>
    </Dropdown>
  );
}
