//! A confirmed cross-provider continuation creates a separate local rollout.
//! No turn, CLI, hook or provider request runs while creating the branch.

use super::{landing::copy_codex_rollout, ForkAnchor, ForkPlan};
use crate::config::{self, ProviderSection};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub(super) const CHANNEL_CHANGED: &str = "CCGUI_CODEX_CHANNEL_CHANGED";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CodexForkChannel {
    /// GUI channel selected for this session.
    pub(super) provider_id: String,
    /// Native ID reported by config/read during the failed resume.
    pub(super) model_provider: String,
}

impl CodexForkChannel {
    pub(super) fn validate(
        &self,
        engine: &str,
        anchor: Option<&ForkAnchor>,
        section: &ProviderSection,
    ) -> Result<(), String> {
        let id = self.provider_id.as_str();
        if engine != "codex"
            || anchor.is_some()
            || id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            || id == config::DISABLED_PROVIDER_ID
            || section.current.as_deref() == Some(config::DISABLED_PROVIDER_ID)
            || self.model_provider.trim().is_empty()
            || self.model_provider.len() > 256
            || self.model_provider.chars().any(char::is_control)
        {
            return Err(CHANNEL_CHANGED.into());
        }
        // The CLI resolves profiles and workspace layers for the native
        // channel. Recheck its effective ID at send time in the same process
        // as thread/resume. Never assume "official" always means "openai".
        if !config::is_official_provider(id) {
            let (_, provider) = config::find_provider(section, id)?.ok_or(CHANNEL_CHANGED)?;
            let env = crate::provider_files::channel_env("codex", provider)?;
            let config = crate::engine::codex::channel_config(provider, &env)?;
            if let Some(selected) = config.get("model_provider") {
                if selected.as_str() != Some(self.model_provider.as_str()) {
                    return Err(CHANNEL_CHANGED.into());
                }
            }
        }
        Ok(())
    }

    pub(super) fn copy_history(
        &self,
        db: &crate::db::Db,
        plan: &ForkPlan,
    ) -> Result<PathBuf, String> {
        let source =
            crate::history::reader::session_meta_by_id(db, "codex", &plan.source_session_id)?
                .ok_or("CCGUI_SESSION_NOT_FOUND")?;
        // An imported thread may not have its own preference yet. Use the
        // same fallback as engineCurrents and pin it on the new branch.
        let selected = match source.provider {
            Some(id) => id,
            None => config::read_config()?
                .codex
                .current
                .filter(|id| !id.trim().is_empty())
                .unwrap_or_else(|| config::LOCAL_PROVIDER_ID.to_owned()),
        };
        if selected.trim() != self.provider_id {
            return Err(CHANNEL_CHANGED.into());
        }
        copy_codex_rollout(
            Path::new(&source.file_path),
            &plan.target_session_id,
            usize::MAX,
            Some((&plan.source_session_id, &self.model_provider)),
        )
    }
}
