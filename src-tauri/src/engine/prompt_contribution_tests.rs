use super::*;

#[cfg(windows)]
#[test]
fn local_non_argv_transports_keep_large_rewind_context_inline() {
    let text = "历史 😀".repeat(1600);
    for engine in [
        "claude", "codex", "opencode", "pi", "omp", "kimi", "minimax", "qoder", "grok",
        "codebuddy", "dsh",
    ] {
        let mut parts = [PromptContribution {
            id: prompt::REWIND_CONTEXT_ID.into(),
            content: text.clone(),
            placement: PromptPlacement::RequestTail,
            visibility: "internal".into(),
            persistence: "turn".into(),
        }];
        fit_rewind_context_in_argv(engine, "edited", &mut parts).unwrap();
        assert_eq!(parts[0].content, text, "{engine}");
    }
}

#[test]
fn internal_contributions_append_after_the_visible_prompt_in_stable_order() {
    let prompt = effective_prompt(
        "visible",
        vec![
            PromptContribution {
                id: "system".into(),
                content: "system context".into(),
                placement: PromptPlacement::SystemTail,
                visibility: "internal".into(),
                persistence: "turn".into(),
            },
            PromptContribution {
                id: "request".into(),
                content: "request context".into(),
                placement: PromptPlacement::RequestTail,
                visibility: "internal".into(),
                persistence: "turn".into(),
            },
        ],
    );

    assert_eq!(
        prompt,
        "visible\n\n[CCGUI internal system-tail]\nsystem context\n\n[CCGUI internal request-tail]\nrequest context"
    );
}
