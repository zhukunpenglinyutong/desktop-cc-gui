use super::Route::Prompts;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    ListBuiltInAgents,
    SetBuiltInAgentEnabled,
    SetBuiltInAgentDivisionEnabled,
    GetBuiltInAgentPrompt,
    ResolveEnabledBuiltInAgent,
    List,
    Dirs,
    Create,
    Update,
    Delete,
    Move,
}

pub(super) const ROUTES: &[(&str, Route)] = &[
    ("list_built_in_agents", Prompts(Action::ListBuiltInAgents)),
    (
        "set_built_in_agent_enabled",
        Prompts(Action::SetBuiltInAgentEnabled),
    ),
    (
        "set_built_in_agent_division_enabled",
        Prompts(Action::SetBuiltInAgentDivisionEnabled),
    ),
    (
        "get_built_in_agent_prompt",
        Prompts(Action::GetBuiltInAgentPrompt),
    ),
    (
        "resolve_enabled_built_in_agent",
        Prompts(Action::ResolveEnabledBuiltInAgent),
    ),
    ("prompts_list", Prompts(Action::List)),
    ("prompts_dirs", Prompts(Action::Dirs)),
    ("prompts_create", Prompts(Action::Create)),
    ("prompts_update", Prompts(Action::Update)),
    ("prompts_delete", Prompts(Action::Delete)),
    ("prompts_move", Prompts(Action::Move)),
];

pub(super) async fn invoke(
    action: Action,
    app: &tauri::AppHandle,
    raw: Value,
) -> Result<Value, String> {
    match action {
        // built-in agent catalog (agency-agents pack)
        Action::ListBuiltInAgents => {
            let a: LocaleArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::list_built_in_agents(a.locale, app.clone()).await)
        }
        Action::SetBuiltInAgentEnabled => {
            let a: BuiltInAgentEnabledArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::set_built_in_agent_enabled(
                a.agent_id,
                a.enabled,
                app.clone(),
            )
            .await)
        }
        Action::SetBuiltInAgentDivisionEnabled => {
            let a: BuiltInAgentDivisionEnabledArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::set_built_in_agent_division_enabled(
                a.division_id,
                a.enabled,
                app.clone(),
            )
            .await)
        }
        Action::GetBuiltInAgentPrompt => {
            let a: BuiltInAgentIdArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::get_built_in_agent_prompt(a.agent_id, app.clone()).await)
        }
        Action::ResolveEnabledBuiltInAgent => {
            let a: BuiltInAgentIdArgs = parse_args(&raw)?;
            ser(crate::agent_catalog::resolve_enabled_built_in_agent(a.agent_id, app.clone()).await)
        }
        Action::List => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_list(app.state(), a.path).await)
        }
        Action::Dirs => {
            let a: PathArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_dirs(app.state(), a.path).await)
        }
        Action::Create => {
            let a: PromptsCreateArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_create(
                app.state(),
                a.path,
                a.scope,
                a.name,
                a.description,
                a.argument_hint,
                a.content,
            )
            .await)
        }
        Action::Update => {
            let a: PromptUpdateArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_update(app.state(), a.path, a.prompt_path, a.updates).await)
        }
        Action::Delete => {
            let a: PromptPathArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_delete(app.state(), a.path, a.prompt_path).await)
        }
        Action::Move => {
            let a: PromptMoveArgs = parse_args(&raw)?;
            ser(crate::prompts::prompts_move(app.state(), a.path, a.prompt_path, a.scope).await)
        }
    }
}
