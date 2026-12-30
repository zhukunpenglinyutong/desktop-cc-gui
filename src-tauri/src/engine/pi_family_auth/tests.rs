use super::*;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ccgui-pi-family-auth-test-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn unsupported_engine_is_rejected_even_with_an_agent_directory_override() {
    assert!(agent_dir_from("unknown", Some("fixture".into()))
        .unwrap_err()
        .contains("PI_FAMILY_AUTH_ENGINE"));
}

#[test]
fn write_failure_does_not_leave_private_temporary_files() {
    let dir = temp_dir("failed-write");
    let path = dir.join("models.json");
    std::fs::create_dir(&path).unwrap();
    assert!(write_models_config(&dir, "pi", "{}").is_err());
    assert!(path.is_dir());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

mod models;
mod omp_store;
mod pi_store;
