//! Skills hub 后端：从参考项目 desktop-cc-gui 的 Rust 移植 `skills_hub/` 迁移而来
//! （MIT，Copyright (c) 2026 Thomas Ricouard / zhukunpenglinyutong（朱昆鹏）），
//! 上游可溯源到 TokenTracker 的 `skills-manager.js` / `skill-usage.js`（MIT）。
//!
//! 与参考实现的差异（均为适配本仓库）：
//! 1. SSOT 根目录为本应用数据目录下的 `skills-hub/`（`paths::app_home()`），
//!    可用 env `CCGUI_SKILLS_HUB_HOME` 覆盖（测试注入点）。参考实现用
//!    `~/.ccgui/skills`，与本应用的可写存储隔离，不共享注册表。
//! 2. 目标引擎首期仅 Claude Code / Codex；引擎目录解析走 `engine::engine_home`
//!    与 `engine::codex_home`，尊重 `CLAUDE_CONFIG_DIR` / `CODEX_HOME` 与设置页
//!    的 Codex 目录覆盖。只出现在 CLI 目录、不属于本应用托管的目标是只读来源
//!    （Codex `.system`、插件缓存、随包分发的内置 skill）。
//! 3. skill_usage 的统计范围固定为 Claude Code 会话转录
//!    （`<claude home>/projects/**/*.jsonl`），响应带 scope 字段说明；Codex
//!    没有可可靠读取的 Skill 调用记录，不可用时显示"暂无可用数据"。
//! 4. 删除/卸载入口对只读来源（内置、系统、插件）一律拒绝，保护
//!    `creator_skill.rs` 安装的随包 skill。

use serde_json::{json, Map, Value};
use std::fs;
use std::path::PathBuf;

use super::core::*;
use super::fsutil::*;
use super::registry::*;
use super::scan::*;
use super::target_sync::*;
// ===== mutations：install / uninstall / restore / set_targets / import_local / delete_local =====

mod promotion;
mod remote;
use promotion::{promote_install, staging_name, StagingDir};
pub(super) use remote::install_skill;

/// Move the managed copy into the restore window before detaching any targets.
pub(super) fn uninstall_skill(id: &str) -> SkillResult<Value> {
    uninstall_with_registry(id, save_registry)
}

pub(super) fn uninstall_with_registry(
    id: &str,
    persist: impl FnOnce(&Registry) -> SkillResult<()>,
) -> SkillResult<Value> {
    let (guard, mut registry) = registry_for_update()?;
    let Some(position) = find_skill_position(&registry.skills, id) else {
        return Err(SkillError::coded("not_found", "Managed skill not found"));
    };
    let skill = registry.skills[position].clone();
    if trashed_at_of(&skill).is_some() {
        return Err(SkillError::coded("not_found", "Skill already uninstalled"));
    }
    let directory = js_string(skill.get("directory"));
    check_directory_overlap(&registry, &directory)?;
    let entry_id = skill.get("id").and_then(Value::as_str);
    let ssot_path = managed_skill_path(&directory)?;
    let skill_name = skill.get("name").cloned().unwrap_or(Value::Null);
    registry
        .skills
        .retain(|entry| entry.get("id").and_then(Value::as_str) != entry_id);
    let trash = if ssot_path.try_exists()? {
        ensure_dir(&trash_dir())?;
        // Restore and purge both use the recorded name. Never expand a
        // potentially full-length directory component to form the trash name.
        let trash_name = format!("skill-{}", uuid::Uuid::new_v4());
        let trash_path = trash_dir().join(&trash_name);
        fs::rename(&ssot_path, &trash_path)?;
        let mut trashed = skill.as_object().cloned().unwrap_or_default();
        trashed.insert("trashedAt".to_string(), json!(now_ms()));
        trashed.insert("trashedDirectory".to_string(), json!(trash_name));
        trashed.insert(
            "previousTargets".to_string(),
            skill.get("targets").cloned().unwrap_or_else(|| json!([])),
        );
        trashed.insert("targets".to_string(), json!([]));
        registry.skills.push(Value::Object(trashed));
        Some(trash_path)
    } else {
        None
    };

    if let Err(error) = persist(&registry) {
        if let Some(path) = &trash {
            fs::rename(path, &ssot_path).map_err(|rollback| {
                SkillError::other(format!(
                    "Cannot save uninstall ({error}) or restore skill ({rollback}), backup: {}",
                    path.display()
                ))
            })?;
        }
        return Err(error);
    }
    // Once the registry is updated it no longer yields sourcePath for this
    // skill. Keep using the original entry to protect the user's source copy.
    let all_targets: Vec<String> = TARGETS.iter().map(|target| target.id.to_string()).collect();
    let target_results = remove_targets_with_results(
        &directory,
        &all_targets,
        Some(TargetOwner::existing(&skill)),
    );
    append_activity(json!({"action": "uninstall", "name": skill_name, "directory": directory}));
    if trash.is_some() {
        if let Some(parent) = ssot_path.parent() {
            remove_empty_ancestors(parent, &ssot_dir());
        }
        drop(guard);
        purge_expired_trash();
        return Ok(json!({
            "ok": true,
            "trashed": true,
            "restoreId": skill.get("id").cloned().unwrap_or(Value::Null),
            "ttlMs": TRASH_TTL_MS,
            "targetResults": target_results,
        }));
    }
    Ok(json!({"ok": true, "trashed": false, "targetResults": target_results}))
}

/// upstream restoreSkill：trash 窗口内 rename 回 SSOT 并按 previousTargets 重新 symlink。
pub(super) fn restore_skill(id: &str) -> SkillResult<Value> {
    let (_guard, mut registry) = registry_for_update()?;
    let Some(index) = find_skill_position(&registry.skills, id) else {
        return Err(SkillError::other("Nothing to restore"));
    };
    let skill = registry.skills[index].clone();
    let Some(trashed_at) = trashed_at_of(&skill) else {
        return Err(SkillError::coded("not_found", "Nothing to restore"));
    };
    if now_ms() as f64 - trashed_at > TRASH_TTL_MS as f64 {
        return Err(SkillError::coded("conflict", "Restore window expired"));
    }
    let directory = js_string(skill.get("directory"));
    check_directory_overlap(&registry, &directory)?;
    let trash_path = target_skill_path(&trash_dir(), &js_string(skill.get("trashedDirectory")))
        .ok_or_else(|| SkillError::other("Invalid trash directory"))?;
    let ssot_path = managed_skill_path(&directory)?;
    if !trash_path.exists() {
        return Err(SkillError::coded("not_found", "Trashed copy is missing"));
    }
    if ssot_path.try_exists()? || is_symlink(&ssot_path) {
        return Err(SkillError::coded(
            "conflict",
            "Restore destination already exists",
        ));
    }
    let targets: Vec<String> = skill
        .get("previousTargets")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut restored = skill.as_object().cloned().unwrap_or_default();
    restored.insert("targets".to_string(), json!(&targets));
    restored.remove("trashedAt");
    restored.remove("trashedDirectory");
    restored.remove("previousTargets");
    registry.skills[index] = Value::Object(restored.clone());
    let owner = TargetOwner::existing(&skill);
    owner.validate(&directory, &targets)?;
    promote_install(&trash_path, &ssot_path, || save_registry(&registry))?;
    let (_, target_results) = sync_targets_with_results(&directory, &targets, owner);
    append_activity(json!({
        "action": "restore",
        "name": restored.get("name").cloned().unwrap_or(Value::Null),
        "directory": directory,
        "targets": &targets,
    }));
    restored.insert("managed".to_string(), json!(true));
    Ok(json!({"ok": true, "skill": Value::Object(restored), "targetResults": target_results}))
}

/// upstream setSkillTargets：对新开 target sync、对关闭 target remove。
pub(super) fn set_skill_targets(id: &str, target_ids: &[String]) -> SkillResult<Value> {
    let (_guard, mut registry) = registry_for_update()?;
    let Some(index) = find_skill_position(&registry.skills, id) else {
        return Err(SkillError::other("Managed skill not found"));
    };
    update_targets(&mut registry, index, target_ids)
}

fn update_targets(
    registry: &mut Registry,
    index: usize,
    target_ids: &[String],
) -> SkillResult<Value> {
    let skill = registry.skills[index].clone();
    if trashed_at_of(&skill).is_some() {
        return Err(SkillError::coded("not_found", "Skill already uninstalled"));
    }
    let directory = js_string(skill.get("directory"));
    check_directory_overlap(&registry, &directory)?;
    let owner = TargetOwner::existing(&skill);
    owner.validate(&directory, target_ids)?;
    let mut updated = skill.as_object().cloned().unwrap_or_default();
    updated.insert("targets".to_string(), json!(target_ids));
    registry.skills[index] = Value::Object(updated.clone());
    save_registry(registry)?;
    let target_results = reconcile_local_targets(&directory, target_ids, owner);
    append_activity(json!({
        "action": "set_targets",
        "name": updated.get("name").cloned().unwrap_or(Value::Null),
        "directory": directory,
        "targets": target_ids,
    }));
    updated.insert("managed".to_string(), json!(true));
    Ok(json!({"ok": true, "skill": Value::Object(updated), "targetResults": target_results}))
}

/// upstream findLocalSkillSource：在某 target 下找到含 marker 的源目录。
pub(super) fn find_local_skill_source(directory: &str) -> Option<(PathBuf, String)> {
    let source_dir = sanitize_local_skill_path(directory)?;
    for target in TARGETS.iter() {
        for base_dir in target_dirs(target) {
            let Some(skill_path) = target_skill_path(&base_dir, &source_dir) else {
                continue;
            };
            if find_skill_marker(&skill_path).is_some() {
                return Some((skill_path, target.id.to_string()));
            }
        }
    }
    None
}

fn reuse_local_install(
    registry: &mut Registry,
    index: usize,
    source_dir: &str,
    target_ids: &[String],
) -> SkillResult<Value> {
    let existing = &registry.skills[index];
    if trashed_at_of(existing).is_some() {
        return Err(SkillError::coded(
            "conflict",
            "Restore the trashed skill before importing it",
        ));
    }
    let existing_id = js_string(existing.get("id"));
    let existing_key = js_string(existing.get("key"));
    let id_or_key = if existing_id.is_empty() {
        &existing_key
    } else {
        &existing_id
    };
    if !id_or_key.starts_with("local:") {
        return Err(SkillError::coded(
            "conflict",
            format!(
                "Skill directory \"{source_dir}\" is already managed by another installed skill"
            ),
        ));
    }
    if target_ids.is_empty() {
        let mut skill = existing.as_object().cloned().unwrap_or_default();
        let targets = existing
            .get("targets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        skill.insert("managed".to_string(), json!(true));
        skill.insert("targets".to_string(), Value::Array(targets));
        return Ok(json!({"ok": true, "skill": Value::Object(skill)}));
    }
    update_targets(registry, index, target_ids)
}

fn reconcile_local_targets(
    source_dir: &str,
    selected: &[String],
    owner: TargetOwner<'_>,
) -> Vec<Value> {
    let mut target_results: Vec<Value> = Vec::new();
    for target in TARGETS.iter() {
        if selected.iter().any(|tid| tid == target.id) {
            let result = sync_skill_to_target(source_dir, target.id, owner);
            target_results.push(match result {
                Ok(()) => json!({"target": target.id, "ok": true, "error": Value::Null}),
                Err(error) => json!({"target": target.id, "ok": false, "error": error.to_string()}),
            });
        } else {
            let removed =
                remove_targets_with_results(source_dir, &[target.id.to_string()], Some(owner));
            target_results.extend(removed);
        }
    }
    target_results
}

/// upstream importLocalSkill：把本地 skill 复制（非 symlink）进 SSOT 并登记 `local:<dir>`。
/// 只读来源（内置 / 系统 / 插件）拒绝导入：复制一份到 SSOT 会按同名覆盖
/// 引擎目录里的原物，等于绕过只读保护。
pub(super) fn import_local_skill(directory: &str, target_ids: &[String]) -> SkillResult<Value> {
    let Some(source_dir) = sanitize_local_skill_path(directory) else {
        return Err(SkillError::other("Invalid skill directory"));
    };
    if let Some(kind) = readonly_kind_for_dir(&source_dir) {
        return Err(SkillError::coded(
            "readonly",
            format!(
                "This skill is provided by the app or a plugin ({}); importing it as a managed copy is not supported",
                kind.as_str()
            ),
        ));
    }
    let (_guard, mut registry) = registry_for_update()?;
    check_directory_overlap(&registry, &source_dir)?;
    let existing = registry
        .skills
        .iter()
        .position(|entry| eq_ignore_case(&js_string(entry.get("directory")), &source_dir));
    if let Some(index) = existing {
        return reuse_local_install(&mut registry, index, &source_dir, target_ids);
    }

    let Some((source_path, _target_id)) = find_local_skill_source(&source_dir) else {
        return Err(SkillError::coded("not_found", "Local skill not found"));
    };
    // 记下来源目录：它属于用户，同步/移除/卸载都不得覆盖或删除它。
    let preserved_source = source_path.to_string_lossy().into_owned();
    let dest = managed_skill_path(&source_dir)?;
    validate_targets(target_ids)?;
    if dest.try_exists()? || is_symlink(&dest) {
        return Err(SkillError::coded(
            "conflict",
            "Import destination already exists",
        ));
    }
    let temp = tmp_dir().join(staging_name());
    assert_not_nested(&source_path, &dest)?;
    assert_not_nested(&source_path, &temp)?;
    let _staging = StagingDir::new(&temp)?;
    copy_dir_recursive(&source_path, &temp)?;
    let marker = find_skill_marker(&temp);
    let markdown = marker.and_then(|m| read_text(&m)).unwrap_or_default();
    let fallback = install_name_from_directory(&source_dir).unwrap_or_default();
    let metadata = read_skill_metadata(&markdown, &fallback);
    let discovered: Vec<String> = TARGETS
        .iter()
        .filter(|t| scan_target_skill(&source_dir, t.id))
        .map(|t| t.id.to_string())
        .collect();
    let selected: Vec<String> = if target_ids.is_empty() {
        discovered
    } else {
        target_ids.to_vec()
    };

    let owner = TargetOwner::importing(&source_path);
    owner.validate(&source_dir, &selected)?;
    let local_id = format!("local:{source_dir}");
    let mut skill = Map::new();
    skill.insert("id".to_string(), json!(local_id));
    skill.insert("key".to_string(), json!(local_id));
    skill.insert("name".to_string(), json!(metadata.name));
    skill.insert("description".to_string(), json!(metadata.description));
    skill.insert("directory".to_string(), json!(source_dir));
    skill.insert("sourceDirectory".to_string(), json!(source_dir));
    skill.insert("readmeUrl".to_string(), Value::Null);
    skill.insert("repoOwner".to_string(), Value::Null);
    skill.insert("repoName".to_string(), Value::Null);
    skill.insert("repoBranch".to_string(), Value::Null);
    skill.insert("installedAt".to_string(), json!(now_ms()));
    let content_hash = complete_directory_hash(&temp).unwrap_or_else(|| hash_directory(&temp));
    skill.insert("contentHash".to_string(), json!(content_hash));
    skill.insert("sourcePath".to_string(), json!(preserved_source));
    skill.insert("targets".to_string(), json!(&selected));
    registry.skills.push(Value::Object(skill.clone()));
    promote_install(&temp, &dest, || save_registry(&registry))?;
    let target_results = reconcile_local_targets(&source_dir, &selected, owner);
    append_activity(json!({
        "action": "import",
        "name": skill.get("name").cloned().unwrap_or(Value::Null),
        "directory": source_dir,
        "targets": &selected,
    }));
    skill.insert("managed".to_string(), json!(true));
    Ok(json!({"ok": true, "skill": Value::Object(skill), "targetResults": target_results}))
}

/// upstream deleteLocalSkill：从指定（缺省全部）target 删除本地 skill。
/// 只读来源与受管条目在这里被拒绝：前者是应用/引擎自己的文件，后者必须
/// 走 uninstall 才能保持注册表与磁盘一致。
pub(super) fn delete_local_skill(directory: &str, target_ids: &[String]) -> SkillResult<Value> {
    let Some(install_name) = sanitize_local_skill_path(directory) else {
        return Err(SkillError::other("Invalid skill directory"));
    };
    if let Some(kind) = readonly_kind_for_dir(&install_name) {
        return Err(SkillError::coded(
            "readonly",
            format!(
                "This skill is provided by the app, the engine, or a plugin ({}); it is read-only here",
                kind.as_str()
            ),
        ));
    }
    let (_guard, registry) = registry_for_update()?;
    check_directory_overlap(&registry, &install_name)?;
    let managed = registry.skills.iter().any(|entry| {
        trashed_at_of(entry).is_none()
            && eq_ignore_case(&js_string(entry.get("directory")), &install_name)
    });
    if managed {
        return Err(SkillError::coded(
            "conflict",
            "This skill is managed by the app; uninstall it instead of deleting the engine copies",
        ));
    }
    let selected: Vec<String> = if target_ids.is_empty() {
        TARGETS.iter().map(|target| target.id.to_string()).collect()
    } else {
        target_ids.to_vec()
    };
    validate_targets(&selected)?;
    let target_results = remove_targets_with_results(&install_name, &selected, None);
    append_activity(
        json!({"action": "delete_local", "directory": install_name, "targets": &selected}),
    );
    Ok(json!({"ok": true, "targetResults": target_results}))
}
