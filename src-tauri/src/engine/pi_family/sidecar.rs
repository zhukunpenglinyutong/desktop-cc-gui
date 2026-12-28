use super::*;

/// A sidecar untouched this long belongs to no live run: the extension
/// appends on every provider response, and the reader removes the file when
/// the run settles. Leftovers come from runs the reader never settled (app
/// quit mid-turn, crash).
const SERVED_MODELS_STALE_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

fn served_models_dir() -> std::path::PathBuf {
    crate::paths::app_home().join("served-models")
}

/// Sidecar path for one run's provider-reported served models.
pub(crate) fn served_models_path(run_id: &str) -> std::path::PathBuf {
    served_models_dir().join(format!("{run_id}.tsv"))
}

/// Whether this launch loads the ask bridge extension, which is what writes
/// the served-model sidecar. Read-only pi runs pass `--no-extensions`, and an
/// omp plan request runs over ACP without it.
pub(crate) fn loads_served_model_bridge(engine: &str, req: &SendRequest) -> bool {
    match engine {
        "omp" => !acp_plan_requested(req),
        "pi" => req.allowed_tools.is_none() && !req.no_tools,
        _ => false,
    }
}

/// Fresh sidecar path for a run: the directory exists, no stale file sits at
/// the path, and leftovers from unsettled runs are swept once per process.
/// `None` when the directory cannot be created — the run then reports no
/// served model instead of pointing the extension at an unwritable path.
pub(crate) fn prepare_served_models_file(run_id: &str) -> Option<std::path::PathBuf> {
    static SWEEP: std::sync::Once = std::sync::Once::new();
    let dir = served_models_dir();
    std::fs::create_dir_all(&dir).ok()?;
    SWEEP.call_once(|| sweep_stale_served_models(&dir, SERVED_MODELS_STALE_AFTER));
    let path = served_models_path(run_id);
    let _ = std::fs::remove_file(&path);
    Some(path)
}

pub(super) fn sweep_stale_served_models(dir: &std::path::Path, stale_after: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("tsv") {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= stale_after);
        if stale {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Last `responseId<TAB>model` row for `response_id`. The extension may append
/// retries/subagent calls to the same file; the newest matching row wins.
pub(super) fn parse_served_model_sidecar(text: &str, response_id: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let (id, model) = line.split_once('\t')?;
        (id == response_id && !model.trim().is_empty()).then(|| model.trim().to_string())
    })
}

/// Only a row keyed by this message's own response id is evidence. A message
/// without one (user, tool result, a failed call) adopts nothing: omp's
/// background calls (session title and the like) go through the same
/// observed `fetch`, so a lone row need not belong to this turn.
pub(super) fn served_model_from_sidecar(
    sidecar: Option<&std::path::Path>,
    response_id: Option<&str>,
) -> Option<String> {
    let (sidecar, response_id) = (sidecar?, response_id?);
    let text = std::fs::read_to_string(sidecar).ok()?;
    parse_served_model_sidecar(&text, response_id)
}
