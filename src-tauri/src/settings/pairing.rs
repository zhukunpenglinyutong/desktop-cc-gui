use super::{
    announce_settings, persist_settings_committed, read_settings, settings_write_lock, AppSettings,
};

/// Random 8-character pairing key: no vowels and no look-alikes, so it can
/// be read out loud and typed on a phone without ambiguity.
pub fn generate_pair_key() -> String {
    const ALPHABET: &[u8] = b"23456789BCDFGHJKLMNPQRSTVWXZ";
    let mut out = String::with_capacity(8);
    for _ in 0..8 {
        out.push(ALPHABET[uuid::Uuid::new_v4().as_bytes()[0] as usize % ALPHABET.len()] as char);
    }
    out
}

/// A submitted pairing key is accepted only when one is configured and the two
/// match, case-insensitively (the caller normalises the form field). The cases
/// that must never pass — no key configured, an empty submission, the
/// `--------` the UI shows while authorization is off — are pinned by a test.
pub(crate) fn pairing_key_matches(expected: &str, submitted: &str) -> bool {
    !expected.is_empty() && !submitted.is_empty() && submitted.eq_ignore_ascii_case(expected)
}

/// Spend the pairing key on one device: rotates `settings` in place and
/// answers whether the browser may be admitted. Pure, so the property that
/// matters — a code opens exactly one pairing — is pinned by a test without a
/// running app; `consume_web_auth_key` adds the lock and the disk round-trip.
fn spend_pair_key(settings: &mut AppSettings, submitted: &str) -> bool {
    if !settings.web_auth_enabled {
        return false;
    }
    if !pairing_key_matches(
        settings.web_auth_key.as_deref().unwrap_or_default(),
        submitted,
    ) {
        return false;
    }
    settings.web_auth_key = Some(generate_pair_key());
    true
}

/// Spend the pairing key on one device: compare and rotate under a single
/// lock, so a code is good for exactly one pairing. `false` means the browser
/// must not be admitted — wrong key, or the switch is off and there is nothing
/// to pair with.
pub fn consume_web_auth_key(app: &tauri::AppHandle, submitted: &str) -> Result<bool, String> {
    let _guard = settings_write_lock();
    let mut settings = read_settings()?;
    if !spend_pair_key(&mut settings, submitted) {
        return Ok(false);
    }
    let warning = persist_settings_committed(&mut settings)?;
    announce_settings(app);
    if let Some(warning) = warning {
        eprintln!("[settings] pairing key committed with warning: {warning}");
    }
    Ok(true)
}

/// Rotate the pairing key (only when the switch is on) and tell every surface
/// that settings moved. Used on a timer and by the 换一个 button, so a code
/// never lingers even when nobody pairs with it.
pub fn rotate_web_auth_key(app: &tauri::AppHandle) -> Result<(), String> {
    let _guard = settings_write_lock();
    let mut settings = read_settings()?;
    if !settings.web_auth_enabled {
        return Ok(());
    }
    settings.web_auth_key = Some(generate_pair_key());
    let warning = persist_settings_committed(&mut settings)?;
    announce_settings(app);
    if let Some(warning) = warning {
        eprintln!("[settings] pairing key rotation committed with warning: {warning}");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
