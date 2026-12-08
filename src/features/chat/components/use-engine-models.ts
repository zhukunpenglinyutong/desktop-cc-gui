import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ModelOption } from "@/components/application/ai-chat/cli-menu";
import type { ChannelOption } from "@/components/application/ai-chat/engine-model-panel";
import { ipc, type CliConfig, type EngineCatalog, type EngineInfo } from "@/lib/ipc";
import {
  CLI_CONFIG_CHANGED_EVENT,
  ENGINE_IDS,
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
  refresh: () => Promise<void>;
  pendingEngines: Record<string, true>;
}

const EMPTY_SELECTIONS: Record<string, string> = {};

type ModelConnection = ReturnType<typeof providerModelConnection>;
type ChannelProbe = ModelConnection & { models: string[] | null };

function channelId(config: CliConfig, engine: EngineId, value?: string | null): string {
  const id = value?.trim() ?? "";
  if (isOfficialProvider(id)) return PSEUDO_LOCAL;
  const providers = config[engine]?.providers ?? {};
  if (Object.hasOwn(providers, id) || id === PSEUDO_DISABLED) return id;
  if (ENGINE_IDS.some((other) => other !== engine && Object.hasOwn(config[other]?.providers ?? {}, id))) {
    return id;
  }
  const matches = Object.keys(providers).filter((key) => key.endsWith(`_${id}`) || id.endsWith(`_${key}`));
  return matches.length === 1 ? matches[0] : id;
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
  const wsKey = workspacePath ?? "";
  // Engine-level custom models (设置 → CLI → 自定义模型): user-added ids
  // merged into the picker next to the CLI's catalog.
  const [customModels, setCustomModels] = useState<Record<string, string[]> | null>(null);
  // Engines whose catalog probe is still in flight: the picker shows whatever
  // it already knows (usually just the configured model) until it lands, so
  // the panel needs to say "still loading" instead of looking truncated.
  const [pendingByWs, setPendingByWs] = useState<Record<string, Record<string, true>>>({});
  // Probes already dispatched, keyed by workspace — see the probe effect.
  const probedByWs = useRef<Record<string, Set<string>>>({});
  const [channelModels, setChannelModels] = useState<Record<string, ChannelProbe>>({});
  // The request object belongs to one config snapshot. A reply from a
  // superseded endpoint or refresh cannot refill that snapshot's cache slot.
  const channelRequests = useRef(new Map<string, Promise<void>>());
  const configRead = useRef(0);
  const settingsRead = useRef(0);

  const readConfig = useCallback(async () => {
    const request = ++configRead.current;
    const config = await ipc.getCliConfig().catch(() => null);
    if (!config || request !== configRead.current) return null;
    channelRequests.current.clear();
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
      channelRequests.current.clear();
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
  const pending = pendingByWs[wsKey] ?? EMPTY_PENDING;
  // File one probe answer. A `remote` flag means the answer came from a distro
  // CLI: that workspace is a remote context and keeps its own bucket — which is
  // exactly what stops a distro list from leaking into the shared local one.
  // Everything else is local data for the one catalog every local workspace
  // shares, flag cleared (an engine-derived catalog is blank for a remote
  // workspace by contract, so its flag is local information).
  const applyCatalog = useCallback(
    (engineId: string, ws: string, list: EngineCatalog) => {
      if (list.remote === true && ws !== "") {
        setContextByWs((prev) => (prev[ws] === "remote" ? prev : { ...prev, [ws]: "remote" }));
        setRemoteCatalogsByWs((prev) => ({
          ...prev,
          [ws]: { ...(prev[ws] ?? {}), [engineId]: list },
        }));
        return;
      }
      if (ws !== "") {
        setContextByWs((prev) => (prev[ws] === "local" ? prev : { ...prev, [ws]: "local" }));
      }
      setLocalCatalogs((prev) => ({
        ...prev,
        [engineId]: list.remote ? { ...list, remote: false } : list,
      }));
    },
    [],
  );
  // Live pending flags, keyed by workspace: the picker shows what it already
  // knows (usually just the configured model) until a probe lands, so the panel
  // says "still loading" instead of looking truncated. Both directions go
  // through here so a probe's start and settle can never disagree (a set flag
  // replaced rather than merged would outlive its probe).
  const markPending = useCallback(
    (ws: string, engineId: string, running: boolean) =>
      setPendingByWs((prev) => {
        const bucket = prev[ws] ?? {};
        if (running === (engineId in bucket)) return prev;
        const next = { ...bucket };
        if (running) next[engineId] = true;
        else delete next[engineId];
        return { ...prev, [ws]: next };
      }),
    [],
  );
  // Model catalogs for every engine (pi/omp probe their CLI; others return
  // empty and fall back to provider-config models below). The CLI menu's
  // per-engine model flyouts all read from this map.
  const probeCatalog = useCallback(
    (engineId: string) => {
      markPending(wsKey, engineId, true);
      return ipc
        .listEngineModels(engineId, workspacePath)
        .then((list) => applyCatalog(engineId, wsKey, list))
        .catch(() => {})
        .finally(() => markPending(wsKey, engineId, false));
    },
    [wsKey, workspacePath, applyCatalog, markPending],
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
        probeCatalog(engine.id);
      });
  }, [engines, catalogs, wsKey, probeCatalog]);

  const probeChannels = useCallback((config: CliConfig) => {
    const probes: Promise<void>[] = [];
    if (context !== "local") return Promise.resolve([]);
    for (const engine of engines) {
      if (!engine.enabled) continue;
      const engineId = engine.id as EngineId;
      const section = config[engineId];
      const id = channelId(config, engineId, providers[engineId] || defaultProviders[engineId] || section?.current);
      if (id === PSEUDO_LOCAL || id === PSEUDO_DISABLED) continue;
      const entry = providerEntries(engineId, section).find((provider) => provider.id === id);
      if (!entry || entry.models !== undefined) continue;
      const connection = providerModelConnection(engineId, entry);
      if (!connection.baseUrl) continue;
      const key = `${engineId}:${id}`;
      const existing = channelRequests.current.get(key);
      if (existing) {
        probes.push(existing);
        continue;
      }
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
      probes.push(request);
    }
    return Promise.all(probes);
  }, [engines, context, providers, defaultProviders]);

  useEffect(() => {
    if (cliConfig) void probeChannels(cliConfig);
  }, [cliConfig, probeChannels]);

  const { policies, defaultPolicies, channelsByEngine, selectedChannels } = useMemo(() => {
    const policies: Record<string, ModelPolicy> = {};
    const defaultPolicies: Record<string, ModelPolicy> = {};
    const channelsByEngine: Record<string, ChannelOption[]> = {};
    const selectedChannels: Record<string, string> = {};
    const official = { id: PSEUDO_LOCAL, label: t("settings.cliOfficial") };
    for (const engine of engines) {
      const engineId = engine.id as EngineId;
      const section = cliConfig?.[engineId];
      const entries = providerEntries(engineId, section);
      const catalog = catalogs[engineId];
      const defaultChannel = cliConfig
        ? channelId(cliConfig, engineId, defaultProviders[engineId] || section?.current)
        : undefined;
      const selectedChannel = catalog?.remote
        ? PSEUDO_LOCAL
        : providers[engineId] && cliConfig
          ? channelId(cliConfig, engineId, providers[engineId])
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
      channelsByEngine[engineId] = !catalog?.remote && (entries.length || hasCustomBinding)
        ? [official, ...entries.map((entry) => ({ id: entry.id, label: entry.name }))]
        : [];
    }
    return { policies, defaultPolicies, channelsByEngine, selectedChannels };
  }, [engines, cliConfig, catalogs, customModels, providers, defaultProviders, channelModels, t]);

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
      const keepStored = isChatModelId(id) && !invalid && (!policy.remote || known);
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
      if (engine.enabled && cliConfig && !defaults.remote && fallback &&
          (!saved || !isChatModelId(saved) || invalidDefault)) {
        defaultPins[engineId] = fallback;
      }
    }
    return { modelsByEngine, selectedModels, modelResets, defaultPins };
  }, [engines, policies, defaultPolicies, selectedChannels, displayedModels, models, cliConfig]);

  useEffect(() => {
    if (Object.keys(defaultPins).length > 0) void pinModels(defaultPins);
  }, [defaultPins, pinModels]);

  const pendingEngines = useMemo(() => {
    const result: Record<string, true> = {};
    for (const { id, enabled } of engines) {
      if (!enabled) continue;
      if (selectedChannels[id] === PSEUDO_LOCAL ? pending[id] : policies[id].pending) result[id] = true;
    }
    return result;
  }, [engines, pending, policies, selectedChannels]);

  // Manual refresh from the flyout: re-read provider configs and re-probe the
  // catalogs. The probe effect skips engines already probed, so settings edits
  // otherwise only land after an app restart. Scope = the active workspace's
  // context plus every remote context already cached: all local workspaces
  // share one catalog, so refreshing any of them covers the rest, while each
  // remote (distro) workspace keeps its own and would otherwise stay stale.
  const refresh = useCallback(async () => {
    const freshCliConfig = await readConfig();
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
        markPending(ws, engine.id, true);
        probes.push(
          ipc
            .listEngineModels(engine.id, ws || undefined, true)
            .then((list) => applyCatalog(engine.id, ws, list))
            .catch(() => {
              // A failed probe keeps the stale catalog rather than blanking the
              // flyout.
            })
            .finally(() => markPending(ws, engine.id, false)),
        );
      }
    }
    if (freshCliConfig) probes.push(probeChannels(freshCliConfig));
    await Promise.all(probes);
  }, [engines, wsKey, context, applyCatalog, markPending, contextByWs, probeChannels, readConfig]);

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
