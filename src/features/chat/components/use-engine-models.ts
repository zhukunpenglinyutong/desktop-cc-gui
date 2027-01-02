import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import type { ModelOption } from "@/components/application/ai-chat/cli-menu";
import type { ChannelOption } from "@/components/application/ai-chat/engine-model-panel";
import { ipc, type CliConfig, type EngineCatalog, type EngineInfo } from "@/lib/ipc";
import {
  CLI_CONFIG_CHANGED_EVENT,
  DSH_HOST_CHANGED_EVENT,
  isPseudoProvider,
  providerEntries,
  providerFamilyModels,
  providerModel,
  providerModels,
  PSEUDO_DISABLED,
  PSEUDO_LOCAL,
  type DshHostChange,
  type EngineId,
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
  refresh: () => Promise<void>;
  pendingEngines: Record<string, true>;
}

/** Provider configs and per-engine model catalogs feeding the CLI menu's
 * per-engine model flyouts, plus the pin effect that repairs unset or stale
 * stored model picks. */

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

function channelSavedModels(
  engineId: string,
  cliConfig: CliConfig | null,
  channelId?: string,
): string[] {
  if (engineId !== "agy") return [];
  const raw = channelRaw(engineId, cliConfig, channelId);
  return raw ? providerModels(raw) : [];
}

/** Effective `agy` channel id for this hook instance: session override first,
 *  then global `cliConfig.agy.current`, falling back to 官方配置. Returns null
 *  until `cliConfig` has loaded so initial probing waits for the real channel. */
function effectiveAgyProviderId(
  cliConfig: CliConfig | null,
  sessionProvider?: string,
): string | null {
  if (!cliConfig) return null;
  const explicit = (sessionProvider ?? "").trim();
  if (explicit && explicit !== PSEUDO_DISABLED) return explicit;
  const current = (cliConfig.agy?.current ?? "").trim();
  return current && current !== PSEUDO_DISABLED ? current : PSEUDO_LOCAL;
}

/** Fingerprint of the effective `agy` channel configuration (session channel or
 *  global default) so switching sessions' channels or editing the channel in
 *  use re-probes `agy models` without disturbing other channels. */
function agyEffectiveChannelSignature(
  cliConfig: CliConfig | null,
  sessionProvider?: string,
): string | null {
  const id = effectiveAgyProviderId(cliConfig, sessionProvider);
  if (id === null) return null;
  if (isPseudoProvider(id)) return `official:${id}`;
  return JSON.stringify([id, cliConfig?.agy?.providers?.[id] ?? null]);
}

/** Catalog ids can be `provider/model` composites (DSH's model catalog
 *  flattens to them) while the channel's configured model is stored bare —
 *  the same model then listed twice: once raw, once catalogued. Resolve a
 *  bare id to its unique composite catalog entry so the two collapse into
 *  one row. */
function dshMatches(catalog: EngineCatalog["models"], pick: string, source: "channel" | "saved") {
  // 菜单保存的是完整选择器。渠道输入可能是 org/two 这样的原始模型名，
  // 也可能是完整选择器，只有唯一匹配才允许自动选定。
  const exact = catalog.filter((entry) => entry.id === pick);
  if (source === "saved" && exact.length) return exact;
  return [...exact, ...catalog.filter((entry) => entry.id === `${entry.provider}/${pick}`)];
}

function resolveCompositeId(
  id: string,
  catalog: EngineCatalog["models"],
  engine: string,
  source: "channel" | "saved",
): string {
  if (engine === "dsh" && id) {
    const matches = dshMatches(catalog, id, source);
    if (matches.length > 1) return "";
    return matches[0]?.id ?? id;
  }
  if (!id || id.includes("/")) return id;
  const matches = catalog.filter((entry) => entry.id.endsWith(`/${id}`));
  return matches.length === 1 ? matches[0].id : id;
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

function requestDsh(key: string, ws: string, force: boolean, manualConfig?: Promise<void>) {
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

function useModelConfig() {
  const [cliConfig, setCliConfig] = useState<CliConfig | null>(null);
  // Engine-level custom models (设置 → CLI → 自定义模型): user-added ids
  // merged into the picker next to the CLI's catalog.
  const [customModels, setCustomModels] = useState<Record<string, string[]>>({});

  const revision = useRef(0);
  const reloadConfig = useCallback(async (): Promise<CliConfig | null> => {
    const request = ++revision.current;
    try {
      const next = await ipc.getCliConfig();
      if (request === revision.current) setCliConfig(next);
      return next;
    } catch {
      // An unavailable settings service must not erase the last known configuration.
      return null;
    }
  }, []);
  // The settings CLI page mutates provider config and custom models outside
  // this tree; refetch so the picker tracks both immediately.
  useEffect(() => {
    let customRevision = 0;
    const reload = () => {
      const request = ++customRevision;
      void reloadConfig();
      ipc.getAppSettings().then((settings) => {
        if (request === customRevision) setCustomModels(settings.customModels ?? {});
      }).catch(() => {});
    };
    reload();
    window.addEventListener(CLI_CONFIG_CHANGED_EVENT, reload);
    return () => {
      ++customRevision;
      ++revision.current;
      window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, reload);
    };
  }, [reloadConfig]);
  return { cliConfig, customModels, reloadConfig };
}

function useWorkspaceCatalogs(wsKey: string, agyProviderId: string | null) {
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
  // `agy` catalogs vary by effective channel (custom gateway A vs B vs official),
  // so keep each local agy channel in its own bucket to isolate session overrides
  // and split panes.
  const [localAgyByProvider, setLocalAgyByProvider] = useState<
    Record<string, EngineCatalog>
  >({});
  const [remoteCatalogsByWs, setRemoteCatalogsByWs] = useState<
    Record<string, Record<string, EngineCatalog>>
  >({});
  // Which context a workspace's probes answered from. Until a workspace has
  // answered once it stays unresolved and gets probed (its context cannot be
  // guessed from the shared local bucket).
  const [contextByWs, setContextByWs] = useState<Record<string, "local" | "remote">>(
    {},
  );
  // Engines whose catalog probe is still in flight: the picker shows whatever
  // it already knows (usually just the configured model) until it lands, so
  // the panel needs to say "still loading" instead of looking truncated.
  const [pendingByWs, setPendingByWs] = useState<Record<string, Record<string, true>>>({});
  // Catalog for the active workspace. Until the workspace's context is known
  // the shared local catalog proves nothing about it (it may be a remote one),
  // so the picker starts empty there and fills as the workspace's probes land.
  const context = wsKey === "" ? "local" : contextByWs[wsKey];
  const sharedDsh = useSyncExternalStore(subscribeDsh, () => localDsh);
  const local = useMemo(() => {
    const agyCatalog = agyProviderId ? localAgyByProvider[agyProviderId] : undefined;
    if (!sharedDsh && !agyCatalog && !("agy" in localCatalogs)) return localCatalogs;
    const next: Record<string, EngineCatalog> = { ...localCatalogs };
    if (sharedDsh) next.dsh = sharedDsh.catalog;
    if (agyCatalog) next.agy = agyCatalog;
    else delete next.agy;
    return next;
  }, [localCatalogs, localAgyByProvider, agyProviderId, sharedDsh]);
  const catalogs =
    context === "remote"
      ? (remoteCatalogsByWs[wsKey] ?? EMPTY_CATALOGS)
      : context === "local"
        ? local
        : EMPTY_CATALOGS;
  const pending = pendingByWs[wsKey] ?? EMPTY_PENDING;
  // File one probe answer. A `remote` flag means the answer came from a distro
  // CLI: that workspace is a remote context and keeps its own bucket — which is
  // exactly what stops a distro list from leaking into the shared local one.
  // Everything else is local data for the one catalog every local workspace
  // shares, flag cleared (an engine-derived catalog is blank for a remote
  // workspace by contract, so its flag is local information).
  // Local CLI catalogs are shared across local workspaces. A late lookup
  // may still identify its workspace but must not overwrite a fresher list.
  const latestLocal = useRef(new Map<string, number>());
  const applyCatalog = useCallback(
    (
      engineId: string,
      ws: string,
      list: EngineCatalog,
      order: number,
      providerId?: string,
    ) => {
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
      if (engineId === "dsh") return;
      if (engineId === "agy") {
        const bucketKey = providerId || PSEUDO_LOCAL;
        const orderKey = `agy:${bucketKey}`;
        if ((latestLocal.current.get(orderKey) ?? 0) > order) return;
        latestLocal.current.set(orderKey, order);
        setLocalAgyByProvider((prev) => ({
          ...prev,
          [bucketKey]: list.remote ? { ...list, remote: false } : list,
        }));
        return;
      }
      if ((latestLocal.current.get(engineId) ?? 0) > order) return;
      latestLocal.current.set(engineId, order);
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
  const forgetCatalog = useCallback((id: string, localOnly = false, providerId?: string) => {
    // A cached entry suppresses discovery on re-enable and can immediately
    // overwrite a newer selection. Forget it in every workspace bucket (or
    // local-only / provider-scoped when a local agy channel config changed).
    const withoutEngine = (bucket: Record<string, EngineCatalog>) => {
      if (!(id in bucket)) return bucket;
      const next = { ...bucket };
      delete next[id];
      return next;
    };
    if (id === "agy") {
      setLocalAgyByProvider((prev) => {
        if (!providerId) return Object.keys(prev).length === 0 ? prev : {};
        if (!(providerId in prev)) return prev;
        const next = { ...prev };
        delete next[providerId];
        return next;
      });
    } else {
      setLocalCatalogs(withoutEngine);
    }
    if (!localOnly) {
      setRemoteCatalogsByWs(prev => Object.fromEntries(
        Object.entries(prev).map(([ws, bucket]) => [ws, withoutEngine(bucket)]),
      ));
    }
  }, []);
  return { wsKey, contextByWs, catalogs, context, pending, applyCatalog, markPending, forgetCatalog };
}

type WorkspaceCatalogs = ReturnType<typeof useWorkspaceCatalogs>;

function useCatalogProbe(
  { wsKey, contextByWs, applyCatalog, markPending, forgetCatalog }: WorkspaceCatalogs,
  engines: EngineInfo[],
) {
  // Probes already dispatched, keyed by workspace — see the probe effect.
  const probedByWs = useRef<Record<string, Set<string>>>({});
  // Model catalogs for every engine (pi/omp probe their CLI; others return
  // empty and fall back to provider-config models below). The CLI menu's
  // per-engine model flyouts all read from this map.
  const dshRequests = useRef(new Map<string, number>());
  const sequence = useRef(0);
  const inFlight = useRef(new Map<string, { engineId: string; ws: string; order: number }>());
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      for (const ws of dshRequests.current.keys()) {
        probedByWs.current[ws]?.delete("dsh:0");
        probedByWs.current[ws]?.delete("dsh:1");
      }
      dshRequests.current.clear();
    };
  }, []);
  const enabled = useRef(new Set<string>());
  useEffect(() => {
    const next = new Set(engines.filter(e => e.enabled).map(e => e.id));
    for (const id of enabled.current) {
      if (next.has(id)) continue;
      forgetCatalog(id);
      for (const keys of Object.values(probedByWs.current)) {
        for (const k of Array.from(keys)) {
          if (k === `${id}:0` || k === `${id}:1` || k.startsWith(`${id}:`)) {
            keys.delete(k);
          }
        }
      }
      if (id === "dsh") {
        // DSH publishes to all splits before each hook checks its token.
        // Disabling the engine must also retire this shared request.
        invalidateDsh();
        for (const ws of dshRequests.current.keys()) markPending(ws, id, false);
        dshRequests.current.clear();
      }
      for (const [key, request] of inFlight.current) {
        if (request.engineId !== id) continue;
        inFlight.current.delete(key);
        markPending(request.ws, id, false);
      }
    }
    enabled.current = next;
  }, [engines, markPending, forgetCatalog]);
  const probeCatalog = useCallback(
    (
      engineId: string,
      ws = wsKey,
      force = false,
      manualConfig?: Promise<unknown>,
      providerId?: string,
      retryInvalidated = true,
    ): Promise<void> => {
      if (!mounted.current || !enabled.current.has(engineId)) return Promise.resolve();
      const shared = engineId === "dsh"
        ? requestDsh(contextByWs[ws] === "local" ? "" : ws, ws, force, manualConfig?.then(() => {}))
        : undefined;
      const token = shared?.token ?? 0;
      if (token) dshRequests.current.set(ws, token);
      const order = ++sequence.current;
      const agyProvider = engineId === "agy" ? providerId : undefined;
      const key = JSON.stringify([ws, engineId, agyProvider ?? ""]);
      if (!token) inFlight.current.set(key, { engineId, ws, order });
      const current = () => mounted.current && (
        token ? dshRequests.current.get(ws) === token : inFlight.current.get(key)?.order === order
      );
      markPending(ws, engineId, true);
      const lookup = () =>
        agyProvider
          ? ipc.listEngineModels(engineId, ws || undefined, force, agyProvider)
          : ipc.listEngineModels(engineId, ws || undefined, force);
      const probe = shared?.promise ?? (manualConfig
        ? manualConfig.then(() => current() ? lookup() : undefined)
        : lookup());
      let shouldRetry = false;
      return probe
        .then((list) => {
          if (list && current()) applyCatalog(engineId, ws, list, order, agyProvider);
        })
        .catch((error) => {
          const message = error instanceof Error ? error.message : String(error ?? "");
          if (
            engineId === "agy" &&
            retryInvalidated &&
            current() &&
            message.includes("invalidated during probe")
          ) {
            shouldRetry = true;
            return;
          }
          if (manualConfig && token && current()) throw error;
        })
        .finally(() => {
          if (!current()) return;
          if (token) dshRequests.current.delete(ws);
          else inFlight.current.delete(key);
          markPending(ws, engineId, false);
        })
        .then(() => {
          if (
            shouldRetry &&
            mounted.current &&
            enabled.current.has(engineId) &&
            !inFlight.current.has(key)
          ) {
            return probeCatalog(engineId, ws, false, undefined, agyProvider, false);
          }
        });
    },
    [wsKey, contextByWs, applyCatalog, markPending],
  );
  return { dshRequests, probedByWs, probeCatalog };
}

function useCatalogDiscovery(
  engines: EngineInfo[],
  cliConfig: CliConfig | null,
  agyProviderId: string | null,
  agyChannelSignature: string | null,
  workspace: WorkspaceCatalogs,
  { dshRequests, probedByWs, probeCatalog }: ReturnType<typeof useCatalogProbe>,
) {
  const { wsKey, context, contextByWs, markPending, catalogs, forgetCatalog } = workspace;
  const agySigByProvider = useRef(new Map<string, string>());
  useEffect(() => {
    if (agyProviderId === null || agyChannelSignature === null) return;
    const prevSig = agySigByProvider.current.get(agyProviderId);
    agySigByProvider.current.set(agyProviderId, agyChannelSignature);
    // Only treat same-provider payload edits as cache-dirtying mutations;
    // switching to another provider uses its own bucket and probe key below.
    if (prevSig === undefined || prevSig === agyChannelSignature) return;
    const engine = engines.find((item) => item.id === "agy" && item.enabled);
    if (!engine) return;
    forgetCatalog("agy", true, agyProviderId);
    for (const [ws, keys] of Object.entries(probedByWs.current)) {
      if (contextByWs[ws] === "remote") continue;
      keys.delete(`agy:0:${agyProviderId}`);
      keys.delete(`agy:1:${agyProviderId}`);
    }
    // When the active workspace is remote (WSL), clearing local cache entries
    // is enough — defer the local CLI spawn until a local workspace needs it.
    if (context === "remote") return;
    (probedByWs.current[wsKey] ??= new Set()).add(
      `${probeKey(engine)}:${agyProviderId}`,
    );
    // Backend invalidates the edited agy channel's slot and keys the cache by
    // channel env hash, so `force: false` re-probes once while still coalescing
    // split panes onto a single CLI spawn.
    void probeCatalog("agy", wsKey, false, undefined, agyProviderId);
  }, [
    agyProviderId,
    agyChannelSignature,
    engines,
    context,
    contextByWs,
    wsKey,
    probedByWs,
    probeCatalog,
    forgetCatalog,
  ]);
  useEffect(() => {
    const onHostChange = (event: Event) => {
      const { detail } = event as CustomEvent<DshHostChange>;
      const status = typeof detail === "boolean" ? null : detail;
      for (const ws of dshRequests.current.keys()) markPending(ws, "dsh", false);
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
  }, [engines, context, wsKey, probeCatalog, markPending]);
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
      .filter((engine) => {
        if (!engine.enabled || engine.id in catalogs) return false;
        if (engine.id === "agy") {
          // Wait for `cliConfig` before probing `agy` so an early channel switch
          // (A → B) before the initial config load completes never pins A's catalog.
          if (agyProviderId === null) return false;
          const agyKey =
            context === "remote"
              ? probeKey(engine)
              : `${probeKey(engine)}:${agyProviderId}`;
          return !probed.has(agyKey);
        }
        return !probed.has(probeKey(engine));
      })
      .forEach((engine) => {
        if (engine.id === "agy") {
          const agyKey =
            context === "remote"
              ? probeKey(engine)
              : `${probeKey(engine)}:${agyProviderId!}`;
          probed.add(agyKey);
          void probeCatalog(
            "agy",
            wsKey,
            false,
            undefined,
            context === "remote" ? undefined : agyProviderId!,
          );
          return;
        }
        probed.add(probeKey(engine));
        void probeCatalog(engine.id);
      });
  }, [engines, catalogs, wsKey, context, agyProviderId, cliConfig, probedByWs, probeCatalog]);
}

type ModelInputs = {
  engines: EngineInfo[];
  models: Record<string, string>;
  catalogs: EngineModelsState["catalogs"];
  cliConfig: CliConfig | null;
  customModels: Record<string, string[]>;
  wsKey: string;
};

function useModelOptions(
  { engines, cliConfig, catalogs, wsKey, models, customModels }: ModelInputs,
  providers: Record<string, string>,
) {
  const { t } = useTranslation();
  // Per-engine model lists for the CLI menu flyouts: the backend catalog
  // plus the session (or engine-default) channel's configured model — spawn
  // injects that channel's env, including claude; native files stay official.
  const modelsByEngine = useMemo(() => {
    const result: Record<string, ModelOption[]> = {};
    for (const engine of engines) {
      const catalog = catalogs[engine.id]?.models ?? [];
      const configured = resolveCompositeId(
        configuredModel(engine.id, cliConfig, providers[engine.id]),
        catalog,
        engine.id,
        "channel",
      );
      const families = providerFamilyModels(
        engine.id,
        channelRaw(engine.id, cliConfig, providers[engine.id]),
      );
      const savedModels = channelSavedModels(engine.id, cliConfig, providers[engine.id]);
      const providerModelIds = [
        ...(configured ? [configured] : []),
        ...savedModels,
      ];
      const current = resolveCompositeId(models[engine.id]?.trim() ?? "", catalog, engine.id, "saved");
      // Remote workspace (WSL distro): local channel/custom models cannot
      // run there — the distro CLI's own list is the entire menu.
      // DSH 完整目录也只允许选择已列出的项，不把失效的历史选择追加回菜单。
      if (catalogs[engine.id]?.remote || (engine.id === "dsh" && catalogs.dsh?.authoritative)) {
        result[engine.id] = catalog.map((m) => ({
          id: m.id,
          label: m.name || m.id,
          description: m.description ?? undefined,
          provider: m.provider,
        }));
        continue;
      }
      // Channel model leads (it is what the CLI would run unprompted), then
      // persisted channel models, the backend catalog, engine-level custom
      // models, and the current-override append last so the selection never
      // vanishes.
      const known = [
        ...new Set([
          ...providerModelIds,
          ...catalog.map((m) => m.id),
          ...(customModels[engine.id] ?? []),
          ...(current ? [current] : []),
        ]),
      ];
      const byId = new Map(catalog.map((m) => [m.id, m]));
      result[engine.id] = known.map((m) => {
        const entry = byId.get(m);
        // The CLI's alias rows (Default/Opus/…) describe the CLI's OWN
        // settings — the official channel's. Under another channel the alias
        // runs that channel's mapped id (spawn injects its env), so the row
        // has to name it; without this the list kept showing the official
        // mapping after a channel switch.
        const mapped = families[m];
        return {
          id: m,
          label: mapped ?? (entry?.name || m),
          description: mapped
            ? // The CLI menu's own row shape ("Custom Opus model"): family is
              // the alias id, capitalized the way the CLI displays it.
              t("chat.customFamilyModel", {
                family: m.charAt(0).toUpperCase() + m.slice(1),
              })
            : entry?.description ?? undefined,
          // Channel/override ids keep the "provider/model" shape, so the
          // prefix stands in when the catalog doesn't name the provider.
          provider: entry?.provider ?? (m.includes("/") ? m.slice(0, m.indexOf("/")) : undefined),
        };
      });
    }
    return result;
  }, [engines, cliConfig, catalogs, wsKey, models, customModels, providers, t]);
  return modelsByEngine;
}

function useChannels(engines: EngineInfo[], cliConfig: CliConfig | null) {
  const { t } = useTranslation();
  // Official + custom channels for the flyout. Skip the list when the engine
  // has no in-app channels — a lone 官方配置 row is noise.
  const channelsByEngine = useMemo(() => {
    const result: Record<string, ChannelOption[]> = {};
    const official: ChannelOption = {
      id: PSEUDO_LOCAL,
      label: t("settings.cliOfficial"),
    };
    for (const engine of engines) {
      const customs = providerEntries(
        engine.id as EngineId,
        cliConfig?.[engine.id as EngineId],
      ).map((entry) => ({ id: entry.id, label: entry.name }));
      result[engine.id] = customs.length > 0 ? [official, ...customs] : [];
    }
    return result;
  }, [engines, cliConfig, t]);
  return channelsByEngine;
}

function useModelPins(
  { engines, cliConfig, catalogs, wsKey, models, customModels }: ModelInputs,
  context: "local" | "remote" | undefined,
  agyShowsDefaultChannel: boolean,
  pinModels: (updates: Record<string, string>, persist?: boolean) => Promise<void>,
) {
  // Selectable ids WITHOUT the current-override append: what the channel,
  // the backend catalog, and the custom model list can actually serve.
  const knownIdsByEngine = useMemo(() => {
    const result: Record<string, Set<string>> = {};
    for (const engine of engines) {
      // Pin/invalidation follows the engine default, not the session channel —
      // opening a session on another channel must not rewrite defaultModels.
      const configured = configuredModel(engine.id, cliConfig);
      const savedModels = channelSavedModels(engine.id, cliConfig);
      const ids = new Set((catalogs[engine.id]?.models ?? []).map((m) => m.id));
      // Remote workspace: only the distro CLI's list is selectable — no
      // local channel/custom ids. Custom ids stay selectable past the
      // authoritative-catalog reset on local workspaces only.
      if (!catalogs[engine.id]?.remote) {
        if (configured) ids.add(configured);
        for (const id of savedModels) ids.add(id);
        for (const id of customModels[engine.id] ?? []) ids.add(id);
      }
      result[engine.id] = ids;
    }
    return result;
  }, [engines, cliConfig, catalogs, wsKey, customModels]);
  // No "default" pseudo entry: an unset selection would hide which model
  // actually runs. Pin it to the first entry — the CLI's effective default.
  // An authoritative catalog also invalidates stale stored picks (leftovers
  // from older, broader catalogs) that the CLI's model flag cannot resolve.
  // All engines' pins are computed first and written in ONE store action:
  useEffect(() => {
    // Wait until the workspace is confirmed local: while a remote (WSL)
    // workspace's first catalog probe is still in flight (`context === undefined`),
    // we must not persist a local channel's first model as the global default.
    if (context !== "local") return;
    const updates: Record<string, string> = {};
    for (const engine of engines) {
      // Remote catalogs (WSL 发行版) are display-only: `models` is a single
      // global record, so a pin from a distro catalog would (a) put a
      // distro-only id into every local tab's picker and (b) on returning
      // to a local workspace, trip the authoritative-catalog reset below
      // and persist that id over the user's saved default. 远端 catalog
      // 永不触发 pin;用户在远端的模型选择走引擎端 resume,不落地。
      if (!engine.enabled || catalogs[engine.id]?.remote === true) continue;
      if (engine.id === "agy" && !agyShowsDefaultChannel) continue;
      const stored = models[engine.id]?.trim();
      if (engine.id === "dsh") {
        const catalog = catalogs.dsh;
        if (!engine.enabled || !catalog?.authoritative || !catalog.models.length) continue;
        // 保留的上一份清单仅供展示，不能据此改写刷新中的用户选择。
        if (!localDsh || catalog !== localDsh.catalog || localDsh.token !== newestLocal) continue;
        if (!stored && !cliConfig) continue;
        const pick = stored || configuredModel(engine.id, cliConfig);
        const matches = dshMatches(catalog.models, pick, stored ? "saved" : "channel");
        if (matches.length > 1) continue;
        const { id: next, provider } = matches[0] ?? catalog.models[0];
        if (catalog.models.some((m) => m.id === next && m.provider !== provider)) continue;
        if (next === stored) {
          lastPin = undefined;
        } else if (lastPin?.next !== next || lastPin.stored !== stored) {
          lastPin = { stored, next };
          updates.dsh = next;
        }
        continue;
      }
      const catalog = catalogs[engine.id];
      // For `agy`, never auto-pin a non-authoritative offline fallback model as
      // the user's global default when no explicit model was configured.
      const catalogDefault =
        engine.id === "agy" && !catalog?.authoritative
          ? undefined
          : catalog?.models[0]?.id;
      const fallback =
        configuredModel(engine.id, cliConfig) ||
        channelSavedModels(engine.id, cliConfig)[0] ||
        catalogDefault ||
        customModels[engine.id]?.[0];
      if (!fallback) continue;
      if (!stored) {
        updates[engine.id] = fallback;
        continue;
      }
      if (
        catalog?.authoritative &&
        catalog.models.length > 0 &&
        !knownIdsByEngine[engine.id]?.has(stored)
      ) {
        updates[engine.id] = fallback;
      }
    }
    if (Object.keys(updates).length > 0) void pinModels(updates);
  }, [
    engines,
    models,
    cliConfig,
    catalogs,
    wsKey,
    context,
    agyShowsDefaultChannel,
    customModels,
    knownIdsByEngine,
    pinModels,
  ]);

}

export function useEngineModels(
  engines: EngineInfo[],
  models: Record<string, string>,
  pinModels: (updates: Record<string, string>, persist?: boolean) => Promise<void>,
  /** Session-resolved channel per engine; falls back to `section.current`. */
  providers: Record<string, string> = {},
  workspacePath?: string,
): EngineModelsState {
  const wsKey = workspacePath ?? "";
  const { cliConfig, customModels, reloadConfig } = useModelConfig();
  const agyProviderId = effectiveAgyProviderId(cliConfig, providers.agy);
  const defaultAgyProviderId = effectiveAgyProviderId(cliConfig, undefined);
  const agyChannelSignature = agyEffectiveChannelSignature(cliConfig, providers.agy);
  const workspace = useWorkspaceCatalogs(wsKey, agyProviderId);
  const { catalogs, context, contextByWs, pending } = workspace;
  const probe = useCatalogProbe(workspace, engines);
  const { probeCatalog } = probe;
  useCatalogDiscovery(
    engines,
    cliConfig,
    agyProviderId,
    agyChannelSignature,
    workspace,
    probe,
  );
  const inputs = { engines, cliConfig, catalogs, wsKey, models, customModels };
  const modelsByEngine = useModelOptions(inputs, providers);
  const channelsByEngine = useChannels(engines, cliConfig);
  useModelPins(
    inputs,
    context,
    agyProviderId !== null && agyProviderId === defaultAgyProviderId,
    pinModels,
  );

  // Manual refresh from the flyout: re-read provider configs and re-probe the
  // catalogs. The probe effect skips engines already probed, so settings edits
  // otherwise only land after an app restart. Scope = the active workspace's
  // context plus every remote context already cached: all local workspaces
  // share one catalog, so refreshing any of them covers the rest, while each
  // remote (distro) workspace keeps its own and would otherwise stay stale.
  const refresh = useCallback(async () => {
    // 与目录同时发起，避免等待渠道配置期间旧目录抢先保存默认模型。
    const config = reloadConfig();
    // Local context first — probed with the active workspace when that one is
    // local, so the spinner lands in the bucket the picker reads — then every
    // cached remote context, each of which owns its own catalog.
    const targets = [
      context === "remote" ? "" : wsKey,
      ...Object.keys(contextByWs).filter((ws) => contextByWs[ws] === "remote"),
    ];
    // DSH 在发起时就要拦住旧响应；其他引擎维持读完配置再并行探测的顺序。
    const probes: Promise<unknown>[] = [config];
    const resolvedAgyProvider = config.then(
      (latest) =>
        effectiveAgyProviderId(latest ?? cliConfig, providers.agy) ??
        agyProviderId ??
        undefined,
    );
    for (const ws of targets) {
      // 停用 engines stay out of the refresh too — same reason as the probe
      // effect: the request spawns the CLI, and disabled engines are hidden
      // from everything the flyout shows.
      const isRemoteTarget = Boolean(ws) && contextByWs[ws] === "remote";
      for (const engine of engines.filter((e) => e.enabled)) {
        if (engine.id === "agy") {
          probes.push(
            resolvedAgyProvider.then((pid) =>
              probeCatalog("agy", ws, true, undefined, isRemoteTarget ? undefined : pid),
            ),
          );
        } else {
          probes.push(probeCatalog(engine.id, ws, true, config));
        }
      }
    }
    await Promise.all(probes);
  }, [
    engines,
    wsKey,
    context,
    probeCatalog,
    contextByWs,
    reloadConfig,
    cliConfig,
    providers.agy,
    agyProviderId,
  ]);

  return {
    catalogs,
    modelsByEngine,
    channelsByEngine,
    refresh,
    pendingEngines: pending,
  };
}
