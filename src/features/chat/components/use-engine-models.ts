import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { ModelOption } from "@/components/application/ai-chat/cli-menu";
import type { ChannelOption } from "@/components/application/ai-chat/engine-model-panel";
import { ipc, type CliConfig, type EngineCatalog, type EngineInfo } from "@/lib/ipc";
import {
  canonicalProviderId,
  CLI_CONFIG_CHANGED_EVENT,
  disambiguateChannelNames,
  isPseudoProvider,
  providerEntries,
  providerFamilyModels,
  providerModel,
  PSEUDO_LOCAL,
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

/** Codex channel rows keep their stable channel id and full model slug on
 *  either side of this separator (a control char model names cannot hold). */
export const CHANNEL_MODEL_SEPARATOR = "\u001f";

const modelSlug = (id: string): string => {
  const at = id.indexOf(CHANNEL_MODEL_SEPARATOR);
  return at >= 0 ? id.slice(at + 1) : id;
};

/** Catalog ids can be `provider/model` composites (DSH's session/modelCatalog
 *  flattens to them) while the channel's configured model is stored bare —
 *  the same model then listed twice: once raw, once catalogued. Resolve a
 *  bare id to its unique composite catalog entry so the two collapse into
 *  one row. Codex channel rows additionally use their `sources` mapping so a
 *  channel-configured bare slug lands in that channel's row, and a selection
 *  saved as `<channel>/<slug>` keeps pointing at the same channel. */
function resolveCompositeId(
  id: string,
  catalog: EngineCatalog["models"],
  sources: Record<string, string> = {},
): string {
  if (!id) return id;
  if (catalog.some((model) => model.id === id)) return id;
  if (id.includes("/")) {
    const slash = id.indexOf("/");
    const channel = id.slice(0, slash);
    const slug = id.slice(slash + 1);
    const legacy = catalog.find(
      (model) => sources[model.id] === channel && modelSlug(model.id) === slug,
    );
    if (legacy) return legacy.id;
  }
  const channelMatches = catalog.filter(
    (model) => sources[model.id] !== undefined && modelSlug(model.id) === id,
  );
  if (channelMatches.length === 1) return channelMatches[0].id;
  // DSH/other engines flatten to `provider/model` without a sources map.
  const matches = catalog.filter((model) => model.id.endsWith(`/${id}`));
  return matches.length === 1 ? matches[0].id : id;
}

/** The channel a catalogue row belongs to. Relay rows carry an explicit
 *  source; native Codex rows are the official configuration. Unknown ids
 *  (custom models) have no owner and may run on whichever channel is active. */
function channelOfModel(
  id: string,
  catalog: EngineCatalog["models"],
  sources: Record<string, string>,
): string | undefined {
  if (sources[id]) return sources[id];
  const entry = catalog.find((model) => model.id === id);
  return entry?.provider === "codex" ? PSEUDO_LOCAL : undefined;
}

/** A channel's configured model as a picker id. Unlike a saved selection this
 *  is a raw model name, so a slash in it must not be read as an old
 *  `<channel>/<slug>` pick (a relay called `openai` may legitimately serve
 *  `openai/gpt-5`). */
function resolveConfiguredId(
  engineId: string,
  cliConfig: CliConfig | null,
  channel: string,
  catalog: EngineCatalog["models"],
  sources: Record<string, string>,
): string {
  const raw = configuredModel(engineId, cliConfig, channel).trim();
  if (!raw) return "";
  if (engineId === "codex") {
    const effectiveChannel = (
      channel ||
      cliConfig?.[engineId as EngineId]?.current ||
      ""
    ).trim();
    if (effectiveChannel && !isPseudoProvider(effectiveChannel)) {
      // Prefer the configured channel's own row even when the CLI's official
      // catalog has a model with the same bare name.
      const owned = catalog.find(
        (model) =>
          channelOfModel(model.id, catalog, sources) === effectiveChannel &&
          modelSlug(model.id) === raw,
      );
      if (owned) return owned.id;
    }
    if (catalog.some((model) => model.id === raw)) return raw;
    return raw;
  }
  if (catalog.some((model) => model.id === raw)) return raw;
  return resolveCompositeId(raw, catalog, sources);
}

/** Live channel names keyed by stable id. Duplicate names get a short id
 *  suffix so two same-named channels stay distinguishable in the menu. */
function channelLabelMap(
  engineId: string,
  cliConfig: CliConfig | null,
): Map<string, string> {
  const entries = providerEntries(
    engineId as EngineId,
    cliConfig?.[engineId as EngineId],
  );
  return disambiguateChannelNames(entries);
}

export function useEngineModels(
  engines: EngineInfo[],
  models: Record<string, string>,
  pinModels: (updates: Record<string, string>, persist?: boolean) => Promise<void>,
  /** Session-resolved channel per engine; falls back to `section.current`. */
  providers: Record<string, string> = {},
  workspacePath?: string,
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
  const [customModels, setCustomModels] = useState<Record<string, string[]>>({});
  // A slash-containing saved pick may either be an old `<channel>/<slug>`
  // value or a hand-entered custom model with the same spelling. Pin only
  // after the custom list is known, or the migration would rewrite the
  // custom name to a channel row before we can tell them apart.
  const [customModelsLoaded, setCustomModelsLoaded] = useState(false);
  // Only trust the provider config after a successful, non-stale read:
  // otherwise a delayed response from before a channel switch could validate
  // the newly picked model against the old default channel.
  const [cliConfigReady, setCliConfigReady] = useState(false);
  const [catalogRefreshing, setCatalogRefreshing] = useState(false);
  // Engines whose catalog probe is still in flight: the picker shows whatever
  // it already knows (usually just the configured model) until it lands, so
  // the panel needs to say "still loading" instead of looking truncated.
  const [pendingByWs, setPendingByWs] = useState<Record<string, Record<string, true>>>({});
  // Probes already dispatched, keyed by workspace — see the probe effect.
  const probedByWs = useRef<Record<string, Set<string>>>({});
  const cliConfigSeq = useRef(0);
  const catalogRefreshSeq = useRef(0);

  // Provider configs + custom models feed the model picker's per-engine lists
  // and the default-model validation. Keep both "loaded" flags false until the
  // matching request succeeds; a failed/late read must not migrate a typed
  // `openai/gpt-5` or validate a new selection against an old channel.
  const reloadConfig = useCallback(async () => {
    const seq = ++cliConfigSeq.current;
    setCliConfigReady(false);
    setCustomModelsLoaded(false);
    const [config, settings] = await Promise.all([
      ipc
        .getCliConfig()
        .then((value) => ({ value }))
        .catch(() => null),
      ipc
        .getAppSettings()
        .then((value) => ({ value }))
        .catch(() => null),
    ]);
    if (seq !== cliConfigSeq.current) return;
    if (config) {
      setCliConfig(config.value);
      setCliConfigReady(true);
    }
    if (settings) {
      setCustomModels(settings.value.customModels ?? {});
      setCustomModelsLoaded(true);
    }
  }, []);
  useEffect(() => {
    void reloadConfig();
  }, [reloadConfig]);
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

  // Per-engine model lists for the CLI menu flyouts: the backend catalog
  // plus the session (or engine-default) channel's configured model — spawn
  // injects that channel's env, including claude; native files stay official.
  const modelsByEngine = useMemo(() => {
    const result: Record<string, ModelOption[]> = {};
    for (const engine of engines) {
      const catalog = catalogs[engine.id]?.models ?? [];
      const sources = catalogs[engine.id]?.sources ?? {};
      const providerSection = cliConfig?.[engine.id as EngineId];
      const sessionProvider = providers[engine.id]
        ? canonicalProviderId(providerSection, providers[engine.id])
        : "";
      const sessionChannel =
        engine.id === "codex" && sessionProvider
          ? isPseudoProvider(sessionProvider)
            ? PSEUDO_LOCAL
            : sessionProvider
          : undefined;
      const configured = resolveConfiguredId(
        engine.id,
        cliConfig,
        sessionChannel ?? "",
        catalog,
        sources,
      );
      const families = providerFamilyModels(
        engine.id,
        channelRaw(engine.id, cliConfig, providers[engine.id]),
      );
      const providerModels = configured ? [configured] : [];
      const rawCurrent = models[engine.id]?.trim() ?? "";
      const current = !rawCurrent
        ? ""
        : !cliConfigReady ||
            !customModelsLoaded ||
            (customModels[engine.id] ?? []).includes(rawCurrent)
          ? rawCurrent
          : resolveCompositeId(rawCurrent, catalog, sources);
      const channelFor = (id: string): string | undefined => {
        const owned = channelOfModel(id, catalog, sources);
        if (owned) return owned;
        if (engine.id !== "codex") return undefined;
        // Native CLI rows stay with the official configuration even while a
        // relay channel is current; configured/custom rows follow the
        // session channel they would actually run on.
        return sessionChannel;
      };
      const channelLabels = channelLabelMap(engine.id, cliConfig);
      // Remote workspace (WSL distro): local channel/custom models cannot
      // run there — the distro CLI's own list is the entire menu.
      if (catalogs[engine.id]?.remote) {
        result[engine.id] = catalog.map((m) => ({
          id: m.id,
          label: m.name || m.id,
          description: m.description ?? undefined,
          provider: m.provider,
        }));
        continue;
      }
      // Channel model leads (it is what the CLI would run unprompted), the
      // backend catalog follows, then engine-level custom models, and the
      // current-override append last so the selection never vanishes.
      const known = [
        ...new Set([
          ...providerModels,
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
        const channel = channelFor(m);
        const relayLabel =
          channel && channel !== PSEUDO_LOCAL
            ? channelLabels.get(channel) ?? entry?.provider ?? channel
            : undefined;
        return {
          id: m,
          label: mapped ?? (entry?.name?.trim() || modelSlug(m)),
          description: mapped
            ? // The CLI menu's own row shape ("Custom Opus model"): family is
              // the alias id, capitalized the way the CLI displays it.
              t("chat.customFamilyModel", {
                family: m.charAt(0).toUpperCase() + m.slice(1),
              })
            : entry?.description ?? undefined,
          // Channel rows title their section with the live channel name;
          // other engines keep the catalog/prefix fallback.
          provider:
            relayLabel ??
            entry?.provider ??
            (m.includes("/") ? m.slice(0, m.indexOf("/")) : undefined),
          channel,
        };
      });
    }
    return result;
  }, [
    engines,
    cliConfig,
    catalogs,
    wsKey,
    models,
    customModels,
    cliConfigReady,
    customModelsLoaded,
    providers,
    t,
  ]);
  // Selectable ids WITHOUT the current-override append: what the channel,
  // the backend catalog, and the custom model list can actually serve.
  const knownIdsByEngine = useMemo(() => {
    const result: Record<string, Set<string>> = {};
    for (const engine of engines) {
      // Pin/invalidation follows the engine default, not the session channel —
      // opening a session on another channel must not rewrite defaultModels.
      const catalog = catalogs[engine.id]?.models ?? [];
      const sources = catalogs[engine.id]?.sources ?? {};
      const configured = resolveConfiguredId(
        engine.id,
        cliConfig,
        "",
        catalog,
        sources,
      );
      const ids = new Set(catalog.map((m) => m.id));
      // Remote workspace: only the distro CLI's list is selectable — no
      // local channel/custom ids. Custom ids stay selectable past the
      // authoritative-catalog reset on local workspaces only.
      if (!catalogs[engine.id]?.remote) {
        if (configured) ids.add(configured);
        for (const id of customModels[engine.id] ?? []) ids.add(id);
      }
      result[engine.id] = ids;
    }
    return result;
  }, [engines, cliConfig, catalogs, wsKey, customModels]);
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
      );
      const labels = disambiguateChannelNames(customs);
      const entries = customs.map((entry) => ({
        id: entry.id,
        label: labels.get(entry.id) ?? entry.name,
      }));
      result[engine.id] = entries.length > 0 ? [official, ...entries] : [];
    }
    return result;
  }, [engines, cliConfig, t]);
  // No "default" pseudo entry: an unset selection would hide which model
  // actually runs. Pin it to the first entry — the CLI's effective default.
  // An authoritative catalog also invalidates stale stored picks (leftovers
  // from older, broader catalogs) that the CLI's model flag cannot resolve.
  // All engines' pins are computed first and written in ONE store action:
  useEffect(() => {
    const updates: Record<string, string> = {};
    for (const engine of engines) {
      if (catalogRefreshing) continue;
      // Remote catalogs (WSL 发行版) are display-only: `models` is a single
      // global record, so a pin from a distro catalog would (a) put a
      // distro-only id into every local tab's picker and (b) on returning
      // to a local workspace, trip the authoritative-catalog reset below
      // and persist that id over the user's saved default. 远端 catalog
      // 永不触发 pin;用户在远端的模型选择走引擎端 resume,不落地。
      if (catalogs[engine.id]?.remote === true) continue;
      // Without the config snapshot the default channel is unknown; treating
      // "unknown" as 官方配置 here would clear a perfectly valid relay pick
      // before getCliConfig resolves. Wait for the next effect run.
      if (
        engine.id === "codex" &&
        (!cliConfig ||
          !cliConfigReady ||
          !customModelsLoaded ||
          !catalogs[engine.id])
      ) {
        continue;
      }
      const stored = models[engine.id]?.trim();
      const catalog = catalogs[engine.id];
      const catalogModels = catalog?.models ?? [];
      const sources = catalog?.sources ?? {};
      const sectionCurrent = cliConfig?.[engine.id as EngineId]?.current?.trim() ?? "";
      const canonicalCurrent = canonicalProviderId(
        cliConfig?.[engine.id as EngineId],
        sectionCurrent,
      );
      const defaultChannel =
        canonicalCurrent && !isPseudoProvider(canonicalCurrent)
          ? canonicalCurrent
          : PSEUDO_LOCAL;
      // The pin follows the engine's default channel. A config edit that
      // switches channels must not leave the previous channel's model saved:
      // the next new-chat send would pair A's model with B's endpoint.
      const fallback =
        engine.id === "codex"
          ? resolveConfiguredId(
              engine.id,
              cliConfig,
              defaultChannel,
              catalogModels,
              sources,
            ) ||
            catalogModels.find(
              (model) =>
                channelOfModel(model.id, catalogModels, sources) === defaultChannel,
            )?.id ||
            ""
          : resolveCompositeId(
              configuredModel(engine.id, cliConfig) ||
                catalogModels[0]?.id ||
                customModels[engine.id]?.[0] ||
                "",
              catalogModels,
              sources,
            );
      if (!stored) {
        if (fallback) updates[engine.id] = fallback;
        continue;
      }
      const isCustom = (customModels[engine.id] ?? []).includes(stored);
      const resolvedStored =
        engine.id === "codex" && !isCustom
          ? resolveCompositeId(stored, catalogModels, sources)
          : stored;
      const owner =
        engine.id === "codex" && !isCustom
          ? channelOfModel(resolvedStored, catalogModels, sources) ??
            (resolvedStored.includes(CHANNEL_MODEL_SEPARATOR)
              ? resolvedStored.slice(
                  0,
                  resolvedStored.indexOf(CHANNEL_MODEL_SEPARATOR),
                )
              : PSEUDO_LOCAL)
          : undefined;
      if (owner && owner !== defaultChannel) {
        // The saved pick belongs to a channel that is no longer the default.
        // Replace it with one the default actually serves. If the official
        // catalogue is unavailable and nothing native is known, clear it so
        // the CLI keeps deciding the model itself.
        if (fallback !== stored) updates[engine.id] = fallback;
        continue;
      }
      if (resolvedStored !== stored) {
        // Migrate a saved first-iteration `<channel>/<slug>` pick to the
        // explicit channel-scoped id instead of resetting it.
        updates[engine.id] = resolvedStored;
        continue;
      }
      if (
        catalog?.authoritative &&
        catalogModels.length > 0 &&
        !knownIdsByEngine[engine.id]?.has(stored)
      ) {
        if (fallback !== stored) updates[engine.id] = fallback;
      }
    }
    if (Object.keys(updates).length > 0) void pinModels(updates);
  }, [
    engines,
    models,
    cliConfig,
    catalogs,
    wsKey,
    customModels,
    customModelsLoaded,
    cliConfigReady,
    catalogRefreshing,
    knownIdsByEngine,
    pinModels,
  ]);

  // Manual refresh from the flyout: re-read provider configs and re-probe the
  // catalogs. The probe effect skips engines already probed, so settings edits
  // otherwise only land after an app restart. Scope = the active workspace's
  // context plus every remote context already cached: all local workspaces
  // share one catalog, so refreshing any of them covers the rest, while each
  // remote (distro) workspace keeps its own and would otherwise stay stale.
  const refreshCatalogs = useCallback(async () => {
    // Local context first — probed with the active workspace when that one is
    // local, so the spinner lands in the bucket the picker reads — then every
    // cached remote context, each of which owns its own catalog.
    const targets = [
      context === "remote" ? "" : wsKey,
      ...Object.keys(contextByWs).filter((ws) => contextByWs[ws] === "remote"),
    ];
    // Collect every probe before awaiting: the requests must all be in flight
    // at once. (An await inside the building loops would serialize them.)
    const probes: Promise<void>[] = [];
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
    await Promise.all(probes);
  }, [engines, wsKey, context, applyCatalog, markPending, contextByWs]);

  const refresh = useCallback(async () => {
    const seq = ++catalogRefreshSeq.current;
    setCatalogRefreshing(true);
    try {
      await reloadConfig();
      await refreshCatalogs();
    } finally {
      if (seq === catalogRefreshSeq.current) setCatalogRefreshing(false);
    }
  }, [reloadConfig, refreshCatalogs]);

  // Settings edits mutate provider config and custom models outside this
  // tree. Re-read both and force fresh catalogs while pinning waits, so an
  // old config/catalog pair cannot overwrite the just-saved selection.
  useEffect(() => {
    const onChanged = () => {
      const seq = ++catalogRefreshSeq.current;
      setCatalogRefreshing(true);
      void reloadConfig();
      void refreshCatalogs().finally(() => {
        if (seq === catalogRefreshSeq.current) setCatalogRefreshing(false);
      });
    };
    window.addEventListener(CLI_CONFIG_CHANGED_EVENT, onChanged);
    return () => window.removeEventListener(CLI_CONFIG_CHANGED_EVENT, onChanged);
  }, [reloadConfig, refreshCatalogs]);

  return {
    catalogs,
    modelsByEngine,
    channelsByEngine,
    refresh,
    pendingEngines: pending,
  };
}
