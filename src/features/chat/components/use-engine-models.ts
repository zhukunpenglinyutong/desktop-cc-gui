import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import type { ModelOption } from "@/components/application/ai-chat/cli-menu";
import type { ChannelOption } from "@/components/application/ai-chat/engine-model-panel";
import { ipc, type CliConfig, type EngineCatalog, type EngineInfo } from "@/lib/ipc";
import {
  CLI_CONFIG_CHANGED_EVENT,
  DSH_HOST_CHANGED_EVENT,
  isChatModelId,
  isOfficialProvider,
  isPseudoProvider,
  normalizeModelIds,
  providerEntries,
  providerFamilyModels,
  providerModel,
  providerModelConnection,
  PSEUDO_DISABLED,
  PSEUDO_LOCAL,
  type DshHostChange,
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
type ChannelProbe = ModelConnection & { models: string[] };
type ModelRefresh = { workspace: string; engine?: string; provider?: string };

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

/** Providers and model names can both contain slashes. A channel id is
 * unrelated to the provider in the host's catalog. */
function dshMatches(catalog: readonly ModelOption[], pick: string) {
  if (!pick) return [];
  return catalog.filter(({ id, provider }) =>
    id === pick || (provider && id === `${provider}/${pick}`));
}

function resolveCompositeId(id: string, catalog: readonly ModelOption[]) {
  const matches = dshMatches(catalog, id);
  if (matches.length !== 1) return { id, matches, ambiguous: matches.length > 1 };
  const selector = matches[0].id;
  // An unambiguous name can expand to another provider's model name.
  // Keep the original spelling if the host could not route the expanded one.
  const ambiguous = selector !== id && dshMatches(catalog, selector).length !== 1;
  return { id: ambiguous ? id : selector, matches, ambiguous };
}

function channelModelIds(
  engine: EngineId,
  entry: ProviderEntry,
  discovered: string[],
  catalog: ModelOption[] | undefined,
): string[] {
  const mappings = providerFamilyModels(engine, entry.raw);
  const mappedDefault = Object.hasOwn(mappings, entry.model) ? mappings[entry.model] : entry.model;
  const ids = normalizeModelIds([mappedDefault, ...(entry.models ?? discovered), ...Object.values(mappings)]);
  if (!catalog) return ids;
  // Let the user disambiguate a configured name without implicitly choosing
  // whichever provider happens to be listed first.
  return normalizeModelIds(ids.flatMap((id) => {
    const resolved = resolveCompositeId(id, catalog);
    return resolved.matches.length > 1 ? [id, ...resolved.matches.map((item) => item.id)] : [resolved.id];
  }));
}

function matchesConnection(probe: ModelConnection | undefined, connection: ModelConnection) {
  return probe?.baseUrl === connection.baseUrl && probe.apiKey === connection.apiKey;
}

interface ModelPolicy {
  options: ModelOption[];
  hasWhitelist: boolean;
  dshCatalog?: ModelOption[];
  canResetDefault: boolean;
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
  const complete = Boolean(catalog?.authoritative && catalogModels.length);
  const dshCatalog = engine === "dsh" && complete && channel ? catalogModels : undefined;
  if (catalog?.remote) {
    options = catalogModels;
    hasWhitelist = complete;
  } else if (entry) {
    // A channel's own model set wins over the host catalog; the catalog only
    // supplies the composite spelling of bare ids.
    const connection = providerModelConnection(engine, entry);
    const completedProbe = probe && matchesConnection(probe, connection) ? probe : undefined;
    options = channelModelIds(engine, entry, completedProbe?.models ?? [], dshCatalog).map(modelOption);
    hasWhitelist = entry.models !== undefined && (engine !== "dsh" || complete);
    canResetDefault = hasWhitelist;
  } else if (dshCatalog && channel === PSEUDO_LOCAL) {
    // DSH's full catalog is authoritative: only listed models are selectable
    // instead of appending stale historical choices.
    options = catalogModels;
    hasWhitelist = true;
    canResetDefault = true;
  } else if (channel === PSEUDO_LOCAL) {
    const byId = new Map(catalogModels.map((model) => [model.id, model]));
    for (const id of normalizeModelIds(custom)) {
      if (!byId.has(id)) byId.set(id, modelOption(id));
    }
    options = Array.from(byId.values());
    // Claude lists CLI aliases. A concrete model id can be valid even if the
    // CLI does not offer it as a separate row in that catalog.
    canResetDefault = engine !== "claude" && officialReady && Boolean(catalog?.authoritative && catalogModels.length);
  }
  return { options, hasWhitelist, dshCatalog, canResetDefault };
}

function modelSelection(model: string, policy: ModelPolicy) {
  const { id, ambiguous } = policy.dshCatalog
    ? resolveCompositeId(model, policy.dshCatalog)
    : { id: model, ambiguous: false };
  const listed = policy.options.some((option) => option.id === id);
  return { id, known: listed || ambiguous, listed };
}

/** Raw record of a channel. `channelId` empty → engine `section.current`. */
function channelRaw(
  engineId: string,
  cliConfig: CliConfig | null,
  channelId?: string,
): unknown {
  const section = cliConfig?.[engineId as EngineId];
  const id = (channelId || section?.current || "").trim();
  if (!id || isPseudoProvider(id)) return undefined;
  return section?.providers?.[id];
}

function configuredModel(
  engineId: string,
  cliConfig: CliConfig | null,
  channelId?: string,
): string {
  const raw = channelRaw(engineId, cliConfig, channelId);
  return raw ? providerModel(engineId as EngineId, raw).trim() : "";
}

// 分屏各自挂载 hook，但只有一个本地宿主和一份 defaultModels。
// 未确定的工作区仍须独立探测，确认本地后才共享请求。
const listeners = new Set<() => void>();
type LocalDshResult = { token: number; catalog: EngineCatalog };
let localDsh: LocalDshResult | undefined;
let sequence = 0;
let newestLocal = 0;
let candidate: LocalDshResult | undefined;
let hostEvent: Event | undefined;
let hostOrigin: string | undefined;
let lastPin: { stored?: string; next: string } | undefined;
const requests = new Map<string, { token: number; force: boolean; promise: Promise<EngineCatalog> }>();

function invalidateDsh(keepCatalog = false) {
  newestLocal = ++sequence;
  candidate = undefined;
  requests.clear();
  if (keepCatalog) return;
  localDsh = undefined;
  hostOrigin = undefined;
  lastPin = undefined;
  listeners.forEach((notify) => notify());
}

function subscribeDsh(notify: () => void) {
  listeners.add(notify);
  return () => {
    listeners.delete(notify);
    if (!listeners.size) invalidateDsh();
  };
}

function requestDsh(key: string, ws: string, force: boolean, manualConfig?: Promise<unknown>) {
  const existing = requests.get(key);
  if (existing && (existing.force || !force)) return existing;
  const token = ++sequence;
  // 已确认本地的刷新从发起时就取代旧请求。未知工作区只取代自己的旧请求，
  // 它可能来自 WSL，不能因此丢掉其他分屏的本地结果。
  if (!key) {
    newestLocal = token;
    candidate = undefined;
  }
  // 刷新发起方关闭分屏后，仍向其余分屏发布本地结果。
  // 刷新立即取代旧请求，但本次渠道配置读完前不能用新目录修正选择。
  const promise = Promise.all([ipc.listEngineModels("dsh", ws || undefined, force), manualConfig])
    .then(([list]) => {
      if (requests.get(key)?.token === token && token >= newestLocal && (!list.remote || !ws)) {
        newestLocal = token;
        candidate = { token, catalog: list.remote ? { ...list, remote: false } : list };
      }
      return list;
    })
    .finally(() => {
      if (requests.get(key)?.token !== token) return;
      requests.delete(key);
      // 等待较新的工作区确认归属。若它是远程，保留本地结果供其余分屏使用。
      if (!candidate) return;
      for (const pending of requests.values()) {
        if (pending.token > candidate.token) return;
      }
      localDsh = candidate;
      candidate = undefined;
      lastPin = undefined;
      listeners.forEach((notify) => notify());
    });
  const request = { token, force, promise };
  requests.set(key, request);
  return request;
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
  // A manual refresh owns both the config read and any relay probe it starts.
  // Invalidate the whole operation even if the endpoint has not been read yet.
  const manualRefresh = useRef<ModelRefresh | null>(null);
  const [pendingChannel, setPendingChannel] = useState<string | null>(null);
  const configRead = useRef(0);
  const settingsRead = useRef(0);

  const readConfig = useCallback(async (refresh: ModelRefresh | null = null) => {
    const request = ++configRead.current;
    manualRefresh.current = refresh;
    setPendingChannel(null);
    const config = await ipc.getCliConfig().catch((error) => {
      if (refresh && manualRefresh.current === refresh) throw error;
      return null;
    });
    if (!config || request !== configRead.current) return null;
    setCliConfig(config);
    return config;
  }, []);

  useLayoutEffect(() => {
    const current = manualRefresh.current;
    if (!current) return;
    const { engine } = current;
    if (current.workspace !== wsKey || (engine && (
      !engines.some((entry) => entry.id === engine && entry.enabled) ||
      current.provider !== (providers[engine] || defaultProviders[engine])
    ))) {
      manualRefresh.current = null;
      setPendingChannel(null);
    }
  }, [wsKey, engines, providers, defaultProviders]);

  // The settings CLI page mutates provider config and custom models outside
  // this tree; refetch so the picker tracks both immediately.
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
      manualRefresh.current = null;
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
  const sharedDsh = useSyncExternalStore(subscribeDsh, () => localDsh);
  const local = useMemo(() => sharedDsh ? { ...localCatalogs, dsh: sharedDsh.catalog } : localCatalogs,
    [localCatalogs, sharedDsh]);
  const catalogs =
    context === "remote"
      ? (remoteCatalogsByWs[wsKey] ?? EMPTY_CATALOGS)
      : context === "local"
        ? local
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
        contextByWsRef.current[ws] = "remote";
        setContextByWs((prev) => (prev[ws] === "remote" ? prev : { ...prev, [ws]: "remote" }));
        setRemoteCatalogsByWs((prev) => ({
          ...prev,
          [ws]: { ...(prev[ws] ?? {}), [engineId]: list },
        }));
        return;
      }
      if (ws !== "") {
        contextByWsRef.current[ws] = "local";
        setContextByWs((prev) => (prev[ws] === "local" ? prev : { ...prev, [ws]: "local" }));
      }
      if (engineId === "dsh") return;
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
  const dshRequests = useRef(new Map<string, number>());
  useEffect(() => () => {
    for (const ws of dshRequests.current.keys()) {
      probedByWs.current[ws]?.delete("dsh:0");
      probedByWs.current[ws]?.delete("dsh:1");
    }
    dshRequests.current.clear();
  }, []);
  const forgetCatalog = useCallback((id: string) => {
    // A cached entry suppresses discovery on re-enable and can immediately
    // overwrite a newer selection. Forget it in every workspace bucket.
    const withoutEngine = (bucket: Record<string, EngineCatalog>) => {
      if (!(id in bucket)) return bucket;
      const next = { ...bucket };
      delete next[id];
      return next;
    };
    setLocalCatalogs(withoutEngine);
    setRemoteCatalogsByWs(prev => Object.fromEntries(
      Object.entries(prev).map(([ws, bucket]) => [ws, withoutEngine(bucket)]),
    ));
  }, []);
  const enabled = useRef(new Set<string>());
  useEffect(() => {
    const next = new Set(engines.filter(e => e.enabled).map(e => e.id));
    for (const id of enabled.current) {
      if (next.has(id)) continue;
      forgetCatalog(id);
      for (const keys of Object.values(probedByWs.current)) {
        keys.delete(id + ":0");
        keys.delete(id + ":1");
      }
      if (id === "dsh") {
        invalidateDsh();
        dshRequests.current.clear();
      }
      for (const key of catalogRequests.current.keys()) {
        const [bucket, engineId] = JSON.parse(key);
        if (engineId !== id) continue;
        catalogRequests.current.delete(key);
        markPending(bucket, id, false);
      }
    }
    enabled.current = next;
  }, [engines, markPending, forgetCatalog]);
  const probeCatalog = useCallback(
    (engineId: string, ws = wsKey, force = false, manualConfig?: Promise<unknown>, reportError = false) => {
      if (!enabled.current.has(engineId)) return Promise.resolve();
      const initialContext = contextOf(ws);
      const initialBucket = bucketKey(ws, initialContext);
      const key = catalogRequestKey(initialBucket, engineId);
      const request = ++catalogSequence.current;
      catalogRequests.current.set(key, request);
      markPending(initialBucket, engineId, true);
      let resolvedBucket = initialBucket;

      const shared = engineId === "dsh"
        ? requestDsh(initialContext === "local" ? "" : ws, ws, force, manualConfig)
        : undefined;
      const token = shared?.token ?? 0;
      if (token) dshRequests.current.set(ws, token);
      const current = () => !token || dshRequests.current.get(ws) === token;

      const catalogRequest = shared?.promise ?? ipc.listEngineModels(engineId, ws || undefined, force);

      return catalogRequest
        .then((list) => {
          if (!current()) return;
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
        .catch((error) => {
          if (reportError && current() && catalogRequests.current.get(key) === request) throw error;
        })
        .finally(() => {
          if (token && current()) dshRequests.current.delete(ws);
          for (const bucket of new Set([initialBucket, resolvedBucket])) {
            if (catalogRequests.current.get(catalogRequestKey(bucket, engineId)) === request) {
              markPending(bucket, engineId, false);
            }
          }
          // Keep the token after settling so older replies remain stale even
          // after the latest request has completed (or failed).
        });
    },
    [wsKey, contextOf, applyCatalog, markPending],
  );
  useEffect(() => {
    const onHostChange = (event: Event) => {
      const { detail } = event as CustomEvent<DshHostChange>;
      const status = typeof detail === "boolean" ? null : detail;
      for (const ws of dshRequests.current.keys()) {
        markPending(bucketKey(ws, contextOf(ws)), "dsh", false);
      }
      dshRequests.current.clear();
      if (hostEvent !== event) {
        hostEvent = event;
        const sameHost = status?.recheck && (!hostOrigin || hostOrigin === status.origin);
        invalidateDsh(sameHost);
        hostOrigin = status?.origin;
      }
      for (const keys of Object.values(probedByWs.current)) {
        keys.delete("dsh:0");
        keys.delete("dsh:1");
      }
      const engine = engines.find((item) => item.id === "dsh" && item.enabled);
      if (!engine) return;
      (probedByWs.current[wsKey] ??= new Set()).add(probeKey(engine));
      if (typeof detail === "boolean" ? detail : detail.running) {
        void probeCatalog("dsh", context === "remote" ? "" : wsKey, true);
      }
    };
    window.addEventListener(DSH_HOST_CHANGED_EVENT, onHostChange);
    return () => window.removeEventListener(DSH_HOST_CHANGED_EVENT, onHostChange);
  }, [engines, context, wsKey, probeCatalog, markPending, contextOf]);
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

  const probeChannel = useCallback(async (config: CliConfig, request: ModelRefresh) => {
    if (!request.engine || manualRefresh.current !== request) return;
    const engineId = request.engine as EngineId;
    if (context !== "local" || !enabled.current.has(engineId)) return;
    const section = config[engineId];
    const id = channelId(request.provider || section?.current);
    if (id === PSEUDO_LOCAL || id === PSEUDO_DISABLED) return;
    const entry = providerEntries(engineId, section).find((provider) => provider.id === id);
    if (!entry || entry.models !== undefined) return;
    const connection = providerModelConnection(engineId, entry);
    if (!connection.baseUrl) return;
    const key = `${engineId}:${id}`;
    setPendingChannel(key);
    try {
      const result = await ipc.fetchProviderModels(connection.baseUrl, connection.apiKey);
      if (manualRefresh.current !== request) return;
      const models = normalizeModelIds(result.models);
      setChannelModels((prev) => ({ ...prev, [key]: { ...connection, models } }));
    } finally {
      if (manualRefresh.current === request) setPendingChannel(null);
    }
  }, [context]);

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
      const { id, known, listed } = modelSelection(stored, policy);
      const invalid = Boolean(stored) && policy.hasWhitelist && !known;
      // An empty remote catalog means the workspace CLI is temporarily
      // unavailable. It cannot invalidate a previously saved remote choice.
      const keepStored = isChatModelId(id) && !invalid;
      // A partial DSH result is useful for manual picks, but even its first
      // row may belong to the wrong provider. Preserve an empty default too.
      const fallback = engineId === "dsh" && !policy.dshCatalog ? "" : policy.options[0]?.id ?? "";
      const selected = keepStored ? id : fallback;
      selectedModels[engineId] = selected;
      // An incomplete DSH catalog cannot invalidate the saved selection, so
      // keep the resolved pick in the menu instead of letting it vanish.
      modelsByEngine[engineId] = engineId === "dsh" && keepStored && !listed
        ? [...policy.options, modelOption(id)]
        : policy.options;
      if (engine.enabled && (invalid || (!stored && selected && policy.hasWhitelist))) {
        modelResets[engineId] = selected;
      }

      // The active tab can be on a different channel from new conversations.
      const defaults = defaultPolicies[engineId];
      const saved = models[engineId]?.trim() ?? "";
      const defaultModel = defaults.options[0]?.id;
      const savedIsKnown = modelSelection(saved, defaults).known;
      const invalidDefault = Boolean(saved) && !savedIsKnown && defaults.canResetDefault;
      if (engine.enabled && context === "local" && cliConfig && defaultModel &&
          (!saved || !isChatModelId(saved) || invalidDefault)) {
        defaultPins[engineId] = defaultModel;
      }
    }
    return { modelsByEngine, selectedModels, modelResets, defaultPins };
  }, [engines, policies, defaultPolicies, displayedModels, models, cliConfig, context]);

  useEffect(() => {
    const updates: Record<string, string> = {};
    for (const engine of engines) {
      // Remote catalogs (WSL 发行版) are display-only: `models` is a single
      // global record, so a pin from a distro catalog would (a) put a
      // distro-only id into every local tab's picker and (b) on returning
      // to a local workspace, trip the authoritative-catalog reset below
      // and persist that id over the user's saved default. 远端 catalog
      // 永不触发 pin;用户在远端的模型选择走引擎端 resume,不落地。
      if (catalogs[engine.id]?.remote === true) continue;

      if (engine.id === "dsh") {
        if (!cliConfig) continue;
        const dshDefaultChannel = channelId(defaultProviders.dsh || cliConfig.dsh?.current);
        const hasDshChannelWhitelist = context === "local" && providerEntries("dsh", cliConfig.dsh)
          .some((entry) => entry.id === dshDefaultChannel && entry.models !== undefined);
        if (hasDshChannelWhitelist) continue;
        const catalog = catalogs.dsh;
        if (!engine.enabled || !catalog?.authoritative || !catalog.models.length) continue;
        // 保留的上一份清单仅供展示，不能据此改写刷新中的用户选择。
        if (!localDsh || catalog !== localDsh.catalog || localDsh.token !== newestLocal) continue;
        const stored = models[engine.id]?.trim();
        const pick = stored || configuredModel(engine.id, cliConfig, dshDefaultChannel);
        const options = catalogOptions(catalog);
        if (!options.length) continue;
        const resolved = resolveCompositeId(pick, options);
        if (resolved.ambiguous) continue;
        const next = resolved.matches.length ? resolved.id : options[0].id;
        if (!resolved.matches.length && dshMatches(options, next).length !== 1) continue;
        if (next === stored) {
          lastPin = undefined;
        } else if (lastPin?.next !== next || lastPin.stored !== stored) {
          lastPin = { stored, next };
          updates.dsh = next;
        }
        continue;
      }

      if (defaultPins[engine.id]) updates[engine.id] = defaultPins[engine.id];
    }
    if (Object.keys(updates).length > 0) void pinModels(updates);
  }, [engines, models, cliConfig, catalogs, defaultProviders, context, defaultPins, pinModels]);

  const pendingEngines = useMemo(() => {
    const result: Record<string, true> = {};
    for (const { id, enabled } of engines) {
      if (!enabled) continue;
      const loading = !selectedChannels[id] || selectedChannels[id] === PSEUDO_LOCAL
        ? pending[id]
        : id === activeEngine && pending[id];
      if (loading || pendingChannel === `${id}:${selectedChannels[id]}`) result[id] = true;
    }
    return result;
  }, [engines, pending, pendingChannel, selectedChannels, activeEngine]);

  // Manual refresh from the flyout: re-read provider configs and re-probe the
  // catalogs. The probe effect skips engines already probed, so settings edits
  // otherwise only land after an app restart. Scope = the active workspace's
  // context plus every remote context already cached: all local workspaces
  // share one catalog, so refreshing any of them covers the rest, while each
  // remote (distro) workspace keeps its own and would otherwise stay stale.
  const refresh = useCallback(async (engineId = activeEngine) => {
    const request = {
      workspace: wsKey, engine: engineId,
      provider: engineId ? providers[engineId] || defaultProviders[engineId] : undefined,
    };
    // 与目录同时发起，避免等待渠道配置期间旧目录抢先保存默认模型。
    // Start config and DSH probes together so stale DSH responses are
    // rejected immediately; other engines wait for the fresh config.
    const config = readConfig(request);
    // Local context first — probed with the active workspace when that one is
    // local, so the spinner lands in the bucket the picker reads — then every
    // cached remote context, each of which owns its own catalog.
    const targets = [
      context === "remote" ? "" : wsKey,
      ...Object.keys(contextByWs).filter((ws) => contextByWs[ws] === "remote"),
    ];
    // Collect every probe before awaiting: the requests must all be in flight
    // at once. (An await inside the building loops would serialize them.)
    const probes: Promise<unknown>[] = [
      config.then((fresh) => fresh && probeChannel(fresh, request)),
    ];
    for (const ws of targets) {
      // 停用 engines stay out of the refresh too — same reason as the probe
      // effect: the request spawns the CLI, and disabled engines are hidden
      // from everything the flyout shows.
      for (const engine of engines.filter((e) => e.enabled)) {
        const reportError = ws === wsKey && (!engineId || engineId === engine.id);
        probes.push(engine.id === "dsh"
          ? probeCatalog(engine.id, ws, true, config, reportError)
          : config.then(() => {
              if (manualRefresh.current !== request) return;
              return probeCatalog(engine.id, ws, true, undefined, reportError);
            }));
      }
    }
    try {
      await Promise.all(probes);
    } catch (error) {
      // Only the initiating picker should show the existing refresh error.
      if (manualRefresh.current === request) throw error;
    } finally {
      if (manualRefresh.current === request) {
        manualRefresh.current = null;
        setPendingChannel(null);
      }
    }
  }, [engines, wsKey, context, contextByWs, probeCatalog, probeChannel, readConfig, activeEngine, providers, defaultProviders]);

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
