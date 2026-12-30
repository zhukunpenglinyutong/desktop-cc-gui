use super::*;

pub fn engine_by_id(id: &str) -> Option<Box<dyn Engine>> {
    match id {
        "claude" => Some(Box::new(claude::ClaudeEngine::new())),
        "kimi" => Some(Box::new(kimi::KimiEngine)),
        "minimax" => Some(Box::new(minimax::MiniMaxEngine)),
        "codebuddy" => Some(Box::new(codebuddy::CodeBuddyEngine::new())),
        "grok" => Some(Box::new(grok::GrokEngine)),
        "codex" => Some(Box::new(codex::CodexEngine)),
        "pi" => Some(Box::new(pi_family::pi())),
        "omp" => Some(Box::new(pi_family::omp())),
        "dsh" => Some(Box::new(dsh::DshEngine)),
        "agy" => Some(Box::new(agy::AgyEngine)),
        "opencode" => Some(Box::new(opencode::OpenCodeEngine)),
        "qoder" => Some(Box::new(qoder::QoderEngine::new(
            qoder::QoderDistribution::Global,
        ))),
        "qoder-cn" => Some(Box::new(qoder::QoderEngine::new(
            qoder::QoderDistribution::Cn,
        ))),
        _ => None,
    }
}
/// Engine home dir: `$ENV_KEY` (with `~` expansion, as the CLIs resolve it)
/// when set and non-empty, else `~/<default_dir>`.
pub(crate) fn engine_home(env_key: Option<&str>, default_dir: &str) -> PathBuf {
    if let Some(key) = env_key {
        if let Some(value) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let text = value.to_string_lossy();
            if let Ok(expanded) = crate::open_app::expand_user_path(&text) {
                return expanded;
            }
            return PathBuf::from(value);
        }
    }
    fallback_home().join(default_dir)
}
/// Codex config/session home. Settings override wins in production so CLI
/// 管理's directory is what history, official config, and `codex exec` all
/// read — not a leftover `~/.codex` default. Tests keep using `CODEX_HOME`
/// / `HOME/.codex` so HomeGuard scratch dirs stay isolated.
pub(crate) fn codex_home() -> PathBuf {
    #[cfg(not(test))]
    if let Some(path) = settings_codex_home() {
        return path;
    }
    engine_home(Some("CODEX_HOME"), ".codex")
}
#[cfg(not(test))]
fn settings_codex_home() -> Option<PathBuf> {
    let custom = crate::settings::read_settings().ok()?.codex_home?;
    let trimmed = custom.trim();
    if trimmed.is_empty() {
        return None;
    }
    crate::open_app::expand_user_path(trimmed).ok()
}
/// Home dir for the default engine path. Production uses `dirs` (Known
/// Folder API on Windows); tests steer the fallback through HOME /
/// USERPROFILE env instead, because `dirs` ignores env on Windows and would
/// scan the real profile.
fn fallback_home() -> PathBuf {
    #[cfg(test)]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home);
        }
        #[cfg(windows)]
        if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return PathBuf::from(profile);
        }
    }
    dirs::home_dir().unwrap_or_default()
}
fn codex_bin_from_home(settings: &crate::settings::AppSettings) -> Option<String> {
    let home = settings.codex_home.as_deref()?.trim();
    if home.is_empty() {
        return None;
    }
    let expanded = crate::open_app::expand_user_path(home).ok()?;
    let candidate = resolve::upgrade_executable_variant(expanded.join("bin").join("codex"));
    candidate
        .is_file()
        .then(|| resolve::resolve_launchable_cli_binary(&candidate.to_string_lossy()))
}
/// The path the user configured, if it is usable. List and launch must agree
/// even when a saved path disappeared in an upgrade.
pub(super) fn configured_engine_bin(
    settings: &crate::settings::AppSettings,
    engine_id: &str,
) -> Option<String> {
    if let Some(custom) = settings
        .bin_override(engine_id)
        .filter(|s| !s.trim().is_empty())
    {
        // Revalidate on read: settings may be edited outside the app.
        match crate::settings::validate_bin_override(custom) {
            Ok(path) => {
                return Some(resolve::resolve_launchable_cli_binary(
                    &path.to_string_lossy(),
                ))
            }
            Err(reason) => {
                eprintln!("[engine] ignoring invalid {engine_id} bin override: {reason}")
            }
        }
    }
    if engine_id == "codex" {
        return codex_bin_from_home(settings);
    }
    None
}

pub(crate) fn engine_bin(settings: &crate::settings::AppSettings, engine_id: &str) -> String {
    engine_bin_or_cancel(settings, engine_id, None)
        .unwrap_or_else(|_| cli_binary_name(engine_id).to_owned())
}

/// [`engine_bin`] for a send: `cancel` ends a wait for the CLI search.
pub(super) fn engine_bin_or_cancel(
    settings: &crate::settings::AppSettings,
    engine_id: &str,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<String, resolve::Cancelled> {
    if let Some(configured) = configured_engine_bin(settings, engine_id) {
        return Ok(configured);
    }
    let name = cli_binary_name(engine_id);
    Ok(resolve::find_cli_binary_or_cancel(name, cancel)?
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_owned()))
}
pub(super) fn list_engines_blocking() -> Vec<EngineInfo> {
    let settings = crate::settings::read_settings().unwrap_or_default();
    let config = crate::config::read_config().unwrap_or_default();
    // Startup waits for this list, so a long link scan is not waited out: a CLI
    // reported as `Searching` is settled by SEARCH_PATHS_CHANGED_EVENT.
    let detect = resolve::cli_detector();
    crate::config::ENGINES
        .iter()
        .map(|id| {
            let engine = engine_by_id(id).expect("known engine");
            let detection = match configured_engine_bin(&settings, id) {
                Some(_) => resolve::CliDetection::Found,
                None => detect(cli_binary_name(id)),
            };
            EngineInfo {
                id: id.to_string(),
                available: detection == resolve::CliDetection::Found,
                detection,
                enabled: config.section(id).and_then(|s| s.current.as_deref())
                    != Some(crate::config::DISABLED_PROVIDER_ID),
                supports_images: engine.supports_images(),
                supports_computer_use: engine.supports_computer_use(),
                supports_memory: engine.supports_memory(),
                supports_effort: engine.supports_effort(),
                supports_tool_constraints: engine.supports_tool_constraints(),
                permissions: engine
                    .supported_permissions()
                    .iter()
                    .map(|m| m.to_string())
                    .collect(),
                plan: engine.plan_approval(),
            }
        })
        .collect()
}
