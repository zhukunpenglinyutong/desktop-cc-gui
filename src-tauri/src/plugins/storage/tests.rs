use std::path::{Path, PathBuf};

use super::*;
use crate::plugins::test_support::Scratch;

fn enabled_state(path: &Path, id: &str) {
    let mut state = crate::plugins::state::PluginsState::default();
    let mut record = crate::plugins::state::PluginRecord::fresh("test", 1);
    record.permissions = vec!["plugin.storage".into()];
    state.plugins.insert(id.into(), record);
    crate::plugins::state::write_state(path, &state).unwrap();
}

fn roots(scratch: &Scratch) -> StorageRoots {
    StorageRoots {
        data: scratch.path("data"),
        program: scratch.path("program"),
    }
}

mod documents;
mod migration;
mod paths;
