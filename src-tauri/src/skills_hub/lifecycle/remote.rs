//! GitHub install: validate the request and protect local edits before replacing the managed copy.
use super::super::{
    core::*, discover::*, fsutil::*, http::*, registry::*, scan::*, target_sync::*,
};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::Path;

struct RemoteSource {
    repo_owner: String,
    repo_name: String,
    repo_branch: String,
    source_dir: String,
    install_name: String,
}

impl RemoteSource {
    fn parse(skill_input: &Value) -> SkillResult<Self> {
        let directory_input = js_string(skill_input.get("directory"));
        let repo_owner = js_string(skill_input.get("repoOwner"));
        let repo_name = js_string(skill_input.get("repoName"));
        let repo_branch = {
            let branch = js_string(skill_input.get("repoBranch"));
            if branch.is_empty() {
                "main".to_string()
            } else {
                branch
            }
        };
        if repo_owner.is_empty() || repo_name.is_empty() {
            return Err(SkillError::coded(
                "invalid_input",
                "Missing GitHub repository information",
            ));
        }
        let source_dir = sanitize_relative_path(&directory_input);
        // GitHub 来源的 skill 即使 sourceDirectory 嵌套也沿用扁平 installName。
        let install_name = source_dir.as_deref().and_then(install_name_from_directory);
        let (source_dir, install_name) = match (source_dir, install_name) {
            (Some(dir), Some(name)) => (dir, name),
            _ => {
                return Err(SkillError::coded(
                    "invalid_input",
                    "Invalid skill directory",
                ))
            }
        };
        Ok(Self {
            repo_owner,
            repo_name,
            repo_branch,
            source_dir,
            install_name,
        })
    }

    fn check_owner(&self, registry: &Registry) -> SkillResult<()> {
        let Self {
            repo_owner,
            repo_name,
            install_name,
            ..
        } = self;
        let new_repo = format!("{repo_owner}/{repo_name}").to_lowercase();
        let conflict = registry
            .skills
            .iter()
            .find(|entry| {
                let dir = js_string(entry.get("directory"));
                let repo = format!(
                    "{}/{}",
                    js_string(entry.get("repoOwner")),
                    js_string(entry.get("repoName"))
                )
                .to_lowercase();
                eq_ignore_case(&dir, install_name) && repo != new_repo
            })
            .map(|entry| {
                (
                    js_string(entry.get("repoOwner")),
                    js_string(entry.get("repoName")),
                )
            });
        if let Some((owner, name)) = conflict {
            return Err(SkillError::coded(
                "conflict",
                format!("Skill directory \"{install_name}\" is already managed by {owner}/{name}"),
            ));
        }

        Ok(())
    }

    async fn resolve(&mut self, client: &reqwest::Client) -> SkillResult<Vec<Value>> {
        let (branch, tree) =
            get_repo_tree(client, &self.repo_owner, &self.repo_name, &self.repo_branch).await?;
        // skills.sh 的 id 未必等于仓库里的目录名（`vercel-react-best-practices`
        // 在 vercel-labs/agent-skills 里是 `skills/react-best-practices`）：给定
        // 目录没有 SKILL.md 时按同一套对齐规则再解析一次，别让安装死在一个
        // 目录名上（详情面板的远端 SKILL.md 读的是同一份树）。
        let Some(source_dir) = resolve_existing_skill_dir(&tree, &self.source_dir) else {
            return Err(SkillError::coded(
                "invalid_input",
                "SKILL.md not found in selected directory",
            ));
        };
        self.repo_branch = branch;
        self.source_dir = source_dir;
        Ok(tree)
    }

    async fn download(
        &self,
        client: &reqwest::Client,
        files: &[&Value],
        dest: &Path,
    ) -> SkillResult<()> {
        let Self {
            repo_owner,
            repo_name,
            repo_branch: branch,
            source_dir,
            ..
        } = self;
        let temp = tmp_dir().join(staging_name());
        stage_install(&temp, dest, async {
            for entry in files {
                let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
                let relative = if path == source_dir {
                    Path::new(path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    path[source_dir.len() + 1..].to_string()
                };
                let Some(safe_relative) = sanitize_relative_path(&relative) else {
                    continue;
                };
                let out = temp.join(&safe_relative);
                if let Some(parent) = out.parent() {
                    ensure_dir(parent)?;
                }
                let text = fetch_text(client, &github_raw_url(repo_owner, repo_name, branch, path))
                    .await?;
                fs::write(&out, text)?;
            }
            Ok(())
        })
        .await
    }
}

fn staging_name() -> String {
    // The install name itself may already use the full filename limit.
    format!("stage-{}", uuid::Uuid::new_v4())
}

struct StagingDir<'a>(&'a Path);

impl Drop for StagingDir<'_> {
    fn drop(&mut self) {
        // Also runs when cancellation drops the transfer before it returns.
        remove_path(self.0);
    }
}

// Promote only a complete download. An interrupted transfer must leave the current copy intact.
async fn stage_install(
    temp: &Path,
    dest: &Path,
    download: impl std::future::Future<Output = SkillResult<()>>,
) -> SkillResult<()> {
    if let Some(parent) = temp.parent() {
        ensure_dir(parent)?;
    }
    fs::create_dir(temp)?;
    let _staging = StagingDir(temp);
    download.await?;
    if let Some(parent) = dest.parent() {
        ensure_dir(parent)?;
    }
    // Keep the last working tree on its own volume until promotion succeeds.
    let backup = dest.with_file_name(format!(".backup-{}", uuid::Uuid::new_v4()));
    let previous = match fs::rename(dest, &backup) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if let Err(error) = fs::rename(temp, dest) {
        if previous {
            fs::rename(&backup, dest).map_err(|rollback| {
                SkillError::other(format!(
                    "Skill install failed ({error}), restore failed ({rollback}), backup: {}",
                    backup.display()
                ))
            })?;
        }
        return Err(error.into());
    }
    if previous {
        remove_path(&backup);
    }
    Ok(())
}

fn check_local_changes(
    registry: &Registry,
    install_name: &str,
    dest: &Path,
    force: bool,
) -> SkillResult<()> {
    // 本地修改保护：托管副本的磁盘哈希与注册表记录不一致时拒绝覆盖，
    // 只有调用方显式带 force（用户在冲突提示里确认更新）才继续。
    if dest.exists() && !force {
        let recorded = registry
            .skills
            .iter()
            .find(|entry| eq_ignore_case(&js_string(entry.get("directory")), install_name))
            .and_then(|entry| entry.get("contentHash"))
            .and_then(Value::as_str)
            .filter(|hash| !hash.is_empty())
            .map(str::to_string);
        if let Some(recorded) = recorded {
            if hash_directory(dest) != recorded {
                return Err(SkillError::coded(
                    "conflict",
                    "The managed copy has local changes; reinstalling would overwrite them",
                ));
            }
        }
    }
    Ok(())
}

fn installed_metadata(dest: &Path, skill_input: &Value, install_name: &str) -> SkillMetadata {
    let skill_name_input = js_string(skill_input.get("name"));
    let skill_description_input = js_string(skill_input.get("description"));
    // 从落盘 SKILL.md（优先大写，其次 skill.md）重读 name/description。
    let marker = find_skill_marker(dest);
    let skill_md = marker.and_then(|m| read_text(&m)).unwrap_or_default();
    let fallback_name = if skill_name_input.is_empty() {
        install_name.to_string()
    } else {
        skill_name_input
    };
    let metadata = read_skill_metadata(&skill_md, &fallback_name);
    let description = if metadata.description.is_empty() {
        skill_description_input
    } else {
        metadata.description
    };
    SkillMetadata {
        name: metadata.name,
        description,
    }
}

fn replace_record(
    registry: &mut Registry,
    id: &str,
    install_name: &str,
    installed: &Map<String, Value>,
) {
    registry.skills.retain(|entry| {
        entry.get("id").and_then(Value::as_str) != Some(id)
            && !eq_ignore_case(&js_string(entry.get("directory")), install_name)
    });
    registry.skills.push(Value::Object(installed.clone()));
}

/// upstream installSkill：GitHub tree → tmp 下载 → rename 进 SSOT → registry → sync targets。
pub(in crate::skills_hub) async fn install_skill(
    skill_input: &Value,
    target_ids: &[String],
    force: bool,
) -> SkillResult<Value> {
    let mut source = RemoteSource::parse(skill_input)?;
    validate_targets(target_ids)?;
    let mut registry = read_registry();
    source.check_owner(&registry)?;
    let client = http_client()?;
    let tree = source.resolve(&client).await?;
    let files = skill_dir_files(&tree, &source.source_dir);
    let dest = managed_skill_path(&source.install_name)?;
    check_local_changes(&registry, &source.install_name, &dest, force)?;
    source.download(&client, &files, &dest).await?;

    let RemoteSource {
        repo_owner,
        repo_name,
        repo_branch: branch,
        source_dir,
        install_name,
    } = source;
    let metadata = installed_metadata(&dest, skill_input, &install_name);
    let selected_targets: Vec<String> = target_ids.to_vec();

    let id = format!("{repo_owner}/{repo_name}:{source_dir}");
    let mut installed = Map::new();
    installed.insert("id".to_string(), json!(id));
    installed.insert("key".to_string(), json!(id));
    installed.insert("name".to_string(), json!(metadata.name));
    installed.insert("description".to_string(), json!(metadata.description));
    installed.insert("directory".to_string(), json!(install_name));
    installed.insert("sourceDirectory".to_string(), json!(source_dir));
    // readmeUrl 恒用大写 SKILL.md（与 upstream 一致）。
    installed.insert(
        "readmeUrl".to_string(),
        json!(github_doc_url(
            &repo_owner,
            &repo_name,
            &branch,
            &format!("{source_dir}/SKILL.md")
        )),
    );
    installed.insert("repoOwner".to_string(), json!(repo_owner));
    installed.insert("repoName".to_string(), json!(repo_name));
    installed.insert("repoBranch".to_string(), json!(branch));
    installed.insert("installedAt".to_string(), json!(now_ms()));
    installed.insert("contentHash".to_string(), json!(hash_directory(&dest)));
    if let Some(signature) = source_signature_from_tree(&tree, &source_dir) {
        installed.insert("sourceSignature".to_string(), json!(signature));
    }
    installed.insert("targets".to_string(), json!(&selected_targets));

    replace_record(&mut registry, &id, &install_name, &installed);
    save_registry(&registry)?;

    let (_, target_results) = sync_targets_with_results(&install_name, &selected_targets);
    append_activity(json!({
        "action": "install",
        "name": installed.get("name").cloned().unwrap_or(Value::Null),
        "directory": install_name,
        "targets": &selected_targets,
        "source": format!("{repo_owner}/{repo_name}"),
    }));
    let mut skill = installed;
    skill.insert("managed".to_string(), json!(true));
    Ok(json!({"ok": true, "skill": Value::Object(skill), "targetResults": target_results}))
}

#[cfg(test)]
mod tests;
