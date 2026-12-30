use super::{EngineCatalog, EngineModel, ProbedCatalog, LOCAL_CATALOG_TTL};

/// 仅查询正在运行的宿主。失败时让前端保留已有目录。
pub(super) async fn dsh_catalog() -> Result<EngineCatalog, String> {
    let settings = crate::settings::read_settings().unwrap_or_default();
    let origin = crate::dsh_host::configured_origin(&settings);
    dsh_catalog_at(&origin).await
}

pub(super) async fn dsh_catalog_at(origin: &str) -> Result<EngineCatalog, String> {
    let catalog = crate::dsh_host::model_catalog(origin).await?;
    Ok(dsh_catalog_result(&catalog))
}

pub(super) fn dsh_probe(catalog: EngineCatalog) -> ProbedCatalog {
    let cacheable = catalog.authoritative && !catalog.models.is_empty();
    ProbedCatalog {
        catalog,
        ttl: cacheable.then_some(LOCAL_CATALOG_TTL),
        from_probe: cacheable,
    }
}

/// 即使只有一个斜杠，org/two 也可能是某个供应商下的完整模型名。
/// 发送前只使用宿主目录确认的唯一路由，渠道 ID 不参与供应商匹配。
pub(in crate::engine) async fn dsh_selector(
    origin: &str,
    id: &str,
) -> Result<(String, String), String> {
    let raw = crate::dsh_host::model_catalog(origin).await?;
    resolve_dsh_selector(&raw, id)
        .ok_or_else(|| "无法唯一确定 DSH 模型，请从完整目录重新选择供应商和模型".to_string())
}

pub(super) fn resolve_dsh_selector(raw: &serde_json::Value, id: &str) -> Option<(String, String)> {
    let id = id.trim();
    // 旧设置允许在供应商分隔符两侧留空格。模型名内部的斜杠原样保留。
    let legacy = id.split_once('/').and_then(|(provider, model)| {
        (provider != provider.trim() || model != model.trim())
            .then(|| format!("{}/{}", provider.trim(), model.trim()))
    });
    let is_selector = |value: &str| value == id || legacy.as_deref() == Some(value);
    let catalog = dsh_catalog_result(raw);
    if !catalog.authoritative {
        // 失败的供应商也可能包含斜杠，不能只比较第一段。
        if !id.contains('/') || !valid_dsh_groups(raw) {
            return None;
        }
        for failure in raw["failures"].as_array()? {
            // 新旧目录的 ModelCatalogFailure 都使用 id，只有选模回执使用 provider。
            let provider = failure["id"].as_str()?.trim();
            let overlaps = |value: &str| {
                value
                    .strip_prefix(provider)
                    .is_some_and(|s| s.starts_with('/'))
            };
            if provider.is_empty() || overlaps(id) || legacy.as_deref().is_some_and(overlaps) {
                return None;
            }
        }
    }
    let mut routes = catalog.models.iter().filter_map(|entry| {
        let model = entry.id.strip_prefix(&entry.provider)?.strip_prefix('/')?;
        (is_selector(&entry.id) || model == id).then_some((entry, model))
    });
    let (entry, model) = routes.next()?;
    // 不完整目录只能确认显式供应商。失败的供应商也可能有同名模型。
    if !catalog.authoritative && !is_selector(&entry.id) {
        return None;
    }
    routes
        .all(|(other, name)| other.provider == entry.provider && name == model)
        .then(|| (entry.provider.clone(), model.to_owned()))
}

fn valid_dsh_groups(raw: &serde_json::Value) -> bool {
    let valid_id =
        |item: &serde_json::Value| item["id"].as_str().is_some_and(|s| !s.trim().is_empty());
    raw["groups"].as_array().is_some_and(|groups| {
        groups.iter().all(|group| {
            valid_id(group)
                && group["models"]
                    .as_array()
                    .is_some_and(|models| models.iter().all(valid_id))
        })
    })
}

pub(super) fn dsh_catalog_result(catalog: &serde_json::Value) -> EngineCatalog {
    let mut result = EngineCatalog::authoritative(flatten_llm_models(catalog));
    result.authoritative = valid_dsh_groups(catalog)
        && match catalog.get("failures") {
            None => true,
            Some(failures) => failures.as_array().is_some_and(Vec::is_empty),
        };
    result
}

/// 选择器和图片发送共用宿主默认值，顶层配置优先于分组中的默认标记。
pub(in crate::engine) fn dsh_default(catalog: &serde_json::Value) -> Option<(&str, &str)> {
    fn pair<'a>(
        provider: &'a serde_json::Value,
        model: &'a serde_json::Value,
    ) -> Option<(&'a str, &'a str)> {
        let provider = provider.as_str()?.trim();
        let model = model.as_str()?.trim();
        (!provider.is_empty() && !model.is_empty()).then_some((provider, model))
    }
    let default = &catalog["default"];
    pair(&default["provider"], &default["model"]).or_else(|| {
        catalog["groups"].as_array()?.iter().find_map(|group| {
            group["models"].as_array()?.iter().find_map(|model| {
                if model["default"] == true {
                    pair(&group["id"], &model["id"])
                } else {
                    None
                }
            })
        })
    })
}

pub(super) fn flatten_llm_models(catalog: &serde_json::Value) -> Vec<EngineModel> {
    let mut models = Vec::new();
    for group in catalog
        .get("groups")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let provider = group
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim();
        for model in group
            .get("models")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let model_id = model
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            if provider.is_empty() || model_id.is_empty() {
                continue;
            }
            let id = format!("{provider}/{model_id}");
            models.push(EngineModel {
                id,
                name: model
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty() && *name != model_id)
                    .map(str::to_string),
                description: model
                    .get("description")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string),
                provider: provider.to_string(),
                context_window: None,
            });
        }
    }
    if let Some((provider, model)) = dsh_default(catalog) {
        let id = format!("{provider}/{model}");
        if let Some(index) = models
            .iter()
            .position(|m| m.provider == provider && m.id == id)
        {
            let entry = models.remove(index);
            models.insert(0, entry);
        }
    }
    models
}
