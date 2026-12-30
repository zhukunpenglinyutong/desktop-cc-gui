use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocaleArgs {
    locale: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltInAgentIdArgs {
    agent_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltInAgentEnabledArgs {
    agent_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuiltInAgentDivisionEnabledArgs {
    division_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptsCreateArgs {
    path: String,
    scope: String,
    name: String,
    description: Option<String>,
    argument_hint: Option<String>,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptPathArgs {
    path: String,
    prompt_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptUpdateArgs {
    path: String,
    prompt_path: String,
    updates: crate::prompts::PromptUpdates,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PromptMoveArgs {
    path: String,
    prompt_path: String,
    scope: String,
}

routes! {
    Prompts(app) async;

    // built-in agent catalog (agency-agents pack)
    list_built_in_agents(a: LocaleArgs) =>
        ser(crate::agent_catalog::list_built_in_agents(a.locale, app.clone()).await),
    set_built_in_agent_enabled(a: BuiltInAgentEnabledArgs) =>
        ser(
            crate::agent_catalog::set_built_in_agent_enabled(a.agent_id, a.enabled, app.clone())
                .await,
        ),
    set_built_in_agent_division_enabled(a: BuiltInAgentDivisionEnabledArgs) =>
        ser(crate::agent_catalog::set_built_in_agent_division_enabled(
            a.division_id,
            a.enabled,
            app.clone(),
        )
        .await),
    get_built_in_agent_prompt(a: BuiltInAgentIdArgs) =>
        ser(crate::agent_catalog::get_built_in_agent_prompt(a.agent_id, app.clone()).await),
    resolve_enabled_built_in_agent(a: BuiltInAgentIdArgs) =>
        ser(crate::agent_catalog::resolve_enabled_built_in_agent(a.agent_id, app.clone()).await),
    prompts_list(a: PathArgs) => ser(crate::prompts::prompts_list(app.state(), a.path).await),
    prompts_dirs(a: PathArgs) => ser(crate::prompts::prompts_dirs(app.state(), a.path).await),
    prompts_create(a: PromptsCreateArgs) =>
        ser(crate::prompts::prompts_create(
            app.state(),
            a.path,
            a.scope,
            a.name,
            a.description,
            a.argument_hint,
            a.content,
        )
        .await),
    prompts_update(a: PromptUpdateArgs) =>
        ser(crate::prompts::prompts_update(app.state(), a.path, a.prompt_path, a.updates).await),
    prompts_delete(a: PromptPathArgs) =>
        ser(crate::prompts::prompts_delete(app.state(), a.path, a.prompt_path).await),
    prompts_move(a: PromptMoveArgs) =>
        ser(crate::prompts::prompts_move(app.state(), a.path, a.prompt_path, a.scope).await),
}
