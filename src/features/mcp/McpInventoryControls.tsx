import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import Activity from "lucide-react/dist/esm/icons/activity";
import RefreshCw from "lucide-react/dist/esm/icons/refresh-cw";
import Search from "lucide-react/dist/esm/icons/search";
import { Button } from "@/components/base/buttons/button";
import { Input } from "@/components/base/input/input";
import { CenteredSpinner } from "@/components/base/empty-state";
import { Chip } from "@/components/base/chips/chip";
import { EngineIcon } from "@/components/foundations/icons/engine-icon";
import { ActionFeedbackIcon, type ActionFeedback } from "@/components/base/action-feedback";
import { engineLabel } from "./labels";
import type { McpEngineId, McpEngineInventory } from "./types";

export type KindFilter = "all" | "config" | "runtime";

export function SectionTitle({ children }: { children: React.ReactNode }) {
  return <h3 className="text-body-medium text-text-primary">{children}</h3>;
}

/** Engine-level support statement for the selected tab. */
function SupportNote({ engine }: { engine: McpEngineInventory }) {
  const { t } = useTranslation();
  const name = engineLabel(engine.id);
  if (engine.support === "none") {
    return (
      <p className="rounded-2lg bg-background-tertiary-default px-3 py-2 text-caption-1-regular text-text-secondary">
        {t("mcp.support.none", { name })}
      </p>
    );
  }
  if (engine.support === "plugin") {
    return (
      <p className="rounded-2lg bg-background-tertiary-default px-3 py-2 text-caption-1-regular text-text-secondary">
        {t("mcp.support.plugin", { name })}
      </p>
    );
  }
  return null;
}

/** Engine tab strip: every engine gets a tab, configured count or not. */
export function EngineTabs({
  engines,
  activeId,
  onSelect,
}: {
  engines: McpEngineInventory[];
  activeId: McpEngineId | null;
  onSelect: (id: McpEngineId) => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {engines.map((item) => (
        <Chip
          key={item.id}
          selected={activeId === item.id}
          title={
            item.config.entries.length > 0
              ? t("mcp.tabCount", { count: item.config.entries.length })
              : engineLabel(item.id)
          }
          onClick={() => onSelect(item.id)}
        >
          <span className="flex items-center gap-1">
            <EngineIcon engine={item.id} size={12} />
            {engineLabel(item.id)}
            {item.config.entries.length > 0 ? (
              <span className="text-text-tertiary">{item.config.entries.length}</span>
            ) : null}
          </span>
        </Chip>
      ))}
    </div>
  );
}

/** Search, 「检测全部」 and refresh; the parent owns the refresh feedback cycle. */
export function McpToolbar({
  query,
  onQueryChange,
  loading,
  probingAll,
  probeableCount,
  onProbeAll,
  refreshFeedback,
  onRefresh,
}: {
  query: string;
  onQueryChange: (value: string) => void;
  loading: boolean;
  probingAll: boolean;
  probeableCount: number;
  onProbeAll: () => void;
  refreshFeedback: ActionFeedback;
  onRefresh: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center gap-2">
      <Input
        aria-label={t("mcp.searchPlaceholder")}
        placeholder={t("mcp.searchPlaceholder")}
        value={query}
        onChange={onQueryChange}
        leadingIcon={Search}
        size="small"
        className="flex-1"
      />
      <Button
        variant="secondary"
        size="small"
        title={t("mcp.probe.hint")}
        disabled={loading || probingAll || probeableCount === 0}
        leadingIcon={Activity}
        onClick={onProbeAll}
      >
        {t("mcp.probe.checkAll")}
      </Button>
      <Button
        variant="secondary"
        size="small"
        disabled={loading || refreshFeedback === "running"}
        onClick={onRefresh}
      >
        <ActionFeedbackIcon icon={RefreshCw} feedback={refreshFeedback} spin />
        {t("common.refresh")}
      </Button>
    </div>
  );
}

/** Kind chips plus the config/runtime counts and the last probe time. */
export function KindFilterBar({
  kind,
  onKindChange,
  configCount,
  runtimeCount,
  checkedAt,
}: {
  kind: KindFilter;
  onKindChange: (kind: KindFilter) => void;
  configCount: number;
  runtimeCount: number;
  checkedAt: number | null;
}) {
  const { t, i18n } = useTranslation();
  const timeFormat = useMemo(
    () =>
      new Intl.DateTimeFormat(i18n.language, {
        hour: "2-digit",
        minute: "2-digit",
      }),
    [i18n.language],
  );
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {(["all", "config", "runtime"] as const).map((value) => (
        <Chip key={value} selected={kind === value} onClick={() => onKindChange(value)}>
          {t(`mcp.filter.${value}`)}
        </Chip>
      ))}
      <span className="ml-1 text-caption-1-regular text-text-tertiary">
        {t("mcp.count", { config: configCount, runtime: runtimeCount })}
        {checkedAt
          ? ` · ${t("mcp.probe.lastChecked", {
              time: timeFormat.format(new Date(checkedAt)),
            })}`
          : ""}
      </span>
    </div>
  );
}

/** First-paint spinner and load errors; background reloads keep the list. */
export function InventoryStatus({
  loading,
  hasInventory,
  error,
  onReload,
}: {
  loading: boolean;
  hasInventory: boolean;
  error: string | { message: string } | null;
  onReload: () => void;
}) {
  const { t } = useTranslation();
  if (loading && !hasInventory) {
    return <CenteredSpinner className="py-10" />;
  }
  if (typeof error === "string") {
    return (
      <div className="flex flex-col items-start gap-2 py-6">
        <p role="alert" className="text-body-2-regular text-text-error-primary">
          {error}
        </p>
        <Button variant="secondary" size="small" onClick={onReload}>
          {t("common.refresh")}
        </Button>
      </div>
    );
  }
  if (error) {
    return (
      <p role="alert" className="text-body-2-regular text-text-error-primary">
        {error.message}
      </p>
    );
  }
  return null;
}

/** Toggle/probe failures, shown under the inventory status block. */
export function InventoryAlerts({
  toggleError,
  probeError,
}: {
  toggleError: string | null;
  probeError: string | null;
}) {
  return (
    <>
      {toggleError ? (
        <p role="alert" className="text-body-2-regular text-text-error-primary">
          {toggleError}
        </p>
      ) : null}
      {probeError ? (
        <p role="alert" className="text-body-2-regular text-text-error-primary">
          {probeError}
        </p>
      ) : null}
    </>
  );
}

/** Support statement, missing-CLI note and config parse errors. */
export function EngineNotices({ engine }: { engine: McpEngineInventory }) {
  const { t } = useTranslation();
  return (
    <>
      <SupportNote engine={engine} />
      {engine.support !== "none" && !engine.available ? (
        <p className="rounded-2lg bg-background-tertiary-default px-3 py-2 text-caption-1-regular text-text-secondary">
          {t("mcp.notInstalled")}
        </p>
      ) : null}
      {engine.config.errors.length > 0 ? (
        <ul className="flex flex-col gap-1">
          {engine.config.errors.map((error) => (
            <li
              key={`${error.source}:${error.path}`}
              className="rounded-2lg border border-separator-border px-3 py-2 text-caption-1-regular"
            >
              <span className="text-text-error-primary">{error.message}</span>
              <span className="ml-2 break-all font-mono text-text-tertiary">{error.path}</span>
            </li>
          ))}
        </ul>
      ) : null}
    </>
  );
}
