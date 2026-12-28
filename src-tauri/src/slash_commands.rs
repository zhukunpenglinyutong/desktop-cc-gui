use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 冷启动兜底：CLI 上报的名单按工作区落盘（见模块文档）。
pub(crate) mod snapshot;

/// Catalog discovery for the composer's `/` picker (ported from
/// desktop-cc-gui's claude_commands.rs, extended past the two Claude
/// scopes to the global skill roots of the other CLIs the app drives:
/// Codex, the cross-agent `~/.agents`, and Codex plugins). Three entry
/// kinds share the one trigger and stay distinct via `kind`:
///
/// - commands: `.claude/commands/**/*.md` — the CLI expands `/name args`
///   itself when the prompt is sent;
/// - skills: `skills/<name>/SKILL.md` under each scanned root — likewise
///   invoked as `/name` by the CLI;
/// - cli: names the engine advertises in `system/init` but that have no file
///   under these roots (built-in commands, plugin commands/skills, MCP
///   prompts). They are a workspace-scoped snapshot of the latest Claude init;
///   the picker still sends `/name` to the same CLI.
///
/// Markdown stays on disk; only the metadata the menu renders crosses IPC.

/// What a `/` picker entry is: a custom slash command (markdown under
/// `commands/`), a skill (a `SKILL.md` directory under `skills/`), or a name
/// the engine advertised at session init. The kinds are never
/// interchangeable in the menu — icons, badges and section grouping key off
/// this field.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SlashEntryKind {
    Command,
    Skill,
    /// Advertised by the engine in `system/init` and not present on disk:
    /// built-in commands, plugin commands/skills and MCP prompts. Only the
    /// name is known — the init payload carries no description or hint.
    Cli,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommandEntry {
    /// Slash-less name; commands join directory segments with `:`
    /// (`.claude/commands/aimax/plan.md` → `aimax:plan`), skills use the
    /// SKILL.md directory name.
    pub name: String,
    pub description: Option<String>,
    pub argument_hint: Option<String>,
    /// "workspace" (project `.claude/`) or "global" (CLI home).
    pub source: String,
    pub kind: SlashEntryKind,
}

pub(crate) fn sanitize_meta_value(value: &str) -> Option<String> {
    let mut val = value.trim().to_string();
    if val.len() >= 2 {
        let bytes = val.as_bytes();
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            val = val[1..val.len().saturating_sub(1)].to_string();
        }
    }
    let trimmed = val.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn parse_meta_line(
    line: &str,
    description: &mut Option<String>,
    argument_hint: &mut Option<String>,
) {
    let Some((key, value)) = line.split_once(':') else {
        return;
    };
    let key = key.trim().to_ascii_lowercase();
    let value = sanitize_meta_value(value);
    match key.as_str() {
        "description" => {
            if let Some(value) = value {
                *description = Some(value);
            }
        }
        "argument-hint" | "argument_hint" | "argumenthint" => {
            if let Some(value) = value {
                *argument_hint = Some(value);
            }
        }
        _ => {}
    }
}

/// Leave the closing fence or the next metadata key for the outer parser.
fn read_description_block(
    segments: &mut std::iter::Peekable<std::str::SplitInclusive<'_, char>>,
    indicator: &str,
) -> Option<String> {
    let mut lines = Vec::new();
    while let Some(segment) = segments.peek() {
        let trimmed = segment.trim();
        if trimmed == "---" {
            break;
        }
        if !trimmed.is_empty() {
            if !segment.starts_with([' ', '\t']) {
                break;
            }
            lines.push(trimmed.to_owned());
        }
        segments.next();
    }
    let separator = if indicator.starts_with('|') {
        "\n"
    } else {
        " "
    };
    (!lines.is_empty()).then(|| lines.join(separator))
}

/// YAML-ish frontmatter between `---` fences. Only the fields the menu
/// renders are read; a `name:` override is honored by the caller via
/// `name_override`. Unterminated frontmatter means the file has none.
fn parse_command_frontmatter(content: &str) -> (Option<String>, Option<String>, Option<String>) {
    let mut segments = content.split_inclusive('\n').peekable();
    let Some(first_segment) = segments.next() else {
        return (None, None, None);
    };
    if first_segment.trim_end_matches(['\r', '\n']).trim() != "---" {
        return (None, None, None);
    }
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut argument_hint: Option<String> = None;
    while let Some(segment) = segments.next() {
        let line = segment.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();
        if trimmed == "---" {
            return (name, description, argument_hint);
        }
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // `name` is parsed inline (not via parse_meta_line) so the file can
        // override the path-derived command name.
        if let Some((key, value)) = trimmed.split_once(':') {
            let key = key.trim().to_ascii_lowercase();
            let raw_val = value.trim();
            if key == "name" {
                if let Some(value) = sanitize_meta_value(raw_val) {
                    name = Some(value);
                }
                continue;
            }
            if key == "description" && matches!(raw_val, ">" | "|" | ">+" | ">-" | "|+" | "|-") {
                if let Some(text) = read_description_block(&mut segments, raw_val) {
                    description = Some(text);
                }
                continue;
            }
        }
        parse_meta_line(trimmed, &mut description, &mut argument_hint);
    }
    (None, None, None)
}

/// Path-derived command name: workspace-relative segments join with `:`,
/// the file stem is the last segment, README files are documentation, not
/// commands.
fn derive_command_name(path: &Path, root: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts: Vec<String> = relative
        .components()
        .filter_map(|component| {
            component
                .as_os_str()
                .to_str()
                .map(|value| value.to_string())
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    let file_name = parts.pop()?;
    let stem = Path::new(&file_name)
        .file_stem()
        .and_then(|value| value.to_str())?;
    if stem.eq_ignore_ascii_case("readme") {
        return None;
    }
    parts.push(stem.to_string());
    Some(parts.join(":"))
}

fn discover_commands_in(dir: &Path, root: &Path, source: &str) -> Vec<SlashCommandEntry> {
    let mut out: Vec<SlashCommandEntry> = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = std::fs::metadata(&path)
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if is_dir {
            out.extend(discover_commands_in(&path, root, source));
            continue;
        }
        let is_md = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("md"))
            .unwrap_or(false);
        if !is_md {
            continue;
        }
        if path
            .file_stem()
            .and_then(|value| value.to_str())
            .map(|stem| stem.eq_ignore_ascii_case("readme"))
            .unwrap_or(false)
        {
            continue;
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(_) => continue,
        };
        let (name, description, argument_hint) = parse_command_frontmatter(&content);
        let resolved = name.or_else(|| derive_command_name(&path, root));
        let Some(resolved) = resolved else {
            continue;
        };
        let normalized = resolved.trim().trim_start_matches('/').to_string();
        if normalized.is_empty() {
            continue;
        }
        out.push(SlashCommandEntry {
            name: normalized,
            description,
            argument_hint,
            source: source.to_string(),
            kind: SlashEntryKind::Command,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Names the CLI advertises that must not enter the picker: `__`-prefixed
/// internals (remote-only workflow plumbing) and diagnostics with side
/// effects (`heapdump` writes a ~25MB snapshot beside the workspace).
const CLI_COMMAND_DENYLIST: &[&str] = &["heapdump"];

fn is_listable_cli_name(name: &str) -> bool {
    !name.starts_with("__")
        && !CLI_COMMAND_DENYLIST
            .iter()
            .any(|blocked| name.eq_ignore_ascii_case(blocked))
}

/// Final catalog: disk commands and skills first, engine-advertised names
/// last. An empty query renders at most 50 rows (`SLASH_MENU_LIMIT`), so the
/// user's own commands/skills must keep their place there; typing a prefix
/// still reaches the CLI group. Disk entries win name collisions, so a
/// user-defined command or skill overrides a built-in of the same name.
fn merge_catalog(
    command_sources: Vec<Vec<SlashCommandEntry>>,
    skill_sources: Vec<Vec<SlashCommandEntry>>,
    advertised: Vec<String>,
) -> Vec<SlashCommandEntry> {
    let mut disk = merge_entries_by_priority(command_sources);
    disk.extend(merge_entries_by_priority(skill_sources));
    let mut seen: HashSet<String> = disk
        .iter()
        .map(|entry| entry.name.to_ascii_lowercase())
        .collect();

    let mut cli = Vec::new();
    for raw in advertised {
        let name = raw.trim().trim_start_matches('/').to_string();
        // Slash-command tokens cannot contain whitespace; a name that does
        // would paste a broken `/foo bar` into the composer.
        if name.is_empty()
            || name.chars().any(char::is_whitespace)
            || !is_listable_cli_name(&name)
            || !seen.insert(name.to_ascii_lowercase())
        {
            continue;
        }
        cli.push(SlashCommandEntry {
            name,
            description: None,
            argument_hint: None,
            source: "cli".to_string(),
            kind: SlashEntryKind::Cli,
        });
    }
    cli.sort_by(|a, b| a.name.cmp(&b.name));
    disk.extend(cli);
    disk
}

/// Merge source lists in priority order: the first source defining a
/// (lowercase) name wins, so workspace entries shadow global ones. Applied
/// per kind — a command and a skill may share a name without shadowing
/// each other.
fn merge_entries_by_priority(sources: Vec<Vec<SlashCommandEntry>>) -> Vec<SlashCommandEntry> {
    let mut merged: Vec<SlashCommandEntry> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    for source in sources {
        for entry in source {
            if seen_names.insert(entry.name.to_ascii_lowercase()) {
                merged.push(entry);
            }
        }
    }
    merged.sort_by(|a, b| a.name.cmp(&b.name));
    merged
}

/// Candidate workspace-relative directories for commands, in priority order:
/// Claude (`.claude/commands`), Agents (`.agents/commands`), Codex (`.codex/commands`),
/// pi/omp (`.agent/commands`), and generic hidden/visible `commands` directories.
const WORKSPACE_COMMAND_SUBPATHS: &[&[&str]] = &[
    &[".claude", "commands"],
    &[".agents", "commands"],
    &[".codex", "commands"],
    &[".agent", "commands"],
    &[".commands"],
    &["commands"],
];

/// Candidate workspace-relative directories for skills, in priority order:
/// - Claude Code (`.claude/skills`)
/// - Codex CLI and Open Agent standard (`.agents/skills`)
/// - Codex (`.codex/skills`)
/// - Project hidden skills (`.skills`)
/// - Project visible skills (`skills`)
/// - pi / omp (`.agent/skills`)
/// - Cursor (`.cursor/skills`)
/// - GitHub Copilot (`.github/skills`)
const WORKSPACE_SKILL_SUBPATHS: &[&[&str]] = &[
    &[".claude", "skills"],
    &[".agents", "skills"],
    &[".codex", "skills"],
    &[".skills"],
    &["skills"],
    &[".agent", "skills"],
    &[".cursor", "skills"],
    &[".github", "skills"],
];

/// Command directories in priority order: workspace-relative candidate directories
/// first, then global homes for Claude, Agents, and Codex. Deduplicates paths that
/// resolve to the same canonical directory.
fn commands_dirs(workspace_root: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut dirs: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    for parts in WORKSPACE_COMMAND_SUBPATHS {
        let mut dir = workspace_root.to_path_buf();
        for part in *parts {
            dir.push(part);
        }
        if dir.is_dir() {
            let canonical = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            if seen_paths.insert(canonical) {
                dirs.push((dir, "workspace"));
            }
        }
    }

    let claude_global =
        crate::engine::engine_home(Some("CLAUDE_CONFIG_DIR"), ".claude").join("commands");
    if claude_global.is_dir() {
        let canonical = claude_global
            .canonicalize()
            .unwrap_or_else(|_| claude_global.clone());
        if seen_paths.insert(canonical) {
            dirs.push((claude_global, "global"));
        }
    }
    let agents_global = crate::engine::engine_home(None, ".agents").join("commands");
    if agents_global.is_dir() {
        let canonical = agents_global
            .canonicalize()
            .unwrap_or_else(|_| agents_global.clone());
        if seen_paths.insert(canonical) {
            dirs.push((agents_global, "global"));
        }
    }
    let codex_global = crate::engine::codex_home().join("commands");
    if codex_global.is_dir() {
        let canonical = codex_global
            .canonicalize()
            .unwrap_or_else(|_| codex_global.clone());
        if seen_paths.insert(canonical) {
            dirs.push((codex_global, "global"));
        }
    }
    dirs
}

/// Skill directories in priority order: workspace-relative candidate directories
/// first (Claude, Codex, Open Agent standard, root skills, pi/omp, cursor, copilot),
/// then the global homes of every CLI the picker can drive —
/// Claude (`$CLAUDE_CONFIG_DIR/skills`), Codex (`$CODEX_HOME/skills` including
/// its built-in `.system` tree discovered via bounded recursion), the cross-agent `~/.agents/skills`, and
/// Codex plugin-bundled skills under `$CODEX_HOME/plugins/cache`. `is_dir`
/// follows symlinks, so cc-switch-managed links inside these roots resolve.
fn skills_dirs(workspace_root: &Path) -> Vec<(PathBuf, &'static str)> {
    let mut dirs: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    for parts in WORKSPACE_SKILL_SUBPATHS {
        let mut dir = workspace_root.to_path_buf();
        for part in *parts {
            dir.push(part);
        }
        if dir.is_dir() {
            let canonical = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            if seen_paths.insert(canonical) {
                dirs.push((dir, "workspace"));
            }
        }
    }

    let claude_global =
        crate::engine::engine_home(Some("CLAUDE_CONFIG_DIR"), ".claude").join("skills");
    if claude_global.is_dir() {
        let canonical = claude_global
            .canonicalize()
            .unwrap_or_else(|_| claude_global.clone());
        if seen_paths.insert(canonical) {
            dirs.push((claude_global, "global"));
        }
    }
    let codex_home = crate::engine::codex_home();
    let codex_skills = codex_home.join("skills");
    // `.system` built-in skills are discovered via bounded recursion
    // inside `codex_skills`, avoiding a duplicate explicit scan pass.
    if codex_skills.is_dir() {
        let canonical = codex_skills
            .canonicalize()
            .unwrap_or_else(|_| codex_skills.clone());
        if seen_paths.insert(canonical) {
            dirs.push((codex_skills, "global"));
        }
    }
    let agents_dir = crate::engine::engine_home(None, ".agents").join("skills");
    if agents_dir.is_dir() {
        let canonical = agents_dir
            .canonicalize()
            .unwrap_or_else(|_| agents_dir.clone());
        if seen_paths.insert(canonical) {
            dirs.push((agents_dir, "global"));
        }
    }
    for (plugin_dir, source) in codex_plugin_skills_dirs(&codex_home) {
        let canonical = plugin_dir
            .canonicalize()
            .unwrap_or_else(|_| plugin_dir.clone());
        if seen_paths.insert(canonical) {
            dirs.push((plugin_dir, source));
        }
    }
    dirs
}

/// Codex plugin skills: each plugin ships a `skills/` directory inside its
/// version dir under `plugins/cache`, and the nesting between `cache` and
/// the version dir isn't fixed — walk the tree (bounded) and collect every
/// `skills` directory found. Shared with the Skills hub page so the two
/// surfaces never disagree about which plugin skills exist.
pub(crate) fn codex_plugin_skills_dirs(codex_home: &Path) -> Vec<(PathBuf, &'static str)> {
    let cache = codex_home.join("plugins").join("cache");
    let mut out: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut stack = vec![(cache, 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > 8 {
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = std::fs::metadata(&path)
                .map(|meta| meta.is_dir())
                .unwrap_or(false);
            if !is_dir {
                continue;
            }
            if entry.file_name() == "skills" {
                out.push((path, "plugin"));
            } else {
                stack.push((path, depth + 1));
            }
        }
    }
    out.sort();
    out
}

/// Discover skills directly under a skills dir: each child directory with
/// a `SKILL.md` (or `skill.md`) is one skill. Category directories without
/// a manifest are recursed boundedly (depth <= 3). Name comes from frontmatter
/// `name:` override, else directory name; description from frontmatter.
fn discover_skills_in(dir: &Path, source: &str) -> Vec<SlashCommandEntry> {
    let mut out: Vec<SlashCommandEntry> = Vec::new();
    discover_skills_in_internal(dir, source, 0, &mut out);
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn discover_skills_in_internal(
    dir: &Path,
    source: &str,
    depth: usize,
    out: &mut Vec<SlashCommandEntry>,
) {
    if depth > 3 {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let is_dir = std::fs::metadata(&path)
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if !is_dir {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        // Skip hidden directories (except .system used by Codex) and non-skill trees.
        if (file_name.starts_with('.') && file_name != ".system")
            || file_name == "node_modules"
            || file_name == "target"
        {
            continue;
        }
        let manifest = if path.join("SKILL.md").is_file() {
            Some(path.join("SKILL.md"))
        } else if path.join("skill.md").is_file() {
            Some(path.join("skill.md"))
        } else {
            None
        };
        if let Some(manifest_path) = manifest {
            let content = match std::fs::read_to_string(&manifest_path) {
                Ok(content) => content,
                Err(_) => continue,
            };
            let (name, description, _argument_hint) = parse_command_frontmatter(&content);
            let resolved = name.unwrap_or_else(|| file_name.to_string());
            let normalized = resolved.trim().trim_start_matches('/').to_string();
            if normalized.is_empty() {
                continue;
            }
            out.push(SlashCommandEntry {
                name: normalized,
                description,
                argument_hint: None,
                source: source.to_string(),
                kind: SlashEntryKind::Skill,
            });
        } else {
            // Recurse into subdirectories (e.g. category subfolders like engineering/...)
            discover_skills_in_internal(&path, source, depth + 1, out);
        }
    }
}

fn list_slash_commands_blocking(
    db: &crate::db::Db,
    path: &str,
) -> Result<Vec<SlashCommandEntry>, String> {
    let root = crate::files::ensure_allowed(path, db)?;
    let command_sources = commands_dirs(&root)
        .iter()
        .map(|(dir, source)| discover_commands_in(dir, dir, source))
        .collect();
    let skill_sources = skills_dirs(&root)
        .iter()
        .map(|(dir, source)| discover_skills_in(dir, source))
        .collect();
    let advertised = snapshot::open(db, path, &root)
        .map(|catalog| catalog.names())
        .unwrap_or_default();
    Ok(merge_catalog(command_sources, skill_sources, advertised))
}

#[tauri::command]
pub async fn list_slash_commands(
    db: tauri::State<'_, Arc<crate::db::Db>>,
    path: String,
) -> Result<Vec<SlashCommandEntry>, String> {
    let db = Arc::clone(db.inner());
    tauri::async_runtime::spawn_blocking(move || list_slash_commands_blocking(&db, &path))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests;
