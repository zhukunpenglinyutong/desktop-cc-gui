// ===== 脱敏 =====

/// 判断一个键名是否属于敏感凭据（大小写不敏感，命中 `key`/`token`/`secret`
/// 等词或带 `_`/`-` 前缀/后缀的形式）。
fn is_sensitive_key(key: &str) -> bool {
    const SENSITIVE: [&str; 16] = [
        "key",
        "apikey",
        "api_key",
        "api-key",
        "token",
        "access_token",
        "auth",
        "authorization",
        "password",
        "passwd",
        "secret",
        "client_secret",
        "credential",
        "credentials",
        "signature",
        "sig",
    ];
    let lowered = key.to_lowercase();
    if SENSITIVE.contains(&lowered.as_str()) {
        return true;
    }
    SENSITIVE.iter().any(|needle| {
        lowered
            .strip_suffix(needle)
            .map(|prefix| prefix.ends_with('_') || prefix.ends_with('-') || prefix.ends_with('.'))
            .unwrap_or(false)
    })
}

/// URL 默认脱敏：去掉 userinfo，敏感查询参数值改为 `***`。
/// 解析失败时保守地把查询串整体抹掉，只保留 origin + path。
pub(in crate::mcp) fn redact_url(raw: &str) -> String {
    match reqwest::Url::parse(raw) {
        Ok(url) => {
            let mut url = url;
            let user = if url.username().is_empty() {
                None
            } else {
                Some("***")
            };
            let password = url.password().map(|_| "***".to_string());
            let _ = url.set_username(user.unwrap_or(""));
            if let Some(password) = password {
                let _ = url.set_password(Some(&password));
            }
            let pairs: Vec<(String, String)> = url
                .query_pairs()
                .map(|(key, value)| {
                    if is_sensitive_key(&key) {
                        (key.into_owned(), "***".to_string())
                    } else {
                        (key.into_owned(), value.into_owned())
                    }
                })
                .collect();
            if !pairs.is_empty() {
                let mut serializer = url.query_pairs_mut();
                serializer.clear();
                for (key, value) in pairs {
                    serializer.append_pair(&key, &value);
                }
                drop(serializer);
            }
            url.to_string()
        }
        Err(_) => match raw.split_once('?') {
            Some((head, _)) => format!("{head}?***"),
            None => raw.to_string(),
        },
    }
}

#[cfg(test)]
mod tests;
