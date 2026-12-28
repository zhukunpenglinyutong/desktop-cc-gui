//! Cloudflare account lookup and direct Worker deployment.

use super::{new_relay_key, RelayDeployResult, WORKER_SOURCE};

const API_BASE: &str = "https://api.cloudflare.com/client/v4";
const SCRIPT_NAME: &str = "ccgui-relay";

/// Cloudflare answers every REST call with `{success, errors[], result}`; fold
/// a failure into one readable line instead of leaking a JSON blob.
async fn cf_json(response: reqwest::Response, what: &str) -> Result<serde_json::Value, String> {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    let success = value
        .get("success")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(status.is_success());
    if success && status.is_success() {
        return Ok(value);
    }
    let detail = value
        .get("errors")
        .and_then(|errors| errors.as_array())
        .map(|errors| {
            errors
                .iter()
                .filter_map(|error| error.get("message").and_then(|m| m.as_str()))
                .collect::<Vec<_>>()
                .join("; ")
        })
        .filter(|joined| !joined.is_empty())
        .unwrap_or_else(|| text.chars().take(200).collect());
    Err(format!("{what}失败（HTTP {status}）：{detail}"))
}

/// Account-owned tokens (`cfat_…`) cannot call user-level endpoints at all, so
/// Cloudflare answers `GET /accounts` with "Invalid access token" — a message
/// that sends people chasing permissions they already granted. Name the real
/// problem instead.
const ACCOUNT_TOKEN_NEEDS_ID: &str =
    "这个 Token 是账户令牌（cfat_ 开头），Cloudflare 不允许它列出账户：请在下方填写 Account ID（在 Cloudflare 控制台右侧栏可复制），或改用用户令牌（My Profile → API Tokens 里创建）";

/// Resolve the account to deploy into. An id the caller typed wins outright:
/// account-owned tokens can only ever address `/accounts/{id}/…`, so there is
/// nothing to discover. Without one we ask Cloudflare which accounts the token
/// can see — the user-token path, one field and zero typing.
async fn cf_account(
    client: &reqwest::Client,
    token: &str,
    account_id: Option<&str>,
) -> Result<(String, String), String> {
    if let Some(id) = account_id.map(str::trim).filter(|id| !id.is_empty()) {
        return Ok((id.to_string(), cf_account_name(client, token, id).await));
    }
    if token.starts_with("cfat_") {
        return Err(ACCOUNT_TOKEN_NEEDS_ID.to_string());
    }
    let response = client
        .get(format!("{API_BASE}/accounts"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|error| format!("读取账号失败：{error}"))?;
    let value = cf_json(response, "读取账号").await?;
    let account = value
        .get("result")
        .and_then(|result| result.as_array())
        .and_then(|list| list.first())
        .ok_or_else(|| "这个 Token 下没有可用的 Cloudflare 账号".to_string())?;
    let id = account
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if id.is_empty() {
        return Err("账号缺少 id".to_string());
    }
    let name = account
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    Ok((id, name))
}

/// Name for the deploy result line. Purely cosmetic: a token scoped to Workers
/// and nothing else may not be allowed to read it, and that must never fail a
/// deploy that would otherwise work.
async fn cf_account_name(client: &reqwest::Client, token: &str, id: &str) -> String {
    let Ok(response) = client
        .get(format!("{API_BASE}/accounts/{id}"))
        .bearer_auth(token)
        .send()
        .await
    else {
        return id.to_string();
    };
    let Ok(value) = cf_json(response, "读取账号").await else {
        return id.to_string();
    };
    value
        .get("result")
        .and_then(|result| result.get("name"))
        .and_then(|v| v.as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(id)
        .to_string()
}

async fn cf_subdomain(
    client: &reqwest::Client,
    token: &str,
    account_id: &str,
) -> Result<String, String> {
    let response = client
        .get(format!(
            "{API_BASE}/accounts/{account_id}/workers/subdomain"
        ))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|error| format!("读取 workers.dev 子域失败：{error}"))?;
    let value = cf_json(response, "读取 workers.dev 子域").await?;
    let subdomain = value
        .get("result")
        .and_then(|result| result.get("subdomain"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if subdomain.is_empty() {
        return Err(
            "这个账号还没有设置 workers.dev 子域：先到 Cloudflare 控制台 Workers & Pages 页面设置一次，再回来部署"
                .to_string(),
        );
    }
    Ok(subdomain)
}

fn worker_form(key: &str, exists: bool) -> Result<reqwest::multipart::Form, String> {
    let mut metadata = serde_json::json!({
        "main_module": "index.js",
        "compatibility_date": "2025-01-01",
        "bindings": [
            { "type": "durable_object_namespace", "name": "RELAY", "class_name": "Relay" },
            // secret_text: the dashboard never shows the value back.
            { "type": "secret_text", "name": "RELAY_KEY", "text": key },
        ],
    });
    if !exists {
        // An object, not the array wrangler.toml shows: the API unmarshals it
        // into ActorMigrations ({new_tag, old_tag?, steps[]}).
        metadata["migrations"] = serde_json::json!({
            "new_tag": "v1",
            "steps": [{ "new_sqlite_classes": ["Relay"] }],
        });
    }
    let form = reqwest::multipart::Form::new()
        .part(
            "metadata",
            reqwest::multipart::Part::text(metadata.to_string())
                .mime_str("application/json")
                .map_err(|error| error.to_string())?,
        )
        .part(
            "index.js",
            // Cloudflare matches the part by filename as well as field name;
            // a filename-less part reads as "No such module: index.js".
            reqwest::multipart::Part::text(WORKER_SOURCE)
                .file_name("index.js")
                .mime_str("application/javascript+module")
                .map_err(|error| error.to_string())?,
        );
    Ok(form)
}

pub(super) async fn deploy(
    token: String,
    account_id: Option<String>,
) -> Result<RelayDeployResult, String> {
    let token = token.trim().to_string();
    if token.is_empty() {
        return Err("缺少 Cloudflare API Token".to_string());
    }
    let account_id = account_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let key = new_relay_key();

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|error| error.to_string())?;

    let (account_id, account_name) = cf_account(&client, &token, account_id.as_deref()).await?;
    let subdomain = cf_subdomain(&client, &token, &account_id).await?;

    // A fresh script needs the Durable Object class declared in the upload's
    // migrations; an existing one already owns it, and Cloudflare rejects a
    // migration tag it has seen (old_tag verifies the live tag, and we do not
    // track it here). So: declare only when creating.
    let exists = client
        .get(format!(
            "{API_BASE}/accounts/{account_id}/workers/scripts/{SCRIPT_NAME}"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .map(|response| response.status().is_success())
        .unwrap_or(false);

    let form = worker_form(&key, exists)?;
    let response = client
        .put(format!(
            "{API_BASE}/accounts/{account_id}/workers/scripts/{SCRIPT_NAME}"
        ))
        .bearer_auth(&token)
        .multipart(form)
        .send()
        .await
        .map_err(|error| format!("上传 Worker 失败：{error}"))?;
    cf_json(response, "上传 Worker").await?;

    // Make it reachable at <script>.<subdomain>.workers.dev. A failure here is
    // not fatal: an existing route may already be enabled, and the user can
    // always bind a custom domain instead.
    let _ = client
        .post(format!(
            "{API_BASE}/accounts/{account_id}/workers/scripts/{SCRIPT_NAME}/subdomain"
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "enabled": true }))
        .send()
        .await;

    Ok(RelayDeployResult {
        url: format!("https://{SCRIPT_NAME}.{subdomain}.workers.dev"),
        key,
        account_id,
        account_name,
    })
}
