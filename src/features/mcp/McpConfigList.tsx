import { useState } from "react";
import { useTranslation } from "react-i18next";
import ChevronDown from "lucide-react/dist/esm/icons/chevron-down";
import { Button } from "@/components/base/buttons/button";
import {
  Dropdown,
  DropdownItem,
  DropdownPopover,
  DropdownTrigger,
} from "@/components/base/dropdown/dropdown";
import { EmptyState } from "@/components/base/empty-state";
import { cx } from "@/utils/cx";
import { EntryActionButtons } from "./McpConfigFormDialog";
import { SectionTitle } from "./McpInventoryControls";
import { EnableToggle, LaunchModeToggle } from "./launch-ui";
import { ProbeActionButton, ProbeStatusChip } from "./probe-ui";
import { probeable } from "./probe-store";
import type {
  McpConfigEntry,
  McpConfigSource,
  McpEngineInventory,
  McpLaunchMode,
  McpSourceInfo,
} from "./types";

function ConfigRow({
  entry,
  pending,
  selected,
  workspacePath,
  onOpen,
  onToggle,
  onLaunchMode,
  onEdit,
  onDelete,
}: {
  entry: McpConfigEntry;
  pending: boolean;
  selected: boolean;
  workspacePath: string | null;
  onOpen: () => void;
  onToggle: (enabled: boolean) => void;
  onLaunchMode: (mode: McpLaunchMode) => void;
  onEdit?: () => void;
  onDelete?: () => void;
}) {
  const { t } = useTranslation();
  const meta = entry.command
    ? `${entry.command}${entry.argsCount > 0 ? ` +${entry.argsCount}` : ""}`
    : (entry.url ?? t("mcp.transportUnknown"));
  return (
    <li
      className={cx(
        "flex items-center gap-2 rounded-2lg border border-separator-border px-3 py-2",
        selected && "bg-background-secondary-hover",
        pending && "opacity-60",
      )}
    >
      <button
        type="button"
        onClick={onOpen}
        aria-label={t("mcp.row.open", { name: entry.name })}
        className="flex min-w-0 flex-1 items-center gap-2 text-left outline-none focus-visible:ring-2 focus-visible:ring-border-focus-ring"
      >
        <span className="flex min-w-0 flex-1 flex-col items-start gap-0.5">
          <span className="flex w-full items-center gap-2">
            <span className="truncate text-body-regular text-text-primary" title={entry.name}>
              {entry.name}
            </span>
            <span className="shrink-0 rounded-full bg-background-tertiary-default px-1.5 py-0.5 text-[10px] text-text-secondary">
              {t(`mcp.source.${entry.source}`)}
            </span>
            {!entry.enabled ? (
              <span className="shrink-0 rounded-full bg-background-tertiary-default px-1.5 py-0.5 text-[10px] text-text-tertiary">
                {t("mcp.disabled")}
              </span>
            ) : null}
          </span>
          <span
            className="w-full truncate text-caption-1-regular text-text-secondary"
            title={meta}
          >
            {entry.transport ? `${entry.transport} · ` : ""}
            {meta}
          </span>
        </span>
        {/* 徽标与两行文字整体垂直居中，和右侧图标在同一水平线；仍在按钮里，点它照样打开详情。 */}
        <ProbeStatusChip entry={entry} />
      </button>
      {/* 检测 · 启动方式 · 启用：都直接放在行里，与状态区共用行的 gap-2，间距一致；
          启用开关常驻最右（只读来源置灰），与原来的开关同列。 */}
      {probeable(entry) ? (
        <ProbeActionButton entry={entry} workspacePath={workspacePath} />
      ) : null}
      <EntryActionButtons entry={entry} onEdit={onEdit} onDelete={onDelete} />
      <LaunchModeToggle entry={entry} pending={pending} onChange={onLaunchMode} />
      <EnableToggle entry={entry} pending={pending} onChange={onToggle} />
    </li>
  );
}

/** Config rows for one engine; shared by the settings page and the `/mcp`
 *  panel so both surfaces show identical state. */
export function McpConfigList({
  entries,
  pendingId,
  selectedId,
  workspacePath,
  onOpen,
  onToggle,
  onLaunchMode,
  onEdit,
  onDelete,
}: {
  entries: McpConfigEntry[];
  pendingId: string | null;
  selectedId: string | null;
  workspacePath: string | null;
  onOpen: (entry: McpConfigEntry) => void;
  onToggle: (entry: McpConfigEntry, enabled: boolean) => void;
  onLaunchMode: (entry: McpConfigEntry, mode: McpLaunchMode) => void;
  onEdit?: (entry: McpConfigEntry) => void;
  onDelete?: (entry: McpConfigEntry) => void;
}) {
  return (
    <ul className="flex flex-col gap-1">
      {entries.map((entry) => (
        <ConfigRow
          key={entry.id}
          entry={entry}
          pending={pendingId === entry.id}
          selected={selectedId === entry.id}
          workspacePath={workspacePath}
          onOpen={() => onOpen(entry)}
          onToggle={(enabled) => onToggle(entry, enabled)}
          onLaunchMode={(mode) => onLaunchMode(entry, mode)}
          onEdit={onEdit ? () => onEdit(entry) : undefined}
          onDelete={onDelete ? () => onDelete(entry) : undefined}
        />
      ))}
    </ul>
  );
}

/** Where this page looks for the engine's config; missing files still show so
 *  an empty inventory never reads as "this CLI has no MCP support". */
export function McpSourceHint({ sources }: { sources: McpSourceInfo[] }) {
  const { t } = useTranslation();
  if (sources.length === 0) return null;
  return (
    <div className="flex flex-col gap-1 rounded-2lg bg-background-tertiary-default px-3 py-2">
      <span className="text-caption-1-medium text-text-secondary">
        {t("mcp.sources.title")}
      </span>
      {sources.map((info) => (
        <span
          key={`${info.source}:${info.path}`}
          className="flex flex-wrap items-baseline gap-x-2 text-caption-1-regular text-text-tertiary"
        >
          <span className="shrink-0">{t(`mcp.source.${info.source}`)}</span>
          <span className="min-w-0 break-all font-mono" title={info.path}>
            {info.path}
          </span>
          {!info.exists ? <span className="shrink-0">{t("mcp.sources.missing")}</span> : null}
        </span>
      ))}
    </div>
  );
}

/** Config list + empty state + source hint for the selected engine. */
export function ConfigSection({
  engine,
  entries,
  pendingId,
  selectedId,
  workspacePath,
  searching,
  noEntries,
  onOpen,
  onToggle,
  onLaunchMode,
  onCreate,
  onEdit,
  onDelete,
}: {
  engine: McpEngineInventory;
  entries: McpConfigEntry[];
  pendingId: string | null;
  selectedId: string | null;
  workspacePath: string | null;
  searching: boolean;
  noEntries: boolean;
  onOpen: (entry: McpConfigEntry) => void;
  onToggle: (entry: McpConfigEntry, enabled: boolean) => void;
  onLaunchMode: (entry: McpConfigEntry, mode: McpLaunchMode) => void;
  onCreate?: (source: McpConfigSource) => void;
  onEdit?: (entry: McpConfigEntry) => void;
  onDelete?: (entry: McpConfigEntry) => void;
}) {
  const { t } = useTranslation();
  const creatableSources = engine.sources.filter(
    (source) => source.creatable === true && source.crudForm,
  );
  const toggleSources = new Set(engine.config.entries.filter((entry) => entry.writable).map((entry) => entry.source));
  const sourceLimits = engine.sources.flatMap(({ source, crudReasonCode }) => {
    if (!crudReasonCode) return [];
    const reason = crudReasonCode === "unverified" && toggleSources.has(source) ? "toggle_only" : crudReasonCode;
    return [{ source, reason }];
  });
  return (
    <section className="flex flex-col gap-2">
      <div className="flex items-center justify-between gap-2">
        <SectionTitle>{t("mcp.config.title")}</SectionTitle>
        {onCreate && creatableSources.length > 0 ? (
          <CreateMenu sources={creatableSources} onSelect={onCreate} />
        ) : null}
      </div>
      {sourceLimits.map(({ source, reason }) => (
        <p key={source} className="text-caption-1-regular text-text-secondary">
          {t(`mcp.source.${source}`)}: {t(`mcp.crudReason.${reason}`)}
        </p>
      ))}
      {entries.length === 0 ? (
        <>
          <EmptyState className="py-6">
            <p className="text-body-2-regular">{t("mcp.config.empty")}</p>
          </EmptyState>
          {noEntries && !searching ? <McpSourceHint sources={engine.sources} /> : null}
        </>
      ) : (
        <McpConfigList
          entries={entries}
          pendingId={pendingId}
          selectedId={selectedId}
          workspacePath={workspacePath}
          onOpen={onOpen}
          onToggle={onToggle}
          onLaunchMode={onLaunchMode}
          onEdit={onEdit}
          onDelete={onDelete}
        />
      )}
    </section>
  );
}

/** 「新增服务」：单一来源是按钮，多个来源是菜单，一个来源一项（标签见 i18n）。 */
function CreateMenu({
  sources,
  onSelect,
}: {
  sources: McpSourceInfo[];
  onSelect: (source: McpConfigSource) => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  if (sources.length === 1) {
    return (
      <Button variant="secondary" size="small" onClick={() => onSelect(sources[0].source)}>
        {t("mcp.config.addServer")}
      </Button>
    );
  }
  return (
    <Dropdown isOpen={open} onOpenChange={setOpen}>
      <DropdownTrigger className="inline-flex h-8 items-center gap-1 rounded-lg border border-border-button-default bg-background-primary-default px-2.5 text-body-2-medium text-text-primary shadow-xs hover:border-border-button-hover hover:bg-background-primary-hover">
        {t("mcp.config.addServerTo")}
        <ChevronDown className="size-4 shrink-0 text-foreground-icon-secondary" aria-hidden />
      </DropdownTrigger>
      <DropdownPopover aria-label={t("mcp.config.addServer")} placement="bottom end" className="w-max min-w-56">
        {sources.map((source) => (
          <DropdownItem
            key={source.source}
            className="px-2 py-1.5 whitespace-nowrap"
            onSelect={() => {
              setOpen(false);
              onSelect(source.source);
            }}
          >
            {t(`mcp.source.${source.source}`)}
          </DropdownItem>
        ))}
      </DropdownPopover>
    </Dropdown>
  );
}
