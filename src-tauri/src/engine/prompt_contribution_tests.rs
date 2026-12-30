use super::*;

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
