use parking_lot::Mutex;
use std::collections::HashMap;
#[cfg(windows)]
use std::sync::Arc;
use std::sync::LazyLock;

// ── lifecycle-tracked children ──────────────────────────────────────────────

/// How a spawned child relates to the host's lifetime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lifecycle {
    /// Fire-and-forget: the handle is dropped and the process outlives the
    /// host. The default, and the only behavior detached services may rely
    /// on (see module docs).
    Detached,
    /// Host-managed: the handle is registered under the plugin id and killed
    /// on disable/uninstall/plugin_exec_kill/app exit.
    Plugin,
}

pub(super) fn parse_lifecycle(
    plugin_id: &str,
    lifecycle: Option<&str>,
) -> Result<Lifecycle, String> {
    match lifecycle {
        None | Some("detached") => Ok(Lifecycle::Detached),
        Some("plugin") => Ok(Lifecycle::Plugin),
        Some(other) => Err(format!(
            "{plugin_id}: invalid lifecycle {other:?} (expected \"detached\" or \"plugin\")"
        )),
    }
}

/// Child handles from `plugin_exec_spawn` with `lifecycle: "plugin"`, keyed
/// by plugin id. Detached spawns never land here. Only children a plugin
/// spawned itself are reachable through its id, so no entry in this map can
/// ever be used to kill another plugin's (or the host's) processes.
struct TrackedChild {
    child: tokio::process::Child,
    /// Kill-on-close job guard (Windows): dropping the entry closes the job
    /// and the kernel sweeps grandchildren the start_kill tree walk missed.
    #[cfg(windows)]
    _tree_guard: Option<Arc<crate::engine::job::KillOnCloseJob>>,
}

static TRACKED_CHILDREN: LazyLock<Mutex<HashMap<String, Vec<TrackedChild>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn tracked_children() -> &'static Mutex<HashMap<String, Vec<TrackedChild>>> {
    &TRACKED_CHILDREN
}

pub(crate) fn register_tracked_child(plugin_id: &str, child: tokio::process::Child) {
    #[cfg(windows)]
    let tree_guard = crate::engine::job::assign_kill_on_close(&child);
    let mut registry = tracked_children().lock();
    let children = registry.entry(plugin_id.to_string()).or_default();
    // Prune dead handles before pushing: a plugin that respawns a child in
    // a loop would otherwise accumulate one entry per spawn until an
    // explicit kill/disable/uninstall/exit. try_wait reaps the zombie as a
    // side effect; an error means the handle can no longer be waited on, so
    // treat it as exited too. Pruning drops the entry — its job guard then
    // sweeps any orphaned grandchildren of that dead child.
    children.retain_mut(|entry| matches!(entry.child.try_wait(), Ok(None)));
    children.push(TrackedChild {
        child,
        #[cfg(windows)]
        _tree_guard: tree_guard,
    });
}

/// Remove every tracked child of `plugin_id` and SIGKILL each one, returning
/// how many were signalled. Uses start_kill (synchronous), so the same
/// helper serves the async plugin_exec_kill command and the sync
/// disable/uninstall/exit hooks; the tokio runtime reaps the orphans. Same
/// SIGKILL semantics as plugin_exec_run's kill_on_drop.
pub(crate) fn kill_tracked_children(plugin_id: &str) -> usize {
    let children = tracked_children()
        .lock()
        .remove(plugin_id)
        .unwrap_or_default();
    let killed = children.len();
    for mut entry in children {
        let _ = entry.child.start_kill();
        // Entry drops here: on Windows its job guard sweeps the whole tree.
    }
    killed
}

/// SIGKILL every tracked child of every plugin. Called from the lib.rs
/// window-destroyed hook so `lifecycle: "plugin"` services don't outlive
/// the host.
pub(crate) fn kill_all_tracked_children() {
    let mut registry = tracked_children().lock();
    for (_, children) in registry.drain() {
        for mut entry in children {
            let _ = entry.child.start_kill();
        }
    }
}

/// Test-only stand-in for a plugin-spawned service: a process that stays
/// alive until killed.
#[cfg(test)]
pub(crate) fn spawn_test_sleeper() -> tokio::process::Child {
    #[cfg(unix)]
    let mut command = {
        let mut command = tokio::process::Command::new("sleep");
        command.arg("60");
        command
    };
    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new("cmd");
        command.args(["/c", "ping", "-n", "60", "127.0.0.1"]);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("sleeper spawn")
}

#[cfg(test)]
mod tests;
