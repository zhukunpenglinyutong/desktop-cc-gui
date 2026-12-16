import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ModelOption } from "@/components/application/ai-chat/cli-menu";
import type { ChannelOption } from "@/components/application/ai-chat/engine-model-panel";
import { ipc, type CliConfig, type EngineCatalog, type EngineInfo } from "@/lib/ipc";
import {
  CLI_CONFIG_CHANGED_EVENT,
  isChatModelId,
  isOfficialProvider,
  normalizeModelIds,
  providerEntries,
  providerFamilyModels,
  providerModelConnection,
  PSEUDO_DISABLED,
  PSEUDO_LOCAL,
  type EngineId,
  type ProviderEntry,
} from "@/features/settings/providers";

// Stable fallbacks: a fresh `{}` per render would re-run every effect and
// memo keyed on `catalogs`/`pending` below.
const EMPTY_CATALOGS: Record<string, EngineCatalog> = {};
const EMPTY_PENDING: Record<string, true> = {};

type CatalogContext = "local" | "remote";
// An unresolved workspace cannot share local data until a probe identifies it.
const bucketKey = (ws: string, context: CatalogContext | undefined) =>
  context === "local" ? "local" : JSON.stringify([context ?? "unresolved", ws]);
const catalogRequestKey = (bucket: string, engineId: string) => JSON.stringify([bucket, engineId]);

/** Probe identity: an engine whose availability flips (CLI installed or
 *  removed) is worth one fresh probe even in the same workspace. */
const probeKey = (engine: EngineInfo) => `${engine.id}:${engine.available ? 1 : 0}`;

/** What the composer's model picker consumes from [`useEngineModels`]. */
export interface EngineModelsState {
  catalogs: Record<string, EngineCatalog>;
  modelsByEngine: Record<string, ModelOption[]>;
  channelsByEngine: Record<string, ChannelOption[]>;
  selectedChannels: Record<string, string>;
  selectedModels: Record<string, string>;
  modelResets: Record<string, string>;
  refresh: (engineId?: string) => Promise<void>;
  pendingEngines: Record<string, true>;
}

const EMPTY_SELECTIONS: Record<string, string> = {};

type ModelConnection = ReturnType<typeof providerModelConnection>;
type ChannelProbe = ModelConnection & { models: string[] | null };

function channelId(value?: string | null): string {
  const id = value?.trim() ?? "";
  return isOfficialProvider(id) ? PSEUDO_LOCAL : id;
}

function modelOption(id: string): ModelOption {
  const slash = id.indexOf("/");
  return { id, label: id, provider: slash < 0 ? undefined : id.slice(0, slash) };
}

function catalogOptions(catalog: EngineCatalog | undefined): ModelOption[] {
  return (catalog?.models ?? []).filter((model) => isChatModelId(model.id)).map((model) => ({
    id: model.id,
    label: model.name || model.id,
    description: model.description ?? undefined,
    provider: model.provider,
  }));
}

/** DSH's host requires a provider/model selector. A bare id is equivalent
 *  to a composite only when the provider is known or the name is unique. */
function resolveCompositeId(id: string, catalogIds: string[], provider?: string): string {
  if (!id || id.includes("/")) return id;
  const matches = catalogIds.filter((candidate) => candidate.endsWith(`/${id}`));
  return matches.find((candidate) => candidate === `${provider}/${id}`)
    ?? (matches.length === 1 ? matches[0] : id);
}

function channelModelIds(
  engine: EngineId,
  entry: ProviderEntry,
  discovered: string[],
  catalogIds: string[],
): string[] {
  const mappings = providerFamilyModels(engine, entry.raw);
  const mappedDefault = Object.hasOwn(mappings, entry.model) ? mappings[entry.model] : entry.model;
  const ids = normalizeModelIds([mappedDefault, ...(entry.models ?? discovered), ...Object.values(mappings)]);
  if (engine !== "dsh") return ids;
  // Keep the channel's model set. The host catalog only supplies the spelling
  // of a selector when the channel did not already supply its provider.
  return normalizeModelIds(ids.map((id) =>
    resolveCompositeId(resolveCompositeId(id, ids, entry.id), catalogIds, entry.id),
  ));
}

function matchesConnection(probe: ModelConnection | undefined, connection: ModelConnection) {
  return probe?.baseUrl === connection.baseUrl && probe.apiKey === connection.apiKey;
}

interface ModelPolicy {
  options: ModelOption[];
  hasWhitelist: boolean;
  catalogReady: boolean;
  canResetDefault: boolean;
  pending: boolean;
  remote?: boolean;
}

function modelPolicy({
  engine, channel, entry, probe, catalog, custom, officialReady,
}: {
  engine: EngineId;
  channel: string | undefined;
  entry: ProviderEntry | undefined;
  probe: ChannelProbe | undefined;
  catalog: EngineCatalog | undefined;
  custom: string[];
  officialReady: boolean;
}): ModelPolicy {
  const catalogModels = catalogOptions(catalog);
  let options: ModelOption[] = [];
  let hasWhitelist = false;
  let canResetDefault = false;
  let pending = false;
  if (catalog?.remote) {
    options = catalogModels;
  } else if (channel === PSEUDO_LOCAL) {
    const byId = new Map(catalogModels.map((model) => [model.id, model]));
    const catalogIds = Array.from(byId.keys());
    for (const rawId of normalizeModelIds(custom)) {
      const id = engine === "dsh" ? resolveCompositeId(rawId, catalogIds) : rawId;
      if (!byId.has(id)) byId.set(id, modelOption(id));
    }
    options = Array.from(byId.values());
    // Claude lists CLI aliases. A concrete model id can be valid even if the
    // CLI does not offer it as a separate row in that catalog.
    canResetDefault = engine !== "claude" && officialReady && Boolean(catalog?.authoritative && catalogModels.length);
  } else if (entry) {
    const connection = providerModelConnection(engine, entry);
    const completedProbe = probe && matchesConnection(probe, connection) ? probe : undefined;
    const catalogIds = catalogModels.map((model) => model.id);
    options = channelModelIds(engine, entry, completedProbe?.models ?? [], catalogIds).map(modelOption);
    hasWhitelist = entry.models !== undefined;
    pending = Boolean(connection.baseUrl) && !hasWhitelist && completedProbe === undefined;
    canResetDefault = hasWhitelist;
  }
  return { options, hasWhitelist, catalogReady: catalog !== undefined, canResetDefault, pending, remote: catalog?.remote };
}

function modelSelection(engine: string, model: string, policy: ModelPolicy, channel?: string) {
  const ids = policy.options.map((option) => option.id);
  const id = engine === "dsh" ? resolveCompositeId(model, ids, channel) : model;
  // A bare whitelist entry may still resolve to the saved composite when
  // the host answers. Keep that selection during the initial probe.
  const slash = id.indexOf("/");
  const waitingForCatalog = engine === "dsh" && !policy.catalogReady && slash >= 0 &&
    ids.includes(id.slice(slash + 1));
  return { id, known: ids.includes(id) || waitingForCatalog };
}

export function useEngineModels(
  engines: EngineInfo[],
  models: Record<string, string>,
  pinModels: (updates: Record<string, string>, persist?: boolean) => Promise<void>,
  activeEngine: string | undefined,
  /** Session-resolved channel per engine; falls back to `section.current`. */
  providers: Record<string, string> = EMPTY_SELECTIONS,
  workspacePath?: string,
  displayedModels: Record<string, string> = models,
  defaultProviders: Record<string, string> = EMPTY_SELECTIONS,
): EngineModelsState {
  const { t } = useTranslation();
  const [cliConfig, setCliConfig] = useState<CliConfig | null>(null);
  // A catalog is a property of the *context*, not of every workspace: the
  // backend answers from the local CLIs unless the workspace is a remote one
  // (a WSL distro's CLIs answer differently), so all local workspaces share
  // one catalog while each remote workspace carries its own. Caching per
  // workspace instead made refresh act on the active workspace alone — every
  // other (already cached) workspace kept serving its stale list until the
  // user refreshed it there too.
  const [localCatalogs, setLocalCatalogs] = useState<Record<string, EngineCatalog>>(
    {},
  );
  const [remoteCatalogsByWs, setRemoteCatalogsByWs] = useState<
    Record<string, Record<string, EngineCatalog>>
  >({});
  // Which context a workspace's probes answered from. Until a workspace has
  // answered once it stays unresolved and gets probed (its context cannot be
  // guessed from the shared local bucket).
  const [contextByWs, setContextByWs] = useState<Record<string, "local" | "remote">>(
    {},
  );
  const contextByWsRef = useRef<Record<string, CatalogContext>>({});
  const contextOf = useCallback((ws: string) => ws === "" ? "local" : contextByWsRef.current[ws], []);
  const wsKey = workspacePath ?? "";
  // Engine-level custom models (设置 → CLI → 自定义模型): user-added ids
  // merged into the picker next to the CLI's catalog.
  const [customModels, setCustomModels] = useState<Record<string, string[]> | null>(null);
  // Engines whose catalog probe is still in flight: the picker shows whatever
  // it already knows (usually just the configured model) until it lands, so
  // the panel needs to say "still loading" instead of looking truncated.
  const [pendingByBucket, setPendingByBucket] = useState<Record<string, Record<string, true>>>({});
  const catalogRequests = useRef(new Map<string, number>());
  const catalogSequence = useRef(0);
  // Probes already dispatched, keyed by workspace — see the probe effect.
  const probedByWs = useRef<Record<string, Set<string>>>({});
  const [channelModels, setChannelModels] = useState<Record<string, ChannelProbe>>({});
  // The request object belongs to one config snapshot. A reply from a
  // superseded endpoint or refresh cannot refill that snapshot's cache slot.
  const channelRequests = useRef(new Map<string, Promise<void>>());
  const configRead = useRef(0);
  const settingsRead = useRef(0);
  const refreshRead = useRef(0);
  const currentConfig = useRef<CliConfig | null>(null);

  const readConfig = useCallback(async () => {
    const request = ++configRead.current;
    // Invalidate immediately: an old channel reply must not land while the
    // next config read is still in flight.
    channelRequests.current.clear();
    currentConfig.current = null;
    const config = await ipc.getCliConfig().catch(() => null);
    if (!config || request !== configRead.current) return null;
    currentConfig.current = config;
    setCliConfig(config);
    return config;
  }, []);

  useEffect(() => {
    const reload = () => {
      void readConfig();
      const request = ++settingsRead.current;
      void ipc.getAppSettings()
        .then((settings) => {
          if (request === settingsRead.current) setCustomModels(settings.customModels ?? {});
        })
        .catch(() => {});
    };
    reload();
    window.addEventListener(CLI_CONFIG_CHANGED_EVENT, reload);
    return () => {
      configRead.current++;
      settingsRead.current++;
      refreshRead.current++;
      currentConfig.current = null;
      channelRequests.current.clear();
      catalogRequests.current.clear();
      // StrictMode replays setup after cleanup; its new probes must own fresh
      // tokens rather than inheriting the invalidated mount's probe records.
      probedByWs.current = {};
      window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, reload);
    };
  }, [readConfig]);

  // Catalog for the active workspace. Until the workspace's context is known
  // the shared local catalog proves nothing about it (it may be a remote one),
  // so the picker starts empty there and fills as the workspace's probes land.
  const context = wsKey === "" ? "local" : contextByWs[wsKey];
  const catalogs =
    context === "remote"
      ? (remoteCatalogsByWs[wsKey] ?? EMPTY_CATALOGS)
      : context === "local"
        ? localCatalogs
        : EMPTY_CATALOGS;
  const pending = pendingByBucket[bucketKey(wsKey, context)] ?? EMPTY_PENDING;
  // File one probe answer. A `remote` flag means the answer came from a distro
  // CLI: that workspace is a remote context and keeps its own bucket — which is
  // exactly what stops a distro list from leaking into the shared local one.
  // Everything else is local data for the one catalog every local workspace
  // shares, flag cleared (an engine-derived catalog is blank for a remote
  // workspace by contract, so its flag is local information).
  const applyCatalog = useCallback(
    (engineId: string, ws: string, list: EngineCatalog) => {
      if (list.remote === true && ws !== "") {
        setRemoteCatalogsByWs((prev) => ({
          ...prev,
          [ws]: { ...(prev[ws] ?? {}), [engineId]: list },
        }));
        return;
      }
      setLocalCatalogs((prev) => ({
        ...prev,
        [engineId]: list.remote ? { ...list, remote: false } : list,
      }));
    },
    [],
  );
  // Live pending flags use the same context buckets as catalog requests: the picker shows what it already
  // knows (usually just the configured model) until a probe lands, so the panel
  // says "still loading" instead of looking truncated. Both directions go
  // through here so a probe's start and settle can never disagree (a set flag
  // replaced rather than merged would outlive its probe).
  const markPending = useCallback(
    (key: string, engineId: string, running: boolean) =>
      setPendingByBucket((prev) => {
        const bucket = prev[key] ?? {};
        if (running === (engineId in bucket)) return prev;
        const next = { ...bucket };
        if (running) next[engineId] = true;
        else delete next[engineId];
        return { ...prev, [key]: next };
      }),
    [],
  );
  // Model catalogs for every engine (pi/omp probe their CLI; others return
  // empty and fall back to provider-config models below). The CLI menu's
  // per-engine model flyouts all read from this map.
  const probeCatalog = useCallback(
    (engineId: string, ws: string, forceRefresh?: boolean) => {
      const initialBucket = bucketKey(ws, contextOf(ws));
      const key = catalogRequestKey(initialBucket, engineId);
      const request = ++catalogSequence.current;
      catalogRequests.current.set(key, request);
      markPending(initialBucket, engineId, true);
      let resolvedBucket = initialBucket;
      const catalogRequest = forceRefresh
        ? ipc.listEngineModels(engineId, ws || undefined, true)
        : ipc.listEngineModels(engineId, ws || undefined);
      return catalogRequest
        .then((list) => {
          if (catalogRequests.current.get(key) !== request) return;
          const resolvedContext = list.remote === true && ws !== "" ? "remote" : "local";
          if (ws !== "") {
            contextByWsRef.current[ws] = resolvedContext;
            setContextByWs((prev) => prev[ws] === resolvedContext ? prev : { ...prev, [ws]: resolvedContext });
          }
          resolvedBucket = bucketKey(ws, resolvedContext);
          const resolvedKey = catalogRequestKey(resolvedBucket, engineId);
          // First answers identify the workspace. They may join a local
          // bucket that a newer request from another workspace already owns.
          if ((catalogRequests.current.get(resolvedKey) ?? 0) > request) return;
          catalogRequests.current.set(resolvedKey, request);
          applyCatalog(engineId, ws, list);
        })
        .catch(() => {})
        .finally(() => {
          for (const bucket of new Set([initialBucket, resolvedBucket])) {
            if (catalogRequests.current.get(catalogRequestKey(bucket, engineId)) === request) {
              markPending(bucket, engineId, false);
            }
          }
          // Keep the token after settling so older replies remain stale even
          // after the latest request has completed (or failed).
        });
    },
    [contextOf, applyCatalog, markPending],
  );
  useEffect(() => {
    // One probe per engine (per workspace, per availability state). A probe
    // that resolves without a catalog — a down DSH host, for instance —
    // must not be re-dispatched by a re-render: with `pending` in the deps
    // the flag leaving the map re-ran this effect and refired the probe, so
    // a dead host got one `session/modelCatalog` call per render (~200/s).
    // Retrying is explicit (`refresh`) or follows an availability flip.
    //
    // 停用 (设置 → CLI 管理) means the engine must not be launched at all:
    // every consumer of these catalogs (the picker, the plugin agent catalog)
    // already hides disabled engines, and the probe itself runs the CLI
    // (`opencode models`, `mcode acp`), so probing one would spawn a process
    // the user turned off. Re-enabling flips `enabled` and the effect picks
    // the engine up — it was never added to `probed`.
    const probed = (probedByWs.current[wsKey] ??= new Set<string>());
    engines
      .filter(
        (engine) =>
          engine.enabled &&
          !(engine.id in catalogs) &&
          !probed.has(probeKey(engine)),
      )
      .forEach((engine) => {
        probed.add(probeKey(engine));
        void probeCatalog(engine.id, wsKey);
      });
  }, [engines, catalogs, wsKey, probeCatalog]);

  const probeChannel = useCallback(async (config: CliConfig, engineId: EngineId) => {
    if (config !== currentConfig.current) return;
    if (context !== "local" || !engines.some((engine) => engine.id === engineId && engine.enabled)) return;
    const section = config[engineId];
    const id = channelId(providers[engineId] || defaultProviders[engineId] || section?.current);
    if (id === PSEUDO_LOCAL || id === PSEUDO_DISABLED) return;
    const entry = providerEntries(engineId, section).find((provider) => provider.id === id);
    if (!entry || entry.models !== undefined) return;
    const connection = providerModelConnection(engineId, entry);
    if (!connection.baseUrl) return;
    const key = `${engineId}:${id}`;
    const existing = channelRequests.current.get(key);
    if (existing) return existing;

    const request = ipc.fetchProviderModels(connection.baseUrl, connection.apiKey)
      .then((result) => normalizeModelIds(result.models))
      // A failed request is a settled probe with an unknown model list.
      .catch(() => null)
      .then((models) => {
        if (channelRequests.current.get(key) === request) {
          setChannelModels((prev) => {
            const last = prev[key];
            if (models === null && matchesConnection(last, connection)) return prev;
            return { ...prev, [key]: { ...connection, models } };
          });
        }
      });
    channelRequests.current.set(key, request);
    return request;
  }, [engines, context, providers, defaultProviders]);

  const { policies, defaultPolicies, channelsByEngine, selectedChannels } = useMemo(() => {
    const policies: Record<string, ModelPolicy> = {};
    const defaultPolicies: Record<string, ModelPolicy> = {};
    const channelsByEngine: Record<string, ChannelOption[]> = {};
    const selectedChannels: Record<string, string> = {};
    const official = { id: PSEUDO_LOCAL, label: t("settings.cliOfficial") };
    for (const engine of engines) {
      const engineId = engine.id as EngineId;
      const section = context === "local" ? cliConfig?.[engineId] : undefined;
      const entries = providerEntries(engineId, section);
      const catalog = catalogs[engineId];
      const defaultChannel = context === "local" && cliConfig
        ? channelId(defaultProviders[engineId] || section?.current)
        : undefined;
      const selectedChannel = context === "remote"
        ? providers[engineId] ? channelId(providers[engineId]) : PSEUDO_LOCAL
        : defaultChannel && providers[engineId]
          ? channelId(providers[engineId])
          : defaultChannel;
      const policyFor = (channel: string | undefined) => modelPolicy({
        engine: engineId,
        channel,
        entry: entries.find((entry) => entry.id === channel),
        probe: channelModels[`${engineId}:${channel}`],
        catalog,
        custom: customModels?.[engineId] ?? [],
        officialReady: cliConfig !== null && customModels !== null,
      });
      const policy = policyFor(selectedChannel);
      policies[engineId] = policy;
      defaultPolicies[engineId] = selectedChannel === defaultChannel ? policy : policyFor(defaultChannel);
      if (selectedChannel) selectedChannels[engineId] = selectedChannel;
      // Keep official selectable when the tab still points at the last
      // deleted channel. The selected id remains the old binding until a pick.
      const hasCustomBinding = selectedChannel && !isOfficialProvider(selectedChannel) &&
        selectedChannel !== PSEUDO_DISABLED;
      channelsByEngine[engineId] = context === "local" && (entries.length || hasCustomBinding)
        ? [official, ...entries.map((entry) => ({ id: entry.id, label: entry.name }))]
        : context === "remote" && hasCustomBinding
          ? [official, { id: selectedChannel, label: selectedChannel }]
          : [];
    }
    return { policies, defaultPolicies, channelsByEngine, selectedChannels };
  }, [engines, cliConfig, context, catalogs, customModels, providers, defaultProviders, channelModels, t]);

  const { modelsByEngine, selectedModels, modelResets, defaultPins } = useMemo(() => {
    const modelsByEngine: Record<string, ModelOption[]> = {};
    const selectedModels: Record<string, string> = {};
    const modelResets: Record<string, string> = {};
    const defaultPins: Record<string, string> = {};
    for (const engine of engines) {
      const engineId = engine.id;
      const policy = policies[engineId];
      const stored = displayedModels[engineId]?.trim() ?? "";
      const channel = selectedChannels[engineId];
      const { id, known } = modelSelection(engineId, stored, policy, channel);
      const invalid = Boolean(stored) && policy.hasWhitelist && !known;
      // An empty remote catalog means the workspace CLI is temporarily
      // unavailable. It cannot invalidate a previously saved remote choice.
      const keepStored = isChatModelId(id) && !invalid &&
        (!policy.remote || known || policy.options.length === 0);
      const selected = keepStored ? id : policy.options[0]?.id ?? "";
      selectedModels[engineId] = selected;
      modelsByEngine[engineId] = policy.options;
      if (engine.enabled && invalid) modelResets[engineId] = selected;

      // The active tab can be on a different channel from new conversations.
      const defaults = defaultPolicies[engineId];
      const saved = models[engineId]?.trim() ?? "";
      const fallback = defaults.options[0]?.id;
      const savedIsKnown = modelSelection(engineId, saved, defaults).known;
      const invalidDefault = Boolean(saved) && !savedIsKnown && defaults.canResetDefault;
      if (engine.enabled && context === "local" && cliConfig && fallback &&
          (!saved || !isChatModelId(saved) || invalidDefault)) {
        defaultPins[engineId] = fallback;
      }
    }
    return { modelsByEngine, selectedModels, modelResets, defaultPins };
  }, [engines, policies, defaultPolicies, selectedChannels, displayedModels, models, cliConfig, context]);

  useEffect(() => {
    if (Object.keys(defaultPins).length > 0) void pinModels(defaultPins);
  }, [defaultPins, pinModels]);

  const pendingEngines = useMemo(() => {
    const result: Record<string, true> = {};
    for (const { id, enabled } of engines) {
      if (!enabled) continue;
      const loading = !selectedChannels[id] || selectedChannels[id] === PSEUDO_LOCAL
        ? pending[id]
        : id === activeEngine && pending[id];
      if (loading) result[id] = true;
    }
    return result;
  }, [engines, pending, policies, selectedChannels, activeEngine]);

  // Manual refresh from the flyout: re-read provider configs and re-probe the
  // catalogs. The probe effect skips engines already probed, so settings edits
  // otherwise only land after an app restart. Scope = the active workspace's
  // context plus every remote context already cached: all local workspaces
  // share one catalog, so refreshing any of them covers the rest, while each
  // remote (distro) workspace keeps its own and would otherwise stay stale.
  const refresh = useCallback(async (engineId = activeEngine) => {
    const request = ++refreshRead.current;
    const freshCliConfig = await readConfig();
    // An older config read must not resume and dispatch new probes after a
    // later refresh (or unmount) has superseded the entire operation.
    if (request !== refreshRead.current) return;
    // Local context first — probed with the active workspace when that one is
    // local, so the spinner lands in the bucket the picker reads — then every
    // cached remote context, each of which owns its own catalog.
    const targets = [
      context === "remote" ? "" : wsKey,
      ...Object.keys(contextByWs).filter((ws) => contextByWs[ws] === "remote"),
    ];
    // Collect every probe before awaiting: the requests must all be in flight
    // at once. (An await inside the building loops would serialize them.)
    const probes: Promise<unknown>[] = [];
    for (const ws of targets) {
      // 停用 engines stay out of the refresh too — same reason as the probe
      // effect: the request spawns the CLI, and disabled engines are hidden
      // from everything the flyout shows.
      for (const engine of engines.filter((e) => e.enabled)) {
        probes.push(probeCatalog(engine.id, ws, true));
      }
    }
    if (freshCliConfig && engineId) probes.push(probeChannel(freshCliConfig, engineId as EngineId));
    await Promise.all(probes);
  }, [engines, wsKey, context, contextByWs, probeCatalog, probeChannel, readConfig, activeEngine]);

  return {
    catalogs,
    modelsByEngine,
    channelsByEngine,
    selectedChannels,
    selectedModels,
    modelResets,
    refresh,
    pendingEngines,
  };
}
