use super::*;

// ------------------------------------------------------------ validation ---

pub(super) fn validate_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    let len = trimmed.chars().count();
    if len == 0 {
        return Err("Bot name is required".to_string());
    }
    if len > MAX_NAME_CHARS {
        return Err("Bot name must be 1-64 characters".to_string());
    }
    Ok(trimmed.to_string())
}

pub(super) fn validate_optional(
    value: Option<String>,
    max: usize,
    what: &str,
) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim().to_string();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max {
        return Err(format!("Bot {what} must be at most {max} characters"));
    }
    Ok(Some(trimmed))
}

pub(super) fn validate_prose(value: Option<String>) -> Result<String, String> {
    let Some(value) = value else {
        return Ok(String::new());
    };
    if value.chars().count() > MAX_PROSE_CHARS {
        return Err("Bot text must be less than 100,000 characters".to_string());
    }
    Ok(value)
}

/// Slug: ASCII letters/digits kept, everything else collapsed to `-`. A name
/// with no ASCII at all (e.g. pure Chinese) has no slug source here — the
/// frontend supplies a pinyin/user-edited one, and this falls back to a short
/// random suffix so the value is always usable and unique.
pub(super) fn slug_base(name: &str, id: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !out.is_empty() && !dash {
            out.push('-');
            dash = true;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        return format!("bot-{}", id.chars().take(6).collect::<String>());
    }
    out.chars().take(SLUG_MAX_CHARS).collect()
}

/// Slug validation for values that come from the frontend (user-edited).
pub(super) fn validate_slug(slug: &str) -> Result<String, String> {
    let trimmed = slug.trim().trim_start_matches('@').to_lowercase();
    if trimmed.is_empty() {
        return Err("Bot slug is required".to_string());
    }
    if trimmed.chars().count() > SLUG_MAX_CHARS {
        return Err("Bot slug must be at most 48 characters".to_string());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("Bot slug may only contain a-z, 0-9, '-' and '_'".to_string());
    }
    Ok(trimmed)
}

/// The nine paper silhouettes and sixteen expressions the engine ships. An
/// unknown value is dropped rather than rejected: a stale config from a newer
/// version degrades to the default look instead of breaking the whole bot.
pub(super) const FOLD_SHAPES: [&str; 9] = [
    "slender", "pocket", "petal", "flower", "star", "heart", "cloud", "diamond", "shield",
];
const EYES: [&str; 16] = [
    "neutral",
    "happy",
    "angry",
    "thinking",
    "shook",
    "curious",
    "wink",
    "sleepy",
    "sad",
    "worried",
    "skeptical",
    "focused",
    "excited",
    "calm",
    "shy",
    "confused",
];

fn known(value: &Option<String>, allowed: &[&str]) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|v| allowed.contains(v))
        .map(str::to_string)
}

fn clamp_range(value: Option<f64>, min: f64, max: f64) -> Option<f64> {
    value.filter(|v| v.is_finite()).map(|v| v.clamp(min, max))
}

pub(super) fn validate_avatar(avatar: &BotAvatar) -> Result<BotAvatar, String> {
    let kind = match avatar.kind.as_str() {
        "" => "generated",
        other @ ("generated" | "emoji" | "image") => other,
        other => return Err(format!("Unknown avatar type: {other}")),
    };
    let mut out = avatar.clone();
    out.kind = kind.to_string();
    out.value = out
        .value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    out.fold_shape = known(&out.fold_shape, &FOLD_SHAPES);
    out.eyes = known(&out.eyes, &EYES);
    out.hue = clamp_range(out.hue, 0.0, 360.0);
    out.saturation = clamp_range(out.saturation, 0.0, 100.0);
    out.lightness = clamp_range(out.lightness, 5.0, 95.0);
    // Legacy fields are read-only: never persist them again.
    out.shape = None;
    out.color = None;
    out.face = None;
    if kind == "emoji" && out.value.is_none() {
        // An emoji avatar without a glyph would render as nothing; keep the
        // row valid by falling back to the generated look.
        out.kind = "generated".to_string();
    }
    if kind == "image" && out.value.is_none() {
        out.kind = "generated".to_string();
    }
    Ok(out)
}

pub(super) fn validate_runtime(runtime: &BotRuntime) -> Result<BotRuntime, String> {
    let kind = match runtime.kind.as_str() {
        "" => "direct".to_string(),
        other @ ("direct" | "claude-code" | "codex") => other.to_string(),
        other => return Err(format!("Unknown runtime: {other}")),
    };
    let permission = match runtime.permission_mode.as_str() {
        "" => "ask".to_string(),
        other @ ("ask" | "auto-safe" | "full") => other.to_string(),
        other => return Err(format!("Unknown permission mode: {other}")),
    };
    Ok(BotRuntime {
        kind,
        model: runtime
            .model
            .clone()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        cwd: runtime
            .cwd
            .clone()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        extra_args: runtime
            .extra_args
            .iter()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect(),
        permission_mode: permission,
    })
}

pub(super) fn sanitize_capabilities(caps: &BotCapabilities) -> BotCapabilities {
    let clean = |values: &Vec<String>| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for value in values {
            let trimmed = value.trim();
            if trimmed.is_empty() || out.iter().any(|v| v == trimmed) {
                continue;
            }
            out.push(trimmed.to_string());
        }
        out
    };
    BotCapabilities {
        skills: clean(&caps.skills),
        tools: clean(&caps.tools),
        mcp_servers: clean(&caps.mcp_servers),
    }
}
