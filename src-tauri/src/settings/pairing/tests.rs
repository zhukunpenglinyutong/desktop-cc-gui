use super::*;

/// The key box shows `--------` while authorization is off; a placeholder
/// (or an empty field, or no configured key at all) must never pair.
#[test]
fn pairing_key_rejects_placeholders() {
    assert!(pairing_key_matches("BCDF2345", "bcdf2345"));
    assert!(!pairing_key_matches("BCDF2345", "--------"));
    assert!(!pairing_key_matches("BCDF2345", ""));
    assert!(!pairing_key_matches("", "--------"));
    assert!(!pairing_key_matches("", ""));
    assert!(!pairing_key_matches("BCDF2345", "BCDF2346"));
}

/// The property the relay's whole gate rests on: a code opens exactly one
/// pairing. The second device replaying the same string must be turned
/// away, and the switch being off must admit nobody at all.
#[test]
fn a_pairing_key_is_spent_by_the_first_device() {
    let mut settings = AppSettings {
        web_auth_enabled: true,
        web_auth_key: Some("BCDF2345".to_string()),
        ..AppSettings::default()
    };

    assert!(
        spend_pair_key(&mut settings, "bcdf2345"),
        "the first device pairs"
    );
    let fresh = settings.web_auth_key.clone().unwrap();
    assert_ne!(fresh, "BCDF2345", "pairing mints a new code");
    assert!(
        !spend_pair_key(&mut settings, "BCDF2345"),
        "the spent code never pairs a second device"
    );
    assert_eq!(
        settings.web_auth_key.as_deref(),
        Some(fresh.as_str()),
        "a rejected attempt leaves the live code alone"
    );

    settings.web_auth_enabled = false;
    assert!(
        !spend_pair_key(&mut settings, &fresh),
        "with the switch off there is nothing to pair with"
    );
}
