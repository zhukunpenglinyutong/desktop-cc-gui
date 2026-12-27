/**
 * 设置 → 能力扩展 → MCP.
 *
 * Every engine the app can drive gets a tab, whether or not it ships MCP
 * support: the config inventory (what the CLI files declare, enable switches
 * only for sources whose write semantics are verified) and the runtime
 * inventory (what a live session actually connected, workspace- and
 * session-scoped, with its collection time). Engines that carry MCP through
 * plugins say so; engines without MCP say so instead of showing an empty
 * list as if nothing were configured. A vendor's runtime that this app cannot
 * query states that rather than pretending there are no servers.
 */
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { useActionFeedback } from "@/components/base/action-feedback";
import { LocalOnlyNotice } from "@/components/application/settings/local-only-notice";
import { useChatStore } from "@/features/chat/store";
import { isWeb } from "@/lib/transport";
import { McpDetailDialog } from "./McpDetailDialog";
import {
  McpConfigFormDialog,
  McpDeleteConfirmDialog,
  type McpConfigFormMode,
} from "./McpConfigFormDialog";
import {
  latestCheckedAt,
  probeable,
  useAutoProbe,
  useMcpProbeStore,
} from "./probe-store";
import { configErrorText, engineIdFromHash } from "./labels";
import type {
  McpConfigEntry,
  McpConfigSource,
  McpEngineId,
  McpEngineInventory,
  McpLaunchMode,
  McpServerInput,
} from "./types";
import { useMcpInventory, type McpInventoryStore } from "./useMcpInventory";
import { ConfigSection } from "./McpConfigList";
import { RuntimeBlock } from "./McpRuntimeBlock";
import {
  EngineNotices,
  EngineTabs,
  InventoryAlerts,
  InventoryStatus,
  KindFilterBar,
  McpToolbar,
  type KindFilter,
} from "./McpInventoryControls";

// The command panel shares the same configuration and runtime views.
export { McpConfigList, McpSourceHint } from "./McpConfigList";
export { RuntimeBlock };

function useInventoryFilters() {
  const [engineId, setEngineId] = useState<McpEngineId>(
    () => (engineIdFromHash(window.location.hash) as McpEngineId | null) ?? "claude",
  );
  const [query, setQuery] = useState("");
  const [kind, setKind] = useState<KindFilter>("all");
  return { engineId, setEngineId, query, setQuery, kind, setKind };
}

type Filters = ReturnType<typeof useInventoryFilters>;

function useProbeStatus(engine: McpEngineInventory | null, workspace: string | null) {
  const probeAll = useMcpProbeStore((state) => state.probeAll);
  const probingAll = useMcpProbeStore((state) => state.runningAll);
  const probeError = useMcpProbeStore((state) => state.error);
  const probeResults = useMcpProbeStore((state) => state.results);

  useAutoProbe(engine?.config.entries, workspace, !isWeb);
  const probeableCount = useMemo(
    () => (engine?.config.entries ?? []).filter(probeable).length,
    [engine],
  );
  const checkedAt = useMemo(
    () => latestCheckedAt(engine?.config.entries ?? [], probeResults),
    [engine, probeResults],
  );
  return {
    probingAll, probeError, probeableCount, checkedAt,
    onProbeAll: () => void probeAll(engine?.config.entries ?? [], workspace, { force: true }),
  };
}

function useInventoryActions(
  store: McpInventoryStore,
  engine: McpEngineInventory | null,
  activeWorkspace: string | null,
) {
  const { t } = useTranslation();
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [formDialog, setFormDialog] = useState<McpConfigFormMode | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<{ entry: McpConfigEntry; workspace: string | null } | null>(null);
  const refreshAction = useActionFeedback({ spin: true });
  const [toggleError, setToggleError] = useState<string | null>(null);
  // 弹窗跟随回读后的清单，切换开关后显示的是文件里的真实状态。
  const selected = useMemo(
    () => engine?.config.entries.find((entry) => entry.id === selectedId) ?? null,
    [engine, selectedId],
  );

  const handleToggle = (entry: McpConfigEntry, enabled: boolean) => {
    setToggleError(null);
    void store.setEnabled(entry, enabled).catch((error: unknown) => {
      setToggleError(configErrorText(t, error));
    });
  };
  const handleLaunchMode = (entry: McpConfigEntry, mode: McpLaunchMode) => {
    setToggleError(null);
    void store.setLaunchMode(entry, mode).catch((error: unknown) => {
      setToggleError(error instanceof Error ? error.message : String(error));
    });
  };
  const handleFormSubmit = (input: McpServerInput): Promise<void> => {
    if (formDialog?.kind === "create") return store.createEntry(formDialog.source, input, formDialog.workspace);
    if (formDialog?.kind === "edit") return store.updateEntry(formDialog.entry, input, formDialog.workspace);
    return Promise.resolve();
  };
  const handleDelete = async () => {
    if (!deleteTarget) return;
    await store.deleteEntry(deleteTarget.entry, deleteTarget.workspace);
    if (selectedId === deleteTarget.entry.id) setSelectedId(null);
  };

  const handleRefresh = () => {
    if (refreshAction.feedback === "running") return;
    void refreshAction.start(() => store.reload()).catch(() => undefined);
  };

  const onCreate = (source: McpConfigSource) => {
    const info = engine?.sources.find((candidate) => candidate.source === source);
    if (info?.crudForm) {
      setFormDialog({ kind: "create", source, path: info.path, options: info.crudForm, workspace: activeWorkspace });
    }
  };
  const onEdit = (entry: McpConfigEntry) => {
    const options = engine?.sources.find((candidate) => candidate.source === entry.source)?.crudForm;
    if (options) setFormDialog({ kind: "edit", entry, options, workspace: activeWorkspace });
  };
  const onDelete = (entry: McpConfigEntry) => setDeleteTarget({ entry, workspace: activeWorkspace });
  return {
    selected, setSelectedId, toggleError, formDialog, setFormDialog, deleteTarget, setDeleteTarget,
    handleFormSubmit, handleDelete, handleRefresh, refreshFeedback: refreshAction.feedback,
    rowActions: {
      onOpen: (entry: McpConfigEntry) => setSelectedId(entry.id),
      onToggle: handleToggle, onLaunchMode: handleLaunchMode, onCreate, onEdit, onDelete,
    },
  };
}

type InventoryActions = ReturnType<typeof useInventoryActions>;

function InventoryDialogs({
  actions, store, activeWorkspace,
}: {
  actions: InventoryActions;
  store: McpInventoryStore;
  activeWorkspace: string | null;
}) {
  const {
    selected, setSelectedId, formDialog, setFormDialog, deleteTarget, setDeleteTarget,
    handleFormSubmit, handleDelete, rowActions,
  } = actions;
  return (
    <>
      {selected ? (
        <McpDetailDialog
          entry={selected}
          pending={store.pendingId === selected.id}
          workspacePath={activeWorkspace}
          onToggle={(enabled) => rowActions.onToggle(selected, enabled)}
          onLaunchMode={(mode) => rowActions.onLaunchMode(selected, mode)}
          onClose={() => setSelectedId(null)}
        />
      ) : null}
      {formDialog ? (
        <McpConfigFormDialog
          mode={formDialog}
          onSubmit={handleFormSubmit}
          onClose={(refresh) => {
            setFormDialog(null);
            if (refresh) void store.reload();
          }}
        />
      ) : null}
      {deleteTarget ? (
        <McpDeleteConfirmDialog
          entry={deleteTarget.entry}
          onConfirm={handleDelete}
          onClose={(refresh) => {
            setDeleteTarget(null);
            if (refresh) void store.reload();
          }}
        />
      ) : null}
    </>
  );
}

function WorkspaceInventory({
  activeWorkspace, filters,
}: {
  activeWorkspace: string | null;
  filters: Filters;
}) {
  const { engineId, setEngineId, query, setQuery, kind, setKind } = filters;
  const store = useMcpInventory(activeWorkspace);
  const canManage = store.inventoryWorkspace === activeWorkspace;
  // Inventory reloads replace the object; memoizing the engines array is what
  // keeps the `engine` lookup (and everything derived from it) stable between
  // renders that do not change the inventory.
  const engines = useMemo(() => store.inventory?.engines ?? [], [store.inventory]);
  const engine = useMemo(
    () => !canManage ? null : engines.find((item) => item.id === engineId) ?? engines[0] ?? null,
    [canManage, engines, engineId],
  );
  const actions = useInventoryActions(store, engine, activeWorkspace);
  const { selected, setSelectedId, handleRefresh, refreshFeedback, toggleError } = actions;
  const { probingAll, probeError, probeableCount, checkedAt, onProbeAll } = useProbeStatus(engine, activeWorkspace);

  const filteredEntries = useMemo(() => {
    if (!engine) return [];
    const needle = query.trim().toLowerCase();
    return engine.config.entries.filter(
      (entry) => !needle || entry.name.toLowerCase().includes(needle),
    );
  }, [engine, query]);

  const showConfig = kind !== "runtime";
  const noEntries = (engine?.config.entries.length ?? 0) === 0;
  const searching = query.trim().length > 0;
  return (
    <div className="flex w-full flex-col gap-4">
      <EngineTabs
        engines={engines}
        activeId={engine?.id ?? null}
        onSelect={(id) => {
          setEngineId(id);
          setSelectedId(null);
        }}
      />
      <McpToolbar
        query={query}
        onQueryChange={setQuery}
        loading={store.loading}
        probingAll={probingAll}
        probeableCount={probeableCount}
        onProbeAll={onProbeAll}
        refreshFeedback={refreshFeedback}
        onRefresh={handleRefresh}
      />
      <KindFilterBar
        kind={kind}
        onKindChange={setKind}
        configCount={engine?.config.entries.length ?? 0}
        runtimeCount={engine?.runtime.entries.length ?? 0}
        checkedAt={checkedAt}
      />
      <InventoryStatus
        loading={store.loading}
        hasInventory={Boolean(store.inventory)}
        error={store.error}
        onReload={() => void store.reload()}
      />
      <InventoryAlerts toggleError={toggleError} probeError={probeError} />
      {engine ? <EngineNotices engine={engine} /> : null}
      {engine && engine.support !== "none" && showConfig ? (
        <ConfigSection
          engine={engine}
          entries={filteredEntries}
          pendingId={store.pendingId}
          selectedId={selected?.id ?? null}
          workspacePath={activeWorkspace}
          searching={searching}
          noEntries={noEntries}
          {...actions.rowActions}
        />
      ) : null}
      {engine && engine.support !== "none" ? (
        <RuntimeBlock section={engine.runtime} filter={kind} query={query} />
      ) : null}
      <InventoryDialogs actions={actions} store={store} activeWorkspace={activeWorkspace} />
    </div>
  );
}

export function McpSection() {
  const { t } = useTranslation();
  const activeWorkspace = useChatStore((state) => state.active?.workspacePath ?? null);
  const filters = useInventoryFilters();
  // Desktop-only (web dispatch excludes mcp_inventory / mcp_set_enabled).
  if (isWeb) {
    return <LocalOnlyNotice message={t("mcp.desktopOnly")} />;
  }

  // Key the inventory and open dialogs by workspace. Keep the engine and
  // search choices, but never offer write or probe actions on stale rows.
  return (
    <WorkspaceInventory
      key={JSON.stringify(activeWorkspace)}
      activeWorkspace={activeWorkspace}
      filters={filters}
    />
  );
}
