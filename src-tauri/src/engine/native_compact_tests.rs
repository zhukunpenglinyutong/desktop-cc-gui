use super::*;

/// Off #1623: the host's compact entry is a driver command only where the
/// engine has one. Everything else must keep receiving the user's prompt.
#[test]
fn only_engines_with_a_native_compact_command_take_the_flag() {
    assert!(honors_native_compact("omp"));
    assert!(honors_native_compact("codex"));
    for engine in ["claude", "pi", "grok", "kimi", "opencode", "qoder"] {
        assert!(!honors_native_compact(engine), "{engine}");
    }
}
