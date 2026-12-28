//! GitHub install: validate the request and protect local edits before replacing the managed copy.
use super::super::{
    core::*, discover::*, fsutil::*, http::*, registry::*, scan::*, target_sync::*,
};
use super::promotion::{promote_install, staging_name, StagingDir};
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

    fn id(&self) -> String {
        format!("{}/{}:{}", self.repo_owner, self.repo_name, self.source_dir)
    }

    // Discovery may offer a short alias. An update uses the resolved source
    // directory, but the managed directory must stay at its original location.
    fn reuse_registered_name(&mut self, registry: &Registry) -> SkillResult<()> {
        let id = self.id();
        if let Some(index) = find_skill_position(&registry.skills, &id) {
            let name = js_string(registry.skills[index].get("directory"));
            self.install_name = sanitize_path_segment(&name)
                .filter(|name| !name.starts_with('.'))
                .ok_or_else(|| {
                    SkillError::coded("stale_install", "Invalid registered directory")
                })?;
        }
        Ok(())
    }

    fn check_owner(&self, registry: &Registry) -> SkillResult<()> {
        let Self {
            repo_owner,
            repo_name,
            install_name,
            ..
        } = self;
        check_directory_overlap(registry, install_name)?;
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
                "stale_install",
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
        temp: &Path,
    ) -> SkillResult<()> {
        let Self {
            repo_owner,
            repo_name,
            repo_branch: branch,
            source_dir,
            ..
        } = self;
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
            let text =
                fetch_text(client, &github_raw_url(repo_owner, repo_name, branch, path)).await?;
            fs::write(&out, text)?;
        }
        Ok(())
    }
}

async fn stage_download(
    temp: &Path,
    download: impl std::future::Future<Output = SkillResult<()>>,
) -> SkillResult<StagingDir<'_>> {
    let staging = StagingDir::new(temp)?;
    download.await?;
    Ok(staging)
}

fn destination_hash(dest: &Path) -> SkillResult<Option<String>> {
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.is_dir() => complete_directory_hash(dest).map(Some).ok_or_else(|| {
            SkillError::coded(
                "stale_install",
                "Cannot verify every file in the managed skill directory",
            )
        }),
        Ok(_) => Err(SkillError::coded(
            "stale_install",
            "Invalid managed skill directory",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn check_local_changes(
    registry: &Registry,
    install_name: &str,
    dest: &Path,
    force: bool,
) -> SkillResult<Option<String>> {
    let current = destination_hash(dest)?;
    // 本地修改保护：托管副本的磁盘哈希与注册表记录不一致时拒绝覆盖，
    // 只有调用方显式带 force（用户在冲突提示里确认更新）才继续。
    if current.is_some() {
        let owner = registry
            .skills
            .iter()
            .find(|entry| {
                trashed_at_of(entry).is_none()
                    && eq_ignore_case(&js_string(entry.get("directory")), install_name)
            })
            .ok_or_else(|| {
                SkillError::coded(
                    "stale_install",
                    "Cannot replace an unmanaged skill directory",
                )
            })?;
        let recorded = owner
            .get("contentHash")
            .and_then(Value::as_str)
            .filter(|hash| !hash.is_empty());
        // A legacy record without a baseline cannot prove the files are unchanged.
        if !force && current.as_deref() != recorded {
            return Err(SkillError::coded(
                "conflict",
                "The managed copy may have local changes; reinstalling would overwrite them",
            ));
        }
    }
    Ok(current)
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

fn replaces(entry: &Value, id: &str, install_name: &str) -> bool {
    entry.get("id").and_then(Value::as_str) == Some(id)
        || eq_ignore_case(&js_string(entry.get("directory")), install_name)
}

fn replace_record(
    registry: &mut Registry,
    id: &str,
    install_name: &str,
    installed: &Map<String, Value>,
) {
    registry
        .skills
        .retain(|entry| !replaces(entry, id, install_name));
    registry.skills.push(Value::Object(installed.clone()));
}

struct PendingInstall {
    source: RemoteSource,
    previous: Vec<Value>,
    previous_hash: Option<String>,
}

impl PendingInstall {
    fn begin(mut source: RemoteSource, force: bool) -> SkillResult<Self> {
        let (_guard, registry) = registry_for_update()?;
        source.reuse_registered_name(&registry)?;
        source.check_owner(&registry)?;
        if is_bundled_skill_name(&source.install_name) || source.install_name.starts_with('.') {
            return Err(SkillError::coded(
                "stale_install",
                "Reserved skill directory",
            ));
        }
        let dest = managed_skill_path(&source.install_name)?;
        let previous_hash = check_local_changes(&registry, &source.install_name, &dest, force)?;
        Ok(Self {
            source,
            previous: registry.skills,
            previous_hash,
        })
    }

    fn commit(
        &self,
        temp: &Path,
        skill_input: &Value,
        target_ids: &[String],
        tree: &[Value],
    ) -> SkillResult<Value> {
        let RemoteSource {
            repo_owner,
            repo_name,
            repo_branch: branch,
            source_dir,
            install_name,
        } = &self.source;
        let metadata = installed_metadata(temp, skill_input, install_name);
        let id = self.source.id();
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
                repo_owner,
                repo_name,
                branch,
                &format!("{source_dir}/SKILL.md")
            )),
        );
        installed.insert("repoOwner".to_string(), json!(repo_owner));
        installed.insert("repoName".to_string(), json!(repo_name));
        installed.insert("repoBranch".to_string(), json!(branch));
        installed.insert("installedAt".to_string(), json!(now_ms()));
        let content_hash = complete_directory_hash(temp).ok_or_else(|| {
            SkillError::coded("stale_install", "Cannot verify the downloaded skill")
        })?;
        installed.insert("contentHash".to_string(), json!(content_hash));
        if let Some(signature) = source_signature_from_tree(tree, source_dir) {
            installed.insert("sourceSignature".to_string(), json!(signature));
        }
        installed.insert("targets".to_string(), json!(target_ids));

        // Unrelated writes survive the download. Even force only authorizes the
        // version seen at confirmation, never an edit or uninstall during transfer.
        let (_guard, mut registry) = registry_for_update()?;
        self.source.check_owner(&registry)?;
        let dest = managed_skill_path(install_name)?;
        let matches = |entry: &&Value| replaces(entry, &id, install_name);
        // The resolved repository path and managed directory must still
        // identify the same record. Never discard a second alias or source.
        if registry.skills.iter().filter(matches).any(|entry| {
            js_string(entry.get("directory")) != *install_name
                || entry
                    .get("sourceDirectory")
                    .and_then(Value::as_str)
                    .is_some_and(|old| !old.is_empty() && old != source_dir)
        }) {
            return Err(SkillError::coded(
                "stale_install",
                "The skill source or directory changed",
            ));
        }
        if !registry
            .skills
            .iter()
            .filter(matches)
            .eq(self.previous.iter().filter(matches))
            || destination_hash(&dest)? != self.previous_hash
        {
            return Err(SkillError::coded(
                "stale_install",
                "This skill changed during download. Retry the installation.",
            ));
        }
        let owner = self
            .previous
            .iter()
            .find(|entry| eq_ignore_case(&js_string(entry.get("directory")), install_name))
            .map(TargetOwner::existing)
            .unwrap_or_default();
        owner.validate(install_name, target_ids)?;
        replace_record(&mut registry, &id, install_name, &installed);
        promote_install(temp, &dest, || save_registry(&registry))?;

        let (_, target_results) = sync_targets_with_results(install_name, target_ids, owner);
        append_activity(json!({
            "action": "install",
            "name": installed.get("name").cloned().unwrap_or(Value::Null),
            "directory": install_name,
            "targets": target_ids,
            "source": format!("{repo_owner}/{repo_name}"),
        }));
        let mut skill = installed;
        skill.insert("managed".to_string(), json!(true));
        Ok(json!({"ok": true, "skill": Value::Object(skill), "targetResults": target_results}))
    }
}

/// The network transfer owns only the new staging directory, never a write lock.
pub(in crate::skills_hub) async fn install_skill(
    skill_input: &Value,
    target_ids: &[String],
    force: bool,
) -> SkillResult<Value> {
    let source = RemoteSource::parse(skill_input)?;
    validate_targets(target_ids)?;
    let mut pending = PendingInstall::begin(source, force)?;
    let client = http_client()?;
    let tree = pending.source.resolve(&client).await?;
    let files = skill_dir_files(&tree, &pending.source.source_dir);
    let temp = tmp_dir().join(staging_name());
    let _staging = stage_download(&temp, pending.source.download(&client, &files, &temp)).await?;
    pending.commit(&temp, skill_input, target_ids, &tree)
}

#[cfg(test)]
mod tests;
