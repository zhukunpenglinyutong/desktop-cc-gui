use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub(crate) fn file_hash(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// 单个 JSON 服务定义的版本（与 `McpConfigEntry::entry_version` 同一算法）。
pub(crate) fn json_entry_version(spec: &Map<String, Value>) -> String {
    file_hash(serde_json::to_string(spec).unwrap_or_default().as_bytes())
}

/// 单个 TOML 服务表的版本（与 `McpConfigEntry::entry_version` 同一算法）。
pub(crate) fn toml_entry_version(item: &toml_edit::Item) -> String {
    file_hash(item.to_string().as_bytes())
}
