import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { EmptyState } from "@/components/base/empty-state";
import { cx } from "@/utils/cx";
import { SectionTitle, type KindFilter } from "./McpInventoryControls";
import type { McpRuntimeEntry, McpRuntimeSection } from "./types";

function RuntimeEntryRow({ entry }: { entry: McpRuntimeEntry }) {
  const { t } = useTranslation();
  return (
    <li className="flex items-center gap-2 rounded-2lg border border-separator-border px-3 py-2">
      <span className="flex min-w-0 flex-1 items-center gap-2">
        <span className="truncate text-body-regular text-text-primary">{entry.name}</span>
        {entry.builtin ? (
          <span className="shrink-0 rounded-full bg-emerald-50 px-1.5 py-0.5 text-[10px] text-emerald-700 ring-1 ring-emerald-200 dark:bg-emerald-950/40 dark:text-emerald-300 dark:ring-emerald-800/60">
            {t("mcp.builtin")}
          </span>
        ) : null}
      </span>
      <span className="shrink-0 text-caption-1-regular text-text-secondary">
        {entry.toolNames.length > 0
          ? t("mcp.runtime.tools", { count: entry.toolNames.length })
          : (entry.status ?? t("mcp.runtime.statusUnknown"))}
      </span>
    </li>
  );
}

function RuntimeEntryList({
  entries,
  searching,
}: {
  entries: McpRuntimeEntry[];
  searching: boolean;
}) {
  const { t } = useTranslation();
  if (entries.length === 0) {
    return (
      <EmptyState className="py-4">
        <p className="text-body-2-regular">
          {searching ? t("mcp.runtime.noMatch") : t("mcp.runtime.empty")}
        </p>
      </EmptyState>
    );
  }
  return (
    <ul className="flex flex-col gap-1">
      {entries.map((entry) => (
        <RuntimeEntryRow key={entry.name} entry={entry} />
      ))}
    </ul>
  );
}

export function RuntimeBlock({
  section,
  filter,
  query,
}: {
  section: McpRuntimeSection;
  filter: KindFilter;
  query: string;
}) {
  const { t, i18n } = useTranslation();
  // Rendering a formatter is what is slow; the locale change is rare enough
  // that rebuilding on it is fine.
  const timeFormat = useMemo(
    () =>
      new Intl.DateTimeFormat(i18n.language, {
        hour: "2-digit",
        minute: "2-digit",
      }),
    [i18n.language],
  );
  if (filter === "config") return null;
  const needle = query.trim().toLowerCase();
  const entries = needle
    ? section.entries.filter((entry) => entry.name.toLowerCase().includes(needle))
    : section.entries;
  const collected = section.collectedAt
    ? timeFormat.format(new Date(section.collectedAt))
    : null;
  const ready = section.status === "ready" || section.status === "session_ended";
  return (
    <section className="flex flex-col gap-2">
      <SectionTitle>{t("mcp.runtime.title")}</SectionTitle>
      {ready ? (
        <>
          <p className="text-caption-1-regular text-text-tertiary">
            {t(`mcp.runtime.status.${section.status}`)}
            {section.sessionId ? ` · ${t("mcp.runtime.session", { id: section.sessionId })}` : ""}
            {collected ? ` · ${t("mcp.runtime.collectedAt", { time: collected })}` : ""}
          </p>
          <RuntimeEntryList entries={entries} searching={Boolean(needle)} />
        </>
      ) : (
        <p
          className={cx(
            "rounded-2lg bg-background-tertiary-default px-3 py-2 text-caption-1-regular",
            section.status === "unsupported"
              ? "text-text-secondary"
              : "text-text-tertiary",
          )}
        >
          {section.reason ?? t(`mcp.runtime.status.${section.status}`)}
        </p>
      )}
    </section>
  );
}
