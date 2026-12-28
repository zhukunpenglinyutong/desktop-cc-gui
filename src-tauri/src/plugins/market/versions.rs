use super::{semver_triple, PluginRecord, PluginUpdate};
use std::collections::HashMap;
use std::path::Path;
/// Pure semver comparison: which `installed` (id → current version) rows
/// have a newer version in the index. Unparseable versions never update.
pub(crate) fn compute_updates<'a>(
    entries: impl Iterator<Item = (&'a str, &'a str)>,
    installed: impl Iterator<Item = (String, String)>,
) -> Vec<PluginUpdate> {
    let latest: HashMap<&str, &str> = entries.collect();
    let mut updates = Vec::new();
    for (id, current) in installed {
        let Some(&latest_version) = latest.get(id.as_str()) else {
            continue;
        };
        let (Some(current_triple), Some(latest_triple)) =
            (semver_triple(&current), semver_triple(latest_version))
        else {
            continue;
        };
        if latest_triple > current_triple {
            updates.push(PluginUpdate {
                id,
                current_version: current,
                latest_version: latest_version.to_string(),
            });
        }
    }
    updates.sort_by(|a, b| a.id.cmp(&b.id));
    updates
}

/// Installed plugins eligible for update hints, with their *on-disk*
/// manifest versions (the record version lags until the first list merge —
/// info_for is the honest read). Local installs join marketplace ones: a
/// plugin cloned and side-loaded under an indexed id should still hear about
/// updates, and accepting one replaces the bits through the same verified
/// transaction. builtin/ai sources never join — they have no upstream.
pub(super) fn installed_updatable_versions(
    plugins_dir: &Path,
    records: &HashMap<String, PluginRecord>,
) -> Vec<(String, String)> {
    let mut versions: Vec<(String, String)> = records
        .iter()
        .filter(|(_, record)| record.source == "marketplace" || record.source == "local")
        .map(|(id, record)| {
            let info = crate::plugins::fs::info_for(plugins_dir, id, record);
            (id.clone(), info.version)
        })
        .collect();
    versions.sort();
    versions
}

#[cfg(test)]
mod tests;
