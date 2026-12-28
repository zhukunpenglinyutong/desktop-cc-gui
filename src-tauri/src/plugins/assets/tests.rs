use super::*;
use crate::plugins::test_support::{create_dir_link, Scratch};
use std::path::PathBuf;

pub(super) fn fixture(scratch: &Scratch) -> PathBuf {
    let path = scratch.path("plugins.json");
    let mut state = state::PluginsState::default();
    for id in ["vendor.one", "vendor.two"] {
        let mut record = state::PluginRecord::fresh("test", 1);
        record.permissions = vec![
            "assets:bundle".into(),
            "assets:directory".into(),
            "plugin.storage".into(),
        ];
        state.plugins.insert(id.into(), record);
    }
    state::write_state(&path, &state).unwrap();
    path
}

use super::local::MAX_LOCAL_ASSET_BYTES;
#[cfg(windows)]
use super::reveal::reveal_prefix_matches;
use std::fs;
#[test]
fn file_grants_return_parent_and_basename_and_allow_sibling_assets() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let root = scratch.path("models");
    fs::create_dir_all(root.join("textures")).unwrap();
    fs::write(root.join("avatar.model3.json"), b"model").unwrap();
    fs::write(root.join("other.model3.json"), b"other").unwrap();
    fs::write(root.join("textures/atlas.png"), [0, 255, 128, 13, 10]).unwrap();

    let grant = grant_file_at(&state_path, "vendor.one", &root.join("avatar.model3.json")).unwrap();
    assert_eq!(Path::new(&grant.path), dunce::canonicalize(&root).unwrap());
    assert_eq!(grant.relative_path, "avatar.model3.json");
    let other = grant_file_at(&state_path, "vendor.one", &root.join("other.model3.json")).unwrap();
    assert_eq!(other.grant_id, grant.grant_id);
    assert_eq!(other.relative_path, "other.model3.json");
    assert_eq!(
        grant_directory_at(&state_path, "vendor.one", &root)
            .unwrap()
            .grant_id,
        grant.grant_id
    );
    assert_eq!(
        list_directories_at(&state_path, "vendor.one")
            .unwrap()
            .len(),
        1
    );
    for (relative, expected) in [
        (grant.relative_path.as_str(), b"model".as_slice()),
        ("textures/atlas.png", [0, 255, 128, 13, 10].as_slice()),
    ] {
        let source = AssetSource::Directory {
            grant_id: grant.grant_id.clone(),
            relative: relative.into(),
        };
        assert_eq!(
            read_local_at(
                &state_path,
                &scratch.path("plugins"),
                None,
                "vendor.one",
                &source
            )
            .unwrap()
            .body,
            expected
        );
    }
}

#[test]
fn file_grants_are_plugin_scoped_and_revocable() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let file = scratch.path("avatar.model3.json");
    fs::write(&file, b"model").unwrap();
    let grant = grant_file_at(&state_path, "vendor.one", &file).unwrap();
    let source = AssetSource::Directory {
        grant_id: grant.grant_id.clone(),
        relative: grant.relative_path,
    };
    assert_eq!(
        read_local_at(
            &state_path,
            &scratch.path("plugins"),
            None,
            "vendor.two",
            &source
        )
        .unwrap_err()
        .status(),
        StatusCode::FORBIDDEN
    );
    revoke_directory_at(&state_path, "vendor.two", &grant.grant_id).unwrap();
    assert!(read_local_at(
        &state_path,
        &scratch.path("plugins"),
        None,
        "vendor.one",
        &source
    )
    .is_ok());
    revoke_directory_at(&state_path, "vendor.one", &grant.grant_id).unwrap();
    assert_eq!(
        read_local_at(
            &state_path,
            &scratch.path("plugins"),
            None,
            "vendor.one",
            &source
        )
        .unwrap_err()
        .status(),
        StatusCode::FORBIDDEN
    );
}

#[test]
fn invalid_file_selections_never_add_directory_grants() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let root = scratch.path("models");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("avatar.model3.json"), b"model").unwrap();
    for selected in [
        root.join("missing.model3.json"),
        root.clone(),
        root.join("../models/avatar.model3.json"),
        root.join("NUL.model3.json"),
        root.join("avatar.model3.json."),
        PathBuf::from("models/avatar.model3.json"),
    ] {
        assert!(grant_file_at(&state_path, "vendor.one", &selected).is_err());
        assert!(state::read_state(&state_path)
            .unwrap()
            .asset_directories
            .is_empty());
    }
}

#[test]
fn file_grants_reject_url_unsafe_control_names_before_authorizing() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let selected = scratch.path("avatar\u{7f}.model3.json");
    fs::write(&selected, b"model").unwrap();
    assert!(grant_file_at(&state_path, "vendor.one", &selected).is_err());
    assert!(state::read_state(&state_path)
        .unwrap()
        .asset_directories
        .is_empty());
}

#[cfg(unix)]
#[test]
fn existing_unsafe_non_utf8_and_symlink_files_never_grant_the_parent() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let target = scratch.path("avatar.model3.json");
    fs::write(&target, b"model").unwrap();
    let linked = scratch.path("linked.model3.json");
    symlink(&target, &linked).unwrap();
    assert!(grant_file_at(&state_path, "vendor.one", &linked).is_err());
    for name in [
        std::ffi::OsStr::new("NUL.model3.json"),
        std::ffi::OsStr::new("unsafe:model3.json"),
        std::ffi::OsStr::new("avatar.model3.json."),
        std::ffi::OsStr::new("avatar\u{1f}.model3.json"),
        std::ffi::OsStr::new("avatar\n.model3.json"),
    ] {
        let selected = scratch.0.join(name);
        fs::write(&selected, b"model").unwrap();
        assert!(grant_file_at(&state_path, "vendor.one", &selected).is_err());
    }
    // 非 UTF-8 名称必须在探测文件前被拒绝，不假定文件系统允许创建它。
    let invalid = scratch
        .0
        .join(std::ffi::OsStr::from_bytes(b"avatar-\xff.model3.json"));
    assert!(check_absolute_path(&invalid).unwrap_err().contains("UTF-8"));
    assert!(grant_file_at(&state_path, "vendor.one", &invalid)
        .unwrap_err()
        .contains("UTF-8"));
    assert!(state::read_state(&state_path)
        .unwrap()
        .asset_directories
        .is_empty());
}

#[test]
fn file_selections_reject_reparse_ancestors_even_when_they_point_inward() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let root = scratch.path("models");
    let outside = scratch.path("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(root.join("avatar.model3.json"), b"model").unwrap();
    fs::write(outside.join("avatar.model3.json"), b"other").unwrap();
    for (name, target) in [("inward", &root), ("outward", &outside)] {
        let linked = root.join(name);
        assert!(create_dir_link(&linked, target));
        let result = grant_file_at(
            &state_path,
            "vendor.one",
            &linked.join("avatar.model3.json"),
        );
        fs::remove_dir(&linked)
            .or_else(|_| fs::remove_file(&linked))
            .unwrap();
        assert!(result.is_err());
        assert!(state::read_state(&state_path)
            .unwrap()
            .asset_directories
            .is_empty());
    }
}

#[test]
fn file_grants_reuse_the_directory_limit_without_leaking_a_new_grant() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    for n in 0..MAX_DIRECTORIES {
        let root = scratch.path(&format!("models-{n}"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("avatar.model3.json"), b"model").unwrap();
        grant_directory_at(&state_path, "vendor.one", &root).unwrap();
    }
    assert!(grant_file_at(
        &state_path,
        "vendor.one",
        &scratch.path("models-0/avatar.model3.json")
    )
    .is_ok());
    let extra = scratch.path("extra");
    fs::create_dir_all(&extra).unwrap();
    fs::write(extra.join("avatar.model3.json"), b"model").unwrap();
    assert!(grant_file_at(&state_path, "vendor.one", &extra.join("avatar.model3.json")).is_err());
    assert_eq!(
        list_directories_at(&state_path, "vendor.one")
            .unwrap()
            .len(),
        MAX_DIRECTORIES
    );
}

#[test]
fn file_grants_authorize_before_probing_and_recheck_existing_grants() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let file = scratch.path("avatar.model3.json");
    fs::write(&file, b"model").unwrap();
    grant_file_at(&state_path, "vendor.one", &file).unwrap();
    let baseline = state::read_state(&state_path).unwrap();
    for restriction in ["permission", "disabled", "quarantined"] {
        let mut state = baseline.clone();
        let record = state.plugins.get_mut("vendor.one").unwrap();
        let expected = match restriction {
            "permission" => {
                record
                    .permissions
                    .retain(|permission| permission != "assets:directory");
                "missing assets:directory permission"
            }
            "disabled" => {
                record.enabled = false;
                "disabled or quarantined"
            }
            _ => {
                record.quarantined = true;
                "disabled or quarantined"
            }
        };
        state::write_state(&state_path, &state).unwrap();
        for selected in [&file, &scratch.path("missing/avatar.model3.json")] {
            assert!(grant_file_at(&state_path, "vendor.one", selected)
                .unwrap_err()
                .contains(expected));
        }
        assert_eq!(
            state::read_state(&state_path).unwrap().asset_directories["vendor.one"].len(),
            1
        );
    }
}

#[test]
fn directory_capabilities_are_isolated_revocable_and_canonical_idempotent() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let root = scratch.path("models");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("binary.bin"), [0, 255, 128, 13, 10]).unwrap();
    let grant = grant_directory_at(&state_path, "vendor.one", &root).unwrap();
    assert_eq!(
        grant_directory_at(&state_path, "vendor.one", &root.join("."))
            .unwrap()
            .grant_id,
        grant.grant_id
    );
    let source = AssetSource::Directory {
        grant_id: grant.grant_id.clone(),
        relative: "binary.bin".into(),
    };
    assert_eq!(
        read_local_at(
            &state_path,
            &scratch.path("plugins"),
            None,
            "vendor.one",
            &source
        )
        .unwrap()
        .body,
        [0, 255, 128, 13, 10]
    );
    assert_eq!(
        read_local_at(
            &state_path,
            &scratch.path("plugins"),
            None,
            "vendor.two",
            &source
        )
        .unwrap_err()
        .status(),
        StatusCode::FORBIDDEN
    );
    revoke_directory_at(&state_path, "vendor.one", &grant.grant_id).unwrap();
    assert_eq!(
        read_local_at(
            &state_path,
            &scratch.path("plugins"),
            None,
            "vendor.one",
            &source
        )
        .unwrap_err()
        .status(),
        StatusCode::FORBIDDEN
    );
}

#[test]
fn sensitive_directories_are_refused_at_grant_and_at_read() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let Some(home) = dirs::home_dir() else {
        return;
    };
    // $HOME ancestors the credential dirs, so it is refused at grant time;
    // a missing credential dir also errors (canonicalize fails) — both
    // outcomes are refusals, never grants.
    assert!(grant_directory_at(&state_path, "vendor.one", &home).is_err());
    assert!(grant_directory_at(&state_path, "vendor.one", &home.join(".ssh")).is_err());
    // A grant recorded before the deny list existed is refused at read
    // time as well.
    let mut state = state::read_state(&state_path).unwrap();
    state
        .asset_directories
        .entry("vendor.one".into())
        .or_default()
        .push(AssetDirectoryGrant {
            grant_id: "legacy".into(),
            path: home.to_string_lossy().into_owned(),
        });
    state::write_state(&state_path, &state).unwrap();
    let source = AssetSource::Directory {
        grant_id: "legacy".into(),
        relative: "x".into(),
    };
    assert_eq!(
        read_local_at(
            &state_path,
            &scratch.path("plugins"),
            None,
            "vendor.one",
            &source
        )
        .unwrap_err()
        .status(),
        StatusCode::FORBIDDEN
    );
}

#[test]
fn bundle_and_selected_documents_preserve_binary_and_recheck_access() {
    let scratch = Scratch::new();
    let state_path = fixture(&scratch);
    let plugins = scratch.path("plugins");
    fs::create_dir_all(plugins.join("vendor.one")).unwrap();
    let bytes = [0, 255, 254, 128];
    fs::write(plugins.join("vendor.one/model.bin"), bytes).unwrap();
    let bundle = AssetSource::Bundle("model.bin".into());
    assert_eq!(
        read_local_at(&state_path, &plugins, None, "vendor.one", &bundle)
            .unwrap()
            .body,
        bytes
    );
    let roots = storage::StorageRoots {
        data: scratch.path("data"),
        program: scratch.path("program"),
    };
    let selected = scratch.path("selected");
    let doc_root = selected.join("plugin-data/vendor.one");
    fs::create_dir_all(&doc_root).unwrap();
    fs::write(doc_root.join("model.bin"), bytes).unwrap();
    let mut state = state::read_state(&state_path).unwrap();
    state.document_storage.insert(
        "vendor.one".into(),
        state::DocumentStorageSelection {
            kind: "custom".into(),
            custom_path: Some(selected.to_string_lossy().into_owned()),
        },
    );
    state::write_state(&state_path, &state).unwrap();
    let doc = AssetSource::Document("model.bin".into());
    assert_eq!(
        read_local_at(&state_path, &plugins, Some(&roots), "vendor.one", &doc)
            .unwrap()
            .body,
        bytes
    );
    assert!(read_local_at(&state_path, &plugins, Some(&roots), "vendor.two", &doc).is_err());
    for (enabled, quarantined) in [(false, false), (true, true)] {
        let record = state.plugins.get_mut("vendor.one").unwrap();
        record.enabled = enabled;
        record.quarantined = quarantined;
        state::write_state(&state_path, &state).unwrap();
        assert_eq!(
            read_local_at(&state_path, &plugins, None, "vendor.one", &bundle)
                .unwrap_err()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    state.plugins.remove("vendor.one");
    state::write_state(&state_path, &state).unwrap();
    assert_eq!(
        read_local_at(&state_path, &plugins, None, "vendor.one", &bundle)
            .unwrap_err()
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[test]
fn directory_grants_require_directories_and_have_a_hard_limit() {
    let scratch = Scratch::new();
    let path = fixture(&scratch);
    let file = scratch.path("file");
    fs::write(&file, "not a directory").unwrap();
    assert!(grant_directory_at(&path, "vendor.one", &file).is_err());
    assert!(grant_directory_at(&path, "vendor.one", &scratch.path("missing")).is_err());
    for n in 0..MAX_DIRECTORIES {
        let root = scratch.path(&format!("root-{n}"));
        fs::create_dir_all(&root).unwrap();
        grant_directory_at(&path, "vendor.one", &root).unwrap();
    }
    let extra = scratch.path("extra");
    fs::create_dir_all(&extra).unwrap();
    assert!(grant_directory_at(&path, "vendor.one", &extra).is_err());
    assert!(grant_directory_at(&path, "vendor.two", &extra).is_ok());
    let mut state = state::read_state(&path).unwrap();
    state
        .plugins
        .get_mut("vendor.one")
        .unwrap()
        .permissions
        .clear();
    state::write_state(&path, &state).unwrap();
    assert!(list_directories_at(&path, "vendor.one").is_err());
    assert!(revoke_directory_at(&path, "vendor.one", "anything").is_err());
}

#[test]
fn reparse_points_and_reveal_cannot_escape_the_grant() {
    let scratch = Scratch::new();
    let path = fixture(&scratch);
    let root = scratch.path("root");
    let outside = scratch.path("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret"), "secret").unwrap();
    fs::write(root.join("ok"), "ok").unwrap();
    let grant = grant_directory_at(&path, "vendor.one", &root).unwrap();
    assert!(create_dir_link(&root.join("link"), &outside));
    let source = AssetSource::Directory {
        grant_id: grant.grant_id,
        relative: "link/secret".into(),
    };
    assert_eq!(
        read_local_at(&path, &scratch.path("plugins"), None, "vendor.one", &source)
            .unwrap_err()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert!(grant_directory_at(&path, "vendor.two", &root.join("link")).is_err());
    let expected = dunce::canonicalize(root.join("ok")).unwrap();
    assert_eq!(
        reveal_target_at(&path, None, "vendor.one", &root.join("ok")).unwrap(),
        expected
    );
    #[cfg(windows)]
    {
        let case_alias = PathBuf::from(root.join("ok").to_string_lossy().to_uppercase());
        assert_eq!(
            reveal_target_at(&path, None, "vendor.one", &case_alias).unwrap(),
            expected
        );
        let verbatim_alias = fs::canonicalize(root.join("ok")).unwrap();
        assert_eq!(
            reveal_target_at(&path, None, "vendor.one", &verbatim_alias).unwrap(),
            expected
        );
    }
    let inward_link = root.join("inside-link");
    assert!(create_dir_link(&inward_link, &root));
    assert!(reveal_target_at(&path, None, "vendor.one", &inward_link.join("ok")).is_err());
    fs::remove_dir(&inward_link)
        .or_else(|_| fs::remove_file(&inward_link))
        .unwrap();
    assert!(reveal_target_at(&path, None, "vendor.two", &root.join("ok")).is_err());
    assert!(reveal_target_at(&path, None, "vendor.one", &outside.join("secret")).is_err());
    assert!(reveal_target_at(&path, None, "vendor.one", &root.join("link/secret")).is_err());
    assert!(reveal_target_at(&path, None, "vendor.one", &root.join("../outside/secret")).is_err());
    // Replacing the granted root itself must also invalidate access.
    fs::remove_dir(&root.join("link"))
        .or_else(|_| fs::remove_file(root.join("link")))
        .unwrap();
    fs::remove_file(root.join("ok")).unwrap();
    fs::remove_dir(&root).unwrap();
    assert!(create_dir_link(&root, &outside));
    let source = AssetSource::Directory {
        grant_id: list_directories_at(&path, "vendor.one").unwrap()[0]
            .grant_id
            .clone(),
        relative: "secret".into(),
    };
    assert_eq!(
        read_local_at(&path, &scratch.path("plugins"), None, "vendor.one", &source)
            .unwrap_err()
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[cfg(windows)]
#[test]
fn reveal_preflight_separates_volumes_shares_and_device_namespaces() {
    let local = Path::new(r"C:\Users\owner\models");
    assert!(reveal_prefix_matches(
        Path::new(r"c:\Users\OWNER~1\models\ok"),
        local
    ));
    assert!(reveal_prefix_matches(
        Path::new(r"\\?\C:\Users\owner\models\ok"),
        local
    ));
    assert!(!reveal_prefix_matches(Path::new(r"D:\models\ok"), local));
    assert!(!reveal_prefix_matches(
        Path::new(r"\\ungranted.invalid\share\ok"),
        local
    ));
    assert!(!reveal_prefix_matches(
        Path::new(r"\\?\UNC\ungranted.invalid\share\ok"),
        local
    ));
    assert!(!reveal_prefix_matches(
        Path::new(r"\\.\C:\models\ok"),
        local
    ));
    let share = Path::new(r"\\files.invalid\models\allowed");
    assert!(reveal_prefix_matches(
        Path::new(r"\\?\UNC\FILES.INVALID\MODELS\allowed\ok"),
        share
    ));
    assert!(!reveal_prefix_matches(
        Path::new(r"\\files.invalid\other-share\ok"),
        share
    ));
    assert!(!reveal_prefix_matches(
        Path::new(r"\\other.invalid\models\ok"),
        share
    ));
}

#[test]
fn local_reads_enforce_the_limit_without_reading_an_unbounded_file() {
    let scratch = Scratch::new();
    let path = fixture(&scratch);
    let plugins = scratch.path("plugins");
    fs::create_dir_all(plugins.join("vendor.one")).unwrap();
    let file = fs::File::create(plugins.join("vendor.one/large.bin")).unwrap();
    file.set_len(MAX_LOCAL_ASSET_BYTES as u64 + 1).unwrap();
    assert_eq!(
        read_local_at(
            &path,
            &plugins,
            None,
            "vendor.one",
            &AssetSource::Bundle("large.bin".into())
        )
        .unwrap_err()
        .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[test]
fn local_reads_serve_files_above_the_remote_limit() {
    // The local and remote caps are separate on purpose: large texture
    // atlases routinely exceed the 8 MB network cap, and local reads must
    // still serve them.
    let scratch = Scratch::new();
    let path = fixture(&scratch);
    let plugins = scratch.path("plugins");
    fs::create_dir_all(plugins.join("vendor.one")).unwrap();
    let file = fs::File::create(plugins.join("vendor.one/texture.bin")).unwrap();
    file.set_len(MAX_ASSET_BYTES as u64 + 2).unwrap();
    let bytes = read_local_at(
        &path,
        &plugins,
        None,
        "vendor.one",
        &AssetSource::Bundle("texture.bin".into()),
    )
    .unwrap();
    assert_eq!(bytes.body.len(), MAX_ASSET_BYTES + 2);
}
