//! Per-engine model catalog for the composer's model picker.
//!
//! Only the pi family (pi/omp) exposes a machine-readable catalog. Probe
//! chain, first success wins:
//!   1. `<bin> models --json` — richest shape (selector, display name,
//!      context window); omp-native, older pi may lack it.
//!   2. `<bin> --list-models --no-extensions` — fixed-width table
//!      `provider  model  ctx  max-out  thinking  images`; extensions slow
//!      the probe by ~10x (upstream evidence), so skip their boot.
//!   3. `<bin> --list-models` — bare retry for binaries that reject the flag.
//! Codex ships its catalog inside the binary: `codex debug models` renders
//! it as JSON (the picker's entries are the ones with `visibility: "list"`).
//! Fallback when the probe fails (old binary): the CLI's own config names
//! the active model — top-level `model = "…"` in $CODEX_HOME/config.toml.
//! Claude runs entirely on the CLI's own configuration: the catalog is
//! the built-in aliases `claude --model` resolves (the /model menu's
//! entries) in menu order; the configured default from ~/.claude/settings.json is named
//! in the "default" row's subtitle, and each alias names the concrete model
//! id the CLI binary's embedded registry resolves it to. Custom channels
//! are separate picker sources. The chat UI reads their saved whitelist or
//! fetches the selected legacy channel's endpoint through `fetch_provider_models`.
//! Kimi keeps its own
//! provider registry — `kimi provider list --json` is the authoritative
//! selector catalog (and, offline, the `[models.*]` tables in
//! $KIMI_CODE_HOME/config.toml — `kimi -m` takes aliases, not relay ids).
//! Grok's `-m` resolves `[model.<alias>]` sections (or
//! built-in names), never relay API ids, so its catalog is the `[model.*]`
//! tables in $GROK_HOME/config.toml with `[models].default` leading — the
//! same entries the CLI's own /model menu lists. The CLI-maintained
//! models_cache.json holds the relay's /v1/models ids, which `-m` cannot
//! resolve, so it is deliberately not a source. agy is `agy models` TSV
//! (`id<TAB>name`). OpenCode lists `provider/model` ids via `opencode
//! models` (ANSI table), with a generated fallback catalog when the probe
//! cannot run. Qoder has no list subcommand: its catalog only exists on the
//! ACP session/new result, so a temp-dir handshake probes it on demand and
//! caches the last success. Remaining engines are filled by the frontend
//! from the configured provider channels instead.

mod agy;
mod claude;
mod codebuddy;
mod codex;
mod grok;
mod kimi;
mod minimax;
mod opencode;
mod pi;
mod qoder;
mod wsl;

mod cache;
mod dsh;
mod probe;
mod toml_catalog;

pub(crate) use cache::invalidate_local_catalog;
use cache::{
    local_catalog_cache_key, resolve_local_catalog_with, LOCAL_CATALOG_FAILURE_COOLDOWN,
    LOCAL_CATALOG_TTL, PI_FAMILY_LOCAL_CATALOG_TTL,
};
use dsh::{dsh_catalog, dsh_probe};
pub(super) use dsh::{dsh_default, dsh_selector};
pub(super) use probe::{run_probe, run_probe_detailed, ProbeError};
use toml_catalog::parse_top_level_toml_string;
pub(super) use toml_catalog::{alias_table_catalog, config_toml_model, AliasFields};

/// Claude launch-time model resolution: picker alias → the custom id its
/// ANTHROPIC_DEFAULT_<FAMILY>_MODEL override maps to (pass-through when
/// unmapped), so the request carries the model the picker displayed even
/// when the CLI build skips its own env remap.
pub(crate) fn resolve_claude_launch_model(selector: &str) -> String {
    claude::resolve_launch_model(selector)
}

pub(crate) fn claude_comparison_model(
    selector: &str,
    bin: &str,
    channel_env: Option<&std::collections::HashMap<String, String>>,
    workspace: &std::path::Path,
    remote: bool,
) -> Option<String> {
    let path = if remote {
        None
    } else {
        super::resolve::find_cli_binary("claude", Some(bin))
    };
    claude::comparison_model(selector, path.as_deref(), channel_env, workspace, remote)
}

use serde::Serialize;
use std::future::Future;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineModel {
    /// Selector accepted by `--model` ("provider/model").
    pub id: String,
    /// Display name when the catalog carries one (JSON probe only).
    pub name: Option<String>,
    /// Secondary line under the name (e.g. "Custom Opus model"), mirroring
    /// the CLI's own /model menu descriptions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub provider: String,
    /// Context window parsed from the table ("131.1K" -> 131_100).
    pub context_window: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineCatalog {
    pub models: Vec<EngineModel>,
    /// True when `models` is exactly what the CLI's model flag resolves
    /// (config/registry/binary-derived). A stored pick outside it cannot
    /// run, so the frontend resets it to the leading entry.
    pub authoritative: bool,
    /// True when the catalog was produced for a remote workspace (WSL
    /// distro): the frontend must NOT merge local provider/custom models
    /// into it — only the distro CLI's own list is runnable there.
    #[serde(default)]
    pub remote: bool,
}

impl EngineCatalog {
    fn authoritative(models: Vec<EngineModel>) -> Self {
        Self {
            models,
            authoritative: true,
            remote: false,
        }
    }

    /// Catalog sourced from inside a remote workspace; even when empty it
    /// suppresses the frontend's local-config fallback.
    fn authoritative_remote(models: Vec<EngineModel>) -> Self {
        Self {
            models,
            authoritative: true,
            remote: true,
        }
    }
}

/// One local catalog probe outcome: `ttl: None` leaves the cache untouched
/// (a fallback catalog must not pin itself; the next call retries the CLI).
struct ProbedCatalog {
    catalog: EngineCatalog,
    ttl: Option<std::time::Duration>,
    from_probe: bool,
}

fn chat_catalog(mut catalog: EngineCatalog) -> EngineCatalog {
    catalog.models.retain(|model| crate::provider_models::is_chat_model_id(&model.id));
    catalog
}

/// Resolve saved bare IDs from older sessions using the host's provider groups.
pub(super) async fn dsh_model_selector(
    origin: &str,
    id: &str,
    provider: Option<&str>,
) -> Result<String, String> {
    if id.contains('/') {
        return Ok(id.to_string());
    }
    let catalog = chat_catalog(dsh::dsh_catalog_at(origin).await?);
    resolve_dsh_model_selector(&catalog, id, provider)
}

fn resolve_dsh_model_selector(
    catalog: &EngineCatalog,
    id: &str,
    provider: Option<&str>,
) -> Result<String, String> {
    let mut matches = catalog.models.iter().filter(|model| {
        model.id.split_once('/').is_some_and(|(_, name)| name == id)
    });
    let first = matches.next().ok_or_else(|| format!("model {id} not found in the DSH catalog"))?;
    if matches.clone().next().is_none() {
        return Ok(first.id.clone());
    }
    std::iter::once(first)
        .chain(matches)
        .find(|model| Some(model.provider.as_str()) == provider)
        .map(|model| model.id.clone())
        .ok_or_else(|| format!("model {id} matches multiple DSH providers; choose a provider/model"))
}

#[tauri::command]
pub async fn list_engine_models(
    state: tauri::State<'_, crate::AppState>,
    engine: String,
    workspace: Option<String>,
    force: Option<bool>,
) -> Result<EngineCatalog, String> {
    // 停用 (设置 → CLI 管理) gates the catalog too: every branch below either
    // runs the engine's CLI here or asks the distro to (`opencode models`,
    // `mcode acp`, …), and a user who turned the engine off must not see it
    // launched — the chat picker and the plugin agent catalog already hide
    // disabled engines, so no consumer needs this answer. Same contract as the
    // send path (config::ensure_engine_enabled).
    crate::config::ensure_engine_enabled(&engine)?;
    if let Some(transport) = workspace
        .as_deref()
        .and_then(|ws| crate::engine::wsl_transport::transport_for_workspace(&state.db, ws))
    {
        return Ok(chat_catalog(remote_catalog(&engine, &transport).await));
    }
    // Settings read + binary resolution touch the filesystem: keep them off
    // the async worker.
    let (bin_key, cache_key) = {
        let engine_for_bin = engine.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let settings = crate::settings::read_settings().unwrap_or_default();
            let bin = super::engine_bin(&settings, &engine_for_bin);
            let key = local_catalog_cache_key(&settings, &engine_for_bin, &bin);
            (bin, key)
        })
        .await
        .map_err(|e| format!("engine bin lookup failed: {e}"))?
    };
    resolve_local_catalog_with(&engine, &cache_key, force.unwrap_or(false), |last_good| {
        probe_local_catalog(&engine, &bin_key, last_good)
    })
    .await
    .map(chat_catalog)
}

// WSL 工作区:模型目录必须来自发行版内的 CLI(探针 bin),不是本机。
async fn remote_catalog(
    engine: &str,
    transport: &crate::engine::wsl_transport::WslTransport,
) -> EngineCatalog {
    match engine {
        "pi" | "omp" => wsl::pi_family_catalog_remote(engine, transport).await,
        "codex" => wsl::codex_catalog_remote(transport).await,
        "kimi" => wsl::kimi_catalog_remote(transport).await,
        "claude" => wsl::claude_catalog_remote(transport).await,
        // 其余引擎暂无远程 catalog 命令形态(grok/dsh/agy 等
        // 是本机推导):空目录 + remote 旗标,前端不掺本机配置 ——
        // 发行版里的 CLI 用自己配置里的默认模型。
        _ => EngineCatalog::authoritative_remote(Vec::new()),
    }
}

async fn probe_local_catalog(
    engine: &str,
    bin: &str,
    last_good: Option<EngineCatalog>,
) -> Result<ProbedCatalog, String> {
    // Non-pi engines cache only an authoritative/probed result for the base
    // TTL; a fallback catalog is returned uncached so the next call retries.
    let cached = |(catalog, cacheable): (EngineCatalog, bool)| ProbedCatalog {
        catalog,
        ttl: cacheable.then_some(LOCAL_CATALOG_TTL),
        from_probe: cacheable,
    };
    let authoritative = |catalog: EngineCatalog| {
        let cacheable = catalog.authoritative;
        cached((catalog, cacheable))
    };
    Ok(match engine {
        "codex" => cached(codex_catalog(bin).await),
        "kimi" => cached(kimi_catalog().await),
        "grok" => cached((grok_catalog(), true)),
        "claude" => cached((claude_catalog(), true)),
        // pi/omp invalidate on a models-file edit (config stamp), so a
        // probed catalog holds the long TTL; a failed or timed-out probe
        // is cached for a short cooldown so callers do not respawn the
        // CLI back-to-back while it is contended.
        "pi" | "omp" => {
            let (catalog, probed) = pi_family_catalog(engine, bin, last_good).await;
            ProbedCatalog {
                catalog,
                ttl: Some(if probed {
                    PI_FAMILY_LOCAL_CATALOG_TTL
                } else {
                    LOCAL_CATALOG_FAILURE_COOLDOWN
                }),
                from_probe: probed,
            }
        }
        "dsh" => dsh_probe(dsh_catalog().await?),
        "agy" => authoritative(agy_catalog().await),
        "opencode" => cached(opencode_catalog().await),
        "qoder" => cached((qoder_catalog("qoder").await?, true)),
        "qoder-cn" => cached((qoder_catalog("qoder-cn").await?, true)),
        // MiniMax's catalog comes from a live `mcode acp` probe (the /model
        // menu only exists on the session handshake), cached last-success;
        // a failed probe falls back to the static stock list.
        "minimax" => authoritative(minimax::minimax_catalog(bin).await),
        "codebuddy" => authoritative(codebuddy::codebuddy_catalog(bin).await),
        // Unknown engine: no CLI-sourced catalog — the frontend fills the
        // picker from the configured provider channels.
        _ => cached((EngineCatalog::authoritative(Vec::new()), false)),
    })
}

async fn agy_catalog() -> EngineCatalog {
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = super::engine_bin(&settings, "agy");
    agy::agy_catalog(&bin).await
}

async fn opencode_catalog() -> (EngineCatalog, bool) {
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = super::engine_bin(&settings, "opencode");
    opencode::opencode_catalog(&bin).await
}

async fn qoder_catalog(engine: &'static str) -> Result<EngineCatalog, String> {
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = super::engine_bin(&settings, engine);
    qoder::qoder_catalog(engine, &bin).await
}

async fn codex_catalog(bin: &str) -> (EngineCatalog, bool) {
    if let Ok(mut models) = codex::run_codex_debug_models(bin).await {
        if !models.is_empty() {
            let configured = codex::codex_config_model();
            // The explicit CLI setting overrides its catalog default (e.g.
            // a configured 1M window). max_context_window alone is capability,
            // not the window this request actually uses.
            if let Some(window) = configured.as_ref().and_then(|model| model.context_window) {
                for model in &mut models {
                    model.context_window = Some(window);
                }
            }
            return (
                EngineCatalog::authoritative(with_default_first(models, configured)),
                true,
            );
        }
    }
    (
        EngineCatalog::authoritative(codex::codex_config_model().into_iter().collect()),
        false,
    )
}

async fn kimi_catalog() -> (EngineCatalog, bool) {
    // The CLI's own registry is ground truth for `-m` aliases; the
    // config's [models.*] tables are the offline equivalent (same alias
    // semantics), then the CLI's configured default as a single-entry
    // fallback. No relay probe: `kimi -m` takes aliases, not raw API ids.
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = super::engine_bin(&settings, "kimi");
    if let Ok(models) = kimi::run_kimi_provider_list(&bin).await {
        if !models.is_empty() {
            return (
                EngineCatalog::authoritative(with_default_first(
                    models,
                    kimi::kimi_default_model(),
                )),
                true,
            );
        }
    }
    let local = kimi::kimi_local_models();
    if !local.is_empty() {
        return (EngineCatalog::authoritative(local), false);
    }
    (
        EngineCatalog::authoritative(kimi::kimi_default_model().into_iter().collect()),
        false,
    )
}

fn grok_catalog() -> EngineCatalog {
    // No provider-channel probe here: `grok -m` resolves
    // `[model.<alias>]` sections or built-in names only, so relay API ids
    // would list entries the CLI cannot run. The frontend already merges
    // the app channel's configured model into the picker.
    EngineCatalog::authoritative(grok::grok_local_models())
}

fn claude_catalog() -> EngineCatalog {
    // CLI-sourced, and every entry is something `claude --model`
    // resolves — authoritative, so the frontend resets stale stored
    // picks (e.g. leftovers from the removed channel probe). The binary
    // path feeds the embedded-registry read (alias → concrete model id).
    let settings = crate::settings::read_settings().unwrap_or_default();
    let bin = super::engine_bin(&settings, "claude");
    let bin_path = super::resolve::find_cli_binary("claude", Some(&bin));
    EngineCatalog::authoritative(claude::claude_models(bin_path.as_deref()))
}

enum PiCatalogStage {
    ModelsJson,
    ListModelsNoExtensions,
    ListModelsBare,
}

async fn pi_family_catalog_with<F, Fut>(
    configured: Vec<EngineModel>,
    last_good: Option<EngineCatalog>,
    mut run_stage: F,
) -> (EngineCatalog, bool)
where
    F: FnMut(PiCatalogStage) -> Fut,
    Fut: Future<Output = Result<Vec<EngineModel>, ProbeError>>,
{
    // Fresh binaries skip extension boot; old ones fall back to a bare run.
    for stage in [
        PiCatalogStage::ModelsJson,
        PiCatalogStage::ListModelsNoExtensions,
        PiCatalogStage::ListModelsBare,
    ] {
        match run_stage(stage).await {
            Ok(models) if !models.is_empty() => {
                return (
                    EngineCatalog::authoritative(pi::merge_configured_models(models, configured)),
                    true,
                );
            }
            // A timeout means the binary is slow/contended (e.g. cold startup or
            // SQLite lock wait), NOT that it lacks the subcommand. Chaining two
            // more `--list-models` spawns immediately would triple the storm.
            // The configured-only list is not everything the CLI can run, so it
            // must not reset the user's saved pick (authoritative = false).
            Err(ProbeError::Timeout(_)) => {
                return (
                    last_good.unwrap_or(EngineCatalog {
                        authoritative: false,
                        ..EngineCatalog::authoritative(configured)
                    }),
                    false,
                );
            }
            Ok(_) | Err(ProbeError::Failed(_)) => {}
        }
    }
    // A missing/broken CLI is not an error here: the picker falls back to
    // provider-config models.
    (
        last_good.unwrap_or_else(|| EngineCatalog::authoritative(configured)),
        false,
    )
}

async fn pi_family_catalog(
    engine: &str,
    bin: &str,
    last_good: Option<EngineCatalog>,
) -> (EngineCatalog, bool) {
    let configured = pi::configured_models(engine).unwrap_or_default();
    pi_family_catalog_with(configured, last_good, |stage| async move {
        match stage {
            PiCatalogStage::ModelsJson => pi::run_models_json(bin).await,
            PiCatalogStage::ListModelsNoExtensions => {
                pi::run_list_models(bin, &["--no-extensions"]).await
            }
            PiCatalogStage::ListModelsBare => pi::run_list_models(bin, &[]).await,
        }
    })
    .await
}

/// Move the entry matching `default` to the front (in-place no-op when the
/// default is unknown or unlisted).
pub(super) fn promote_default(models: &mut Vec<EngineModel>, default: Option<&str>) {
    if let Some(default) = default {
        if let Some(index) = models.iter().position(|m| m.id == default) {
            let entry = models.remove(index);
            models.insert(0, entry);
        }
    }
}

/// The frontend auto-selects the first catalog entry when the user has no
/// stored pick, so the CLI's effective default leads: moved to the front
/// when already listed, prepended when the catalog doesn't name it.
pub(super) fn with_default_first(
    models: Vec<EngineModel>,
    default: Option<EngineModel>,
) -> Vec<EngineModel> {
    let Some(default) = default else {
        return models;
    };
    let mut models = models;
    match models.iter().position(|m| m.id == default.id) {
        Some(0) => models,
        Some(i) => {
            let entry = models.remove(i);
            models.insert(0, entry);
            models
        }
        None => {
            models.insert(0, default);
            models
        }
    }
}

#[cfg(test)]
mod tests;
