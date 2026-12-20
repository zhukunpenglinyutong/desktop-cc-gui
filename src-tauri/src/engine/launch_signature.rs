fn read_signature_config(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Error, ErrorKind, Read};

    const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "unsupported configuration file",
        ));
    }

    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A workspace can replace a regular file with a FIFO after metadata().
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "unsupported configuration file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "configuration file exceeds size limit",
        ));
    }
    Ok(bytes)
}

/// Hash the effective command. Exclude only the engine's session selector;
/// generated config paths are random, so compare their contents instead.
pub(super) fn digest(
    command: &tokio::process::Command,
    files: &[std::path::PathBuf],
    workspace: &std::path::Path,
    resume_flag: &str,
    config_paths: impl IntoIterator<Item = std::path::PathBuf>,
) -> Option<[u8; 32]> {
    digest_with_extra(command, files, workspace, resume_flag, config_paths, None)
}

fn digest_with_extra(
    command: &tokio::process::Command,
    files: &[std::path::PathBuf],
    workspace: &std::path::Path,
    resume_flag: &str,
    config_paths: impl IntoIterator<Item = std::path::PathBuf>,
    extra: Option<&[u8]>,
) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let command = command.as_std();
    let mut digest = Sha256::new();
    let mut add = |value: &[u8]| {
        digest.update(value.len().to_le_bytes());
        digest.update(value);
    };
    add(command.get_program().as_encoded_bytes());
    add(workspace.as_os_str().as_encoded_bytes());
    for path in config_paths {
        add(path.as_os_str().as_encoded_bytes());
        match read_signature_config(&path) {
            Ok(bytes) => {
                add(&[1]);
                add(&bytes);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => add(&[0]),
            Err(_) => return None,
        }
    }
    if let Some(extra) = extra {
        add(b"extra");
        add(extra);
    }
    let mut args = command.get_args();
    while let Some(arg) = args.next() {
        if arg == resume_flag {
            args.next();
        } else if files.iter().any(|file| file.as_os_str() == arg) {
            add(b"staged-file");
            add(&read_signature_config(std::path::Path::new(arg)).ok()?);
        } else {
            add(arg.as_encoded_bytes());
        }
    }
    for (key, value) in command.get_envs() {
        add(key.as_encoded_bytes());
        add(&[u8::from(value.is_some())]);
        if let Some(value) = value {
            add(value.as_encoded_bytes());
        }
    }
    Some(digest.finalize().into())
}

fn canonical_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: std::collections::BTreeMap<&str, serde_json::Value> = map
                .iter()
                .map(|(k, v)| (k.as_str(), canonical_json(v)))
                .collect();
            let mut out = serde_json::Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.to_string(), v);
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonical_json).collect())
        }
        other => other.clone(),
    }
}

/// Extract only MCP-relevant settings from `~/.claude.json` so runtime stats
/// (e.g. startup counts, token costs) written by the CLI do not invalidate reuse.
fn claude_user_mcp_summary(
    path: &std::path::Path,
    workspace: &std::path::Path,
) -> Option<Vec<u8>> {
    let bytes = match read_signature_config(path) {
        Ok(bytes) => bytes,
        // First startup can create a stats-only file. Both states have an empty MCP summary.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(b"{}".to_vec()),
        Err(_) => return None,
    };
    let root: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let mut summary = serde_json::Map::new();
    if let Some(servers) = root.get("mcpServers") {
        summary.insert("mcpServers".into(), canonical_json(servers));
    }
    let workspace_str = workspace.to_string_lossy();
    if let Some(project) = root
        .get("projects")
        .and_then(serde_json::Value::as_object)
        .and_then(|projects| {
            crate::mcp::config::workspace_key(projects, &workspace_str)
                .and_then(|key| projects.get(&key))
        })
        .and_then(serde_json::Value::as_object)
    {
        const PROJECT_MCP_KEYS: &[&str] = &[
            "disabledMcpServers",
            "disabledMcpjsonServers",
            "enableAllProjectMcpServers",
            "enabledMcpjsonServers",
            "mcpServers",
        ];
        let mut project_summary = serde_json::Map::new();
        for &key in PROJECT_MCP_KEYS {
            if let Some(value) = project.get(key) {
                project_summary.insert(key.into(), canonical_json(value));
            }
        }
        if !project_summary.is_empty() {
            summary.insert("project".into(), serde_json::Value::Object(project_summary));
        }
    }
    serde_json::to_vec(&serde_json::Value::Object(summary)).ok()
}

pub(super) fn claude_digest(
    command: &tokio::process::Command,
    files: &[std::path::PathBuf],
    workspace: &std::path::Path,
    claude_home: &std::path::Path,
    claude_user_json: &std::path::Path,
) -> Option<[u8; 32]> {
    // A channel can override the desktop's config root in the child only.
    // Use that same root for settings and for the user MCP configuration.
    let child_env = |name: &str| {
        command.as_std().get_envs().find_map(|(key, value)| {
            let matches = key == name || (cfg!(windows) && key.eq_ignore_ascii_case(name));
            matches.then_some(value)
        })
    };
    let profile;
    let profile_json;
    let (claude_home, claude_user_json) = match child_env("CLAUDE_CONFIG_DIR") {
        Some(Some(dir)) if !dir.is_empty() => {
            profile = workspace.join(dir);
            profile_json = profile.join(".claude.json");
            (profile.as_path(), profile_json.as_path())
        }
        // An explicit unset or a different home invalidates the inherited paths.
        Some(_) => return None,
        None if child_env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).is_some() => {
            return None
        }
        None => (claude_home, claude_user_json),
    };
    let user_mcp = claude_user_mcp_summary(claude_user_json, workspace)?;
    digest_with_extra(
        command,
        files,
        workspace,
        "--resume",
        [
            claude_home.join("settings.json"),
            claude_home.join("settings.local.json"),
            workspace.join(".mcp.json"),
            workspace.join(".claude").join("settings.json"),
            workspace.join(".claude").join("settings.local.json"),
        ],
        Some(&user_mcp),
    )
}

#[test]
fn compare_effective_mcp_config_across_resume_and_random_paths() {
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&root).unwrap();
    let signature = |name: &str, resume: bool| {
        let file = root.join(name);
        let mut command = tokio::process::Command::new("claude");
        if resume {
            command.args(["--resume", "session"]);
        }
        command.arg("--mcp-config").arg(&file);
        digest(&command, &[file], &root, "--resume", [])
    };
    for path in ["a", "b"] {
        std::fs::write(root.join(path), r#"{"mcpServers":{}}"#).unwrap();
    }
    let first = signature("a", false).unwrap();
    assert_eq!(Some(first), signature("b", true));
    std::fs::write(root.join("b"), r#"{"mcpServers":{"changed":{}}}"#).unwrap();
    assert_ne!(first, signature("b", true).unwrap());
    assert_eq!(None, signature("missing", true));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn claude_digest_tracks_native_configs_and_ignores_runtime_stats() {
    let root = std::env::temp_dir().join(format!("claude-digest-{}", uuid::Uuid::new_v4()));
    let workspace = root.join("ws");
    let claude_home = root.join(".claude");
    let claude_json = root.join(".claude.json");
    std::fs::create_dir_all(workspace.join(".claude")).unwrap();
    std::fs::create_dir_all(&claude_home).unwrap();

    let sig = || {
        let command = tokio::process::Command::new("claude");
        claude_digest(&command, &[], &workspace, &claude_home, &claude_json)
    };

    let no_config = sig().unwrap();
    std::fs::write(&claude_json, r#"{"numStartups":1}"#).unwrap();
    assert_eq!(no_config, sig().unwrap());

    let profile = root.join("channel-profile");
    std::fs::create_dir(&profile).unwrap();
    let channel_sig = || {
        let mut command = tokio::process::Command::new("claude");
        command.env("CLAUDE_CONFIG_DIR", &profile);
        claude_digest(&command, &[], &workspace, &claude_home, &claude_json).unwrap()
    };
    let initial = channel_sig();
    std::fs::write(profile.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
    let edited = channel_sig();
    assert_ne!(initial, edited);
    std::fs::write(
        profile.join(".claude.json"),
        r#"{"mcpServers":{"demo":{}}}"#,
    )
    .unwrap();
    assert_ne!(edited, channel_sig());

    let ws_key = workspace.to_string_lossy().to_string();
    std::fs::write(
        &claude_json,
        serde_json::json!({
            "numStartups": 1,
            "mcpServers": {
                "b": {"command": "echo", "args": ["b"]},
                "a": {"command": "echo", "args": ["a"]}
            },
            "projects": {
                &ws_key: {
                    "lastCost": 0.12,
                    "mcpServers": {"local1": {"command": "node"}},
                    "disabledMcpServers": []
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let baseline = sig().unwrap();

    // Runtime statistics and JSON key order changes must not cause drift.
    std::fs::write(
        &claude_json,
        serde_json::json!({
            "numStartups": 99,
            "tipsHistory": {"tip": 3},
            "mcpServers": {
                "a": {"args": ["a"], "command": "echo"},
                "b": {"args": ["b"], "command": "echo"}
            },
            "projects": {
                &ws_key: {
                    "lastCost": 9.99,
                    "lastTotalInputTokens": 42000,
                    "disabledMcpServers": [],
                    "mcpServers": {"local1": {"command": "node"}}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(baseline, sig().unwrap());

    // Workspace .mcp.json changes must trigger drift.
    std::fs::write(
        workspace.join(".mcp.json"),
        r#"{"mcpServers":{"demo":{"command":"node"}}}"#,
    )
    .unwrap();
    let with_mcp = sig().unwrap();
    assert_ne!(baseline, with_mcp);

    // Workspace .claude/settings.local.json changes must trigger drift.
    std::fs::write(
        workspace.join(".claude").join("settings.local.json"),
        r#"{"disabledMcpjsonServers":["demo"]}"#,
    )
    .unwrap();
    let with_local_settings = sig().unwrap();
    assert_ne!(with_mcp, with_local_settings);

    // User ~/.claude/settings.json changes must trigger drift.
    std::fs::write(claude_home.join("settings.json"), r#"{"model":"opus"}"#).unwrap();
    let with_user_settings = sig().unwrap();
    assert_ne!(with_local_settings, with_user_settings);

    // User ~/.claude.json project disabledMcpServers changes must trigger drift.
    std::fs::write(
        &claude_json,
        serde_json::json!({
            "numStartups": 99,
            "mcpServers": {
                "a": {"args": ["a"], "command": "echo"},
                "b": {"args": ["b"], "command": "echo"}
            },
            "projects": {
                &ws_key: {
                    "disabledMcpServers": ["local1"],
                    "mcpServers": {"local1": {"command": "node"}}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    assert_ne!(with_user_settings, sig().unwrap());

    std::fs::remove_dir_all(root).unwrap();
}
