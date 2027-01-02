use super::{encoding::source_text, ensure_allowed, index, MAX_READ_BYTES};
use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read, path::Path};

// Whole files are required for scope and import resolution, unlike grep hits.
// Bound both disk work and the data handed to the language service.
const MAX_SCAN_BYTES: usize = 96 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;
const MAX_FILES: usize = 80;

#[derive(Deserialize)]
pub struct SymbolQuery {
    names: Vec<String>,
    extensions: Vec<String>,
    /// Workspace-relative module stem for a direct import. A ranking hint
    /// only, never a path to open (even for an aliased default import).
    preferred: Option<String>,
}

#[derive(Default, Serialize)]
pub struct SymbolSources {
    files: Vec<Source>,
    partial: bool,
}

#[derive(Serialize)]
struct Source {
    rel: String,
    text: String,
}

fn includes_name(text: &str, name: &str) -> bool {
    let ident = |c: char| c == '_' || c == '$' || c.is_alphanumeric();
    text.match_indices(name).any(|(i, _)| {
        !text[..i].chars().next_back().is_some_and(ident)
            && !text[i + name.len()..].chars().next().is_some_and(ident)
    })
}

pub(super) fn find_sources(
    db: &crate::db::Db,
    path: &str,
    query: SymbolQuery,
) -> Result<SymbolSources, String> {
    let root = ensure_allowed(path, db)?;
    if !root.is_dir() {
        return Err("symbol search requires a directory".into());
    }
    if !(1..=2).contains(&query.names.len())
        || query
            .names
            .iter()
            .any(|name| name.trim().is_empty() || name.len() > 512)
        || !(1..=16).contains(&query.extensions.len())
        || query
            .extensions
            .iter()
            .any(|ext| ext.is_empty() || ext.len() > 12)
    {
        return Err("invalid symbol query".into());
    }
    let mut result = SymbolSources::default();
    let mut paths = Vec::new();
    for (i, entry) in index::workspace_walk(&root, false).enumerate() {
        if i > index::MAX_INDEX_ENTRIES {
            result.partial = true;
            break;
        }
        let Ok(entry) = entry else {
            result.partial = true;
            continue;
        };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        if !query.extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)) {
            continue;
        }
        let Some(rel) = path.strip_prefix(&root).ok().and_then(Path::to_str) else {
            continue;
        };
        if cfg!(unix) && rel.contains('\\') {
            continue;
        }
        let rel = rel.replace('\\', "/");
        let stem = &rel[..rel.len() - ext.len() - 1];
        let preferred = query
            .preferred
            .as_deref()
            .is_some_and(|m| stem == m || stem.strip_suffix("/index") == Some(m));
        paths.push((!preferred, rel, entry.into_path()));
    }
    // Stable results when the budget runs out, direct imports first.
    paths.sort_unstable();
    let mut scanned = 0;
    let mut returned = 0;
    let mut bytes = Vec::new();
    for (needs_match, rel, path) in paths {
        if scanned >= MAX_SCAN_BYTES || result.files.len() >= MAX_FILES {
            result.partial = true;
            break;
        }
        bytes.clear();
        // The walker excludes symlinks. Recheck the resolved location before
        // reading in case a directory was replaced during the walk.
        let read = std::fs::canonicalize(path)
            .and_then(|p| {
                if !p.starts_with(&root) || !p.is_file() {
                    return Err(std::io::ErrorKind::InvalidInput.into());
                }
                File::open(p)
            })
            .and_then(|file| {
                file.take((MAX_READ_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
            });
        scanned += bytes.len();
        if read.is_err() || bytes.len() > MAX_READ_BYTES {
            result.partial = true;
            continue;
        }
        let Some(text) = source_text(&bytes) else {
            continue;
        };
        if needs_match && !query.names.iter().any(|name| includes_name(&text, name)) {
            continue;
        }
        if returned + text.len() > MAX_SOURCE_BYTES {
            result.partial = true;
            break;
        }
        returned += text.len();
        result.files.push(Source {
            rel,
            text: text.into_owned(),
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::Scratch;
    use std::fs;

    fn query() -> SymbolQuery {
        SymbolQuery {
            names: vec!["markdown".into()],
            extensions: vec!["js".into(), "ts".into()],
            preferred: Some("util".into()),
        }
    }

    #[test]
    fn scoping_ignores_links_generated_files_and_substrings() {
        let workspace = Scratch::new();
        let other = Scratch::new();
        let db = crate::db::Db::open_at(&other.0.join("db")).unwrap();
        let path = workspace.0.to_str().unwrap();
        assert!(find_sources(&db, path, query()).is_err());
        db.add_granted_root(path).unwrap();
        fs::write(workspace.0.join(".gitignore"), "dist/\n").unwrap();
        for dir in ["target", "node_modules", ".hidden", "dist"] {
            fs::create_dir(workspace.0.join(dir)).unwrap();
            fs::write(workspace.0.join(dir).join("skip.js"), "markdown()").unwrap();
        }
        fs::write(other.0.join("outside.js"), "markdown()").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(other.0.join("outside.js"), workspace.0.join("link.js"))
            .unwrap();
        fs::write(
            workspace.0.join("wrong.js"),
            "markdownIt() $markdown Markdown",
        )
        .unwrap();
        fs::write(workspace.0.join("readme.md"), "markdown()").unwrap();
        fs::write(
            workspace.0.join("util.ts"),
            "export default function render(){}",
        )
        .unwrap();
        let text = "中文\r\nmarkdown()";
        fs::write(workspace.0.join("a.js"), encoding_rs::GBK.encode(text).0).unwrap();
        let result = find_sources(&db, path, query()).unwrap();
        assert!(!result.partial);
        assert_eq!(result.files.len(), 2);
        assert_eq!(result.files[0].rel, "util.ts");
        assert_eq!(result.files[1].rel, "a.js");
        assert_eq!(result.files[1].text, text);
    }

    #[test]
    fn bounds_results_and_keeps_preferred_import_first() {
        let workspace = Scratch::new();
        let db = crate::db::Db::open_at(&workspace.0.join("db")).unwrap();
        let path = workspace.0.to_str().unwrap();
        db.add_granted_root(path).unwrap();
        for i in 0..MAX_FILES {
            fs::write(workspace.0.join(format!("{i}.js")), "markdown()").unwrap();
        }
        fs::write(workspace.0.join("util.ts"), "export default () => 1").unwrap();
        let result = find_sources(&db, path, query()).unwrap();
        assert!(result.partial);
        assert_eq!(result.files.len(), MAX_FILES);
        assert_eq!(result.files[0].rel, "util.ts");
    }
}
