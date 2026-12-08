use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use tauri::Manager;

const MAX_EXPORT_BYTES: usize = 32 * 1024 * 1024;

fn export_target(path: &Path, content: &str) -> Result<PathBuf, String> {
    if content.len() > MAX_EXPORT_BYTES {
        return Err("Markdown export exceeds 32 MiB".to_string());
    }
    if !path.is_absolute()
        || !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("txt"))
    {
        return Err("Choose an absolute .md or .txt file path".to_string());
    }
    let name = path.file_name().ok_or("Missing export filename")?;
    #[cfg(windows)]
    if name.to_string_lossy().contains(':') {
        return Err("Choose a regular file, not an alternate data stream".to_string());
    }
    let parent = path
        .parent()
        .ok_or("Missing export directory")?
        .canonicalize()
        .map_err(|error| format!("Resolve export directory: {error}"))?;
    let target = parent.join(name);
    match fs::symlink_metadata(&target) {
        Ok(meta) if !meta.is_file() || crate::paths::is_link_or_reparse_point(&meta) => {
            return Err("Choose a regular file for the Markdown export".to_string());
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("Inspect export file: {error}")),
    }
    Ok(target)
}

fn write_export<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    path: &Path,
    content: &str,
) -> Result<(), String> {
    let target = export_target(path, content)?;
    // plugin-dialog registers the selected path in the existing Tauri scope.
    // Match a literal file grant; the preconfigured $HOME/** asset scope
    // and any directory grants must not authorize arbitrary exports.
    let dialog_scope = app.asset_protocol_scope();
    let literal = tauri::scope::fs::Scope::new(app, &Default::default())
        .map_err(|error| error.to_string())?;
    literal
        .allow_file(path)
        .map_err(|error| error.to_string())?;
    if !dialog_scope.is_allowed(&target)
        || literal
            .allowed_patterns()
            .is_disjoint(&dialog_scope.allowed_patterns())
    {
        return Err("Choose the destination in the save dialog".to_string());
    }
    crate::settings::atomic_replace(&target, content)
}

#[tauri::command]
pub async fn export_markdown_file(
    app: tauri::AppHandle,
    path: String,
    content: String,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || write_export(&app, Path::new(&path), &content))
        .await
        .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_a_file_grant_and_replaces_a_user_selected_file_with_utf8() {
        let app = tauri::test::mock_builder()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let scratch = crate::plugins::test_support::Scratch::new();
        let target = scratch.path("报告 [2].md");
        let unselected = scratch.path("unselected.md");
        let scope = app.asset_protocol_scope();
        scope
            .allow_directory(target.parent().unwrap(), true)
            .unwrap();
        assert!(write_export(app.handle(), &target, "text").is_err());
        assert!(!target.exists());

        scope.allow_file(&target).unwrap();
        let content = "# 中文 😀\n\n한국어\n";
        write_export(app.handle(), &target, content).unwrap();
        assert_eq!(fs::read(&target).unwrap(), content.as_bytes());
        write_export(app.handle(), &target, "replacement").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "replacement");
        assert!(write_export(app.handle(), &unselected, "text").is_err());
        assert!(!unselected.exists());
    }

    #[test]
    fn validates_extension_path_type_and_size() {
        let dir = std::env::temp_dir();
        assert!(export_target(&dir.join("a.MD"), "# 中文").is_ok());
        assert!(export_target(&dir.join("a.txt"), "text").is_ok());
        assert!(export_target(Path::new("relative.md"), "text").is_err());
        assert!(export_target(&dir.join("a.json"), "text").is_err());
        assert!(export_target(&dir.join("a.md"), &"x".repeat(MAX_EXPORT_BYTES + 1)).is_err());
        #[cfg(windows)]
        assert!(export_target(&dir.join("a.md:stream.md"), "text").is_err());
    }
}
