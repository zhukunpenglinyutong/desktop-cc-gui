use super::*;
use crate::slash_commands::{merge_catalog, SlashCommandEntry, SlashEntryKind};

struct Fixture {
    db: crate::db::Db,
    root: PathBuf,
    catalog: Arc<Catalog>,
}

impl Fixture {
    fn new() -> Self {
        let home = std::env::temp_dir().join(format!("slash-{}", uuid::Uuid::new_v4()));
        let ws = home.join("中文 📁");
        fs::create_dir_all(&ws).unwrap();
        let db = crate::db::Db::open_at(&home.join("app.db")).unwrap();
        let root = ws.canonicalize().unwrap();
        let path = root.to_str().unwrap();
        db.0.lock()
            .execute(
                "INSERT INTO workspaces(id,path,name) VALUES('w',?1,'test')",
                [path],
            )
            .unwrap();
        let catalog = open(&db, path, &root).unwrap();
        Self { db, root, catalog }
    }

    fn cold(&self) -> Arc<Catalog> {
        self.catalog.persist();
        CATALOGS.lock().remove(&self.catalog.path);
        open(&self.db, self.root.to_str().unwrap(), &self.root).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        forget(&self.db, "w");
        let _ = fs::remove_dir_all(self.root.parent().unwrap());
    }
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| name.to_string()).collect()
}
fn kinds(entries: &[SlashCommandEntry]) -> Vec<(&str, SlashEntryKind)> {
    entries.iter().map(|e| (e.name.as_str(), e.kind)).collect()
}

#[test]
fn advertised_snapshot_matches_the_canonical_workspace_root() {
    let f = Fixture::new();
    let alias = f.root.join(".");
    let normalized = crate::files::canonicalize_lenient(&alias).unwrap();
    let catalog = open(&f.db, alias.to_str().unwrap(), &normalized).unwrap();
    catalog.record(names(&["loop"]));
    assert_eq!(f.catalog.names(), ["loop"]);
}

#[test]
fn restores_persisted_names_on_cold_start() {
    let f = Fixture::new();
    let persisted = names(&["loop", "compact", "mempalace:search"]);
    f.catalog.record(persisted.clone());
    let restored = f.cold().names();
    assert_eq!(restored, persisted);
    let merged = merge_catalog(Vec::new(), Vec::new(), restored);
    assert_eq!(
        kinds(&merged),
        vec![
            ("compact", SlashEntryKind::Cli),
            ("loop", SlashEntryKind::Cli),
            ("mempalace:search", SlashEntryKind::Cli),
        ]
    );
}

#[test]
fn damaged_snapshot_files_degrade_to_no_restore() {
    let f = Fixture::new();
    let path = &f.catalog.path;
    let key = &f.catalog.identity;
    assert!(f.catalog.names().is_empty());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for bad in [
        "{not json".into(),String::new(),
        serde_json::json!({"version": 99,"workspace":key,"commands":["loop"]}).to_string(),
        serde_json::json!({"version": SNAPSHOT_VERSION,"workspace":"other","commands":["loop"]}).to_string(),
        serde_json::json!({"version": SNAPSHOT_VERSION,"workspace":key,"commands":vec!["x"; MAX_NAMES+1]}).to_string(),
    ] {
        fs::write(path,bad).unwrap();
        assert!(f.catalog.names().is_empty());
    }
    let mut large = serde_json::to_string(&SnapshotFile {
        version: SNAPSHOT_VERSION,
        workspace: key.clone(),
        commands: names(&["loop"]),
    })
    .unwrap();
    large.push_str(&" ".repeat(MAX_BYTES as usize));
    fs::write(path, large).unwrap();
    assert!(f.catalog.names().is_empty());
}

#[cfg(unix)]
#[test]
fn skips_fifo_and_symlink_snapshots() {
    use std::os::unix::ffi::OsStrExt;
    let f = Fixture::new();
    let path = &f.catalog.path;
    let target = path.with_extension("other");
    store(&target, &f.catalog.identity, &names(&["loop"])).unwrap();
    std::os::unix::fs::symlink(&target, path).unwrap();
    assert!(f.catalog.names().is_empty());
    fs::remove_file(path).unwrap();
    let fifo = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: NUL-terminated private test path, valid for this call.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    assert!(f.catalog.names().is_empty());
    f.catalog.record(names(&["compact"]));
    assert_eq!(f.cold().names(), ["compact"]);
}

#[test]
fn unchanged_snapshot_is_not_rewritten() {
    let f = Fixture::new();
    let path = &f.catalog.path;
    let key = &f.catalog.identity;
    let first = names(&["loop"]);
    assert!(store(path, key, &first).unwrap());
    let written = fs::read(path).unwrap();
    assert!(!store(path, key, &first).unwrap());
    assert_eq!(fs::read(path).unwrap(), written);
    assert!(store(path, key, &names(&["compact", "loop"])).unwrap());
    assert_eq!(read(path, key).unwrap(), ["compact", "loop"]);
}

#[test]
fn disk_entries_win_over_restored_names_and_dedupe() {
    let f = Fixture::new();
    f.catalog.record(names(&[
        "loop",
        "LOOP",
        "bad name",
        "  ",
        "mempalace:search",
    ]));
    let local = SlashCommandEntry {
        name: "loop".into(),
        description: None,
        argument_hint: None,
        source: "workspace".into(),
        kind: SlashEntryKind::Command,
    };
    let merged = merge_catalog(vec![vec![local]], Vec::new(), f.cold().names());
    assert_eq!(
        kinds(&merged),
        vec![
            ("loop", SlashEntryKind::Command),
            ("mempalace:search", SlashEntryKind::Cli)
        ]
    );
    assert_eq!(merged[0].source, "workspace");
}

#[test]
fn session_init_persists_names_per_workspace() {
    let f = Fixture::new();
    let second = f.root.join("second");
    fs::create_dir(&second).unwrap();
    let path = second.to_str().unwrap();
    f.db.0
        .lock()
        .execute(
            "INSERT INTO workspaces(id,path,name) VALUES('w2',?1,'other')",
            [path],
        )
        .unwrap();
    let other = open(&f.db, path, &second).unwrap();
    f.catalog
        .record(names(&["loop", "superpowers:brainstorming"]));
    other.record(names(&["compact"]));
    other.persist();
    assert_eq!(f.cold().names(), ["loop", "superpowers:brainstorming"]);
    assert_eq!(read(&other.path, &other.identity).unwrap(), ["compact"]);
    forget(&f.db, "w2");
}

#[test]
fn restore_must_not_replace_fresh_init_even_on_a_read_miss() {
    let f = Fixture::new();
    store(&f.catalog.path, &f.catalog.identity, &names(&["old"])).unwrap();
    let old = read(&f.catalog.path, &f.catalog.identity);
    assert_eq!(old.as_deref().unwrap(), ["old"]);
    f.catalog.record(names(&["new"]));
    assert_eq!(f.catalog.finish_restore(old), ["new"]);
    assert_eq!(f.catalog.finish_restore(None), ["new"]);
    assert_eq!(f.catalog.names(), ["new"]);
    assert_eq!(f.cold().names(), ["new"]);
}

#[test]
fn latest_init_and_explicit_empty_list_survive_restart() {
    let f = Fixture::new();
    let io = f.catalog.io.lock();
    f.catalog.record(names(&["A"]));
    f.catalog.record(names(&["B"]));
    assert_eq!(f.catalog.names(), ["B"]);
    drop(io);
    let cold = f.cold();
    assert_eq!(cold.names(), ["B"]);
    cold.record(vec![]);
    cold.persist();
    assert!(cold.names().is_empty());
    assert_eq!(read(&cold.path, &cold.identity), Some(vec![]));
    assert!(f.cold().names().is_empty());
}

#[test]
fn retry_after_disk_recovers() {
    let f = Fixture::new();
    let dir = f.catalog.path.parent().unwrap();
    f.catalog.record(names(&["disabled"]));
    f.catalog.persist();
    let saved = dir.with_extension("saved");
    fs::rename(dir, &saved).unwrap();
    fs::write(dir, "temporarily blocked").unwrap();
    f.catalog.record(names(&["active"]));
    f.catalog.persist();
    assert_eq!(f.catalog.names(), ["active"]);
    assert!(!f.catalog.state.lock().saved);
    fs::remove_file(dir).unwrap();
    fs::rename(saved, dir).unwrap();
    f.catalog.record(names(&["active"]));
    assert_eq!(f.cold().names(), ["active"]);
}

#[test]
fn replacing_the_directory_rejects_old_snapshots_and_late_inits() {
    let f = Fixture::new();
    let path = f.root.to_str().unwrap();
    f.catalog.record(names(&["old"]));
    f.catalog.persist();
    fs::rename(&f.root, f.root.with_extension("old")).unwrap();
    fs::create_dir(&f.root).unwrap();
    let replacement = open(&f.db, path, &f.root).unwrap();
    assert!(replacement.names().is_empty());
    replacement.record(names(&["new"]));
    replacement.persist();
    f.catalog.record(names(&["late"]));
    f.catalog.persist();
    assert_eq!(f.cold().names(), ["new"]);
}
