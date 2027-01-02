use std::io::Write;
use std::sync::Arc;

use axum::extract::ws::Message;
use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value};

const MIN_GZIP_BYTES: usize = 16 * 1024;
const MAX_GZIP_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy)]
pub(super) enum Encoding {
    Legacy,
    Json,
    Gzip,
}

impl Encoding {
    pub(super) fn negotiate(protocol: Option<&str>, encoding: Option<&str>) -> Self {
        match (protocol, encoding) {
            (Some("2"), Some("gzip")) => Self::Gzip,
            (Some("2"), _) => Self::Json,
            _ => Self::Legacy,
        }
    }

    pub(super) fn hello(self, version: &str, permissions: &super::Permissions) -> Message {
        let mut hello =
            json!({"type": "hello", "version": version, "desktopPermissions": permissions});
        let encoding = match self {
            Self::Legacy => return Message::Text(hello.to_string().into()),
            Self::Json => "identity",
            Self::Gzip => "gzip",
        };
        hello["protocol"] = json!(2);
        hello["encoding"] = json!(encoding);
        Message::Text(hello.to_string().into())
    }

    pub(super) async fn reply(
        self,
        command: &str,
        id: Value,
        result: Result<Value, String>,
    ) -> Message {
        let ok = result.is_ok();
        let text = response_text(id, result);
        if ok {
            self.response(command, text).await
        } else {
            Message::Text(text.into())
        }
    }

    pub(super) async fn response(self, command: &str, text: String) -> Message {
        if !matches!(self, Self::Gzip)
            || !matches!(
                command,
                "load_session_page" | "load_remote_session_page" | "load_all_session_messages"
            )
            || !(MIN_GZIP_BYTES..=MAX_GZIP_BYTES).contains(&text.len())
        {
            return Message::Text(text.into());
        }

        let original = Arc::new(text);
        let input = Arc::clone(&original);
        let compressed = tokio::task::spawn_blocking(move || compress(input.as_bytes()))
            .await
            .ok()
            .flatten();
        match compressed.filter(|bytes| bytes.len() < original.len()) {
            Some(bytes) => Message::Binary(bytes.into()),
            None => Message::Text(Arc::unwrap_or_clone(original).into()),
        }
    }
}

// json! serializes interpolated values into a new tree. Move the already
// decoded fields instead, and release the page before awaiting compression.
fn response_text(id: Value, result: Result<Value, String>) -> String {
    let mut frame = json!({"type":"response", "id":null, "ok":result.is_ok()});
    frame["id"] = id;
    match result {
        Ok(payload) => frame["payload"] = payload,
        Err(error) => frame["error"] = Value::String(error),
    }
    frame.to_string()
}

fn compress(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes).ok()?;
    encoder.finish().ok()
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::GzDecoder;

    use super::*;

    #[tokio::test]
    async fn reply_preserves_json_order_escaping_and_uncompressed_errors() {
        let payload = json!({"messages":[{"text":"中文\n🚀"}], "nextBefore":null});
        let error = "invalid args: \"路径\"".repeat(2000);
        for id in [
            Value::Null,
            json!(123),
            json!("\\\n\""),
            json!({"key":[true]}),
        ] {
            let ok = json!({"type":"response","id":id,"ok":true,"payload":payload});
            let fail = json!({"type":"response","id":id,"ok":false,"error":error});
            for (result, expected) in [(Ok(payload.clone()), ok), (Err(error.clone()), fail)] {
                let reply = Encoding::Gzip
                    .reply("load_session_page", id.clone(), result)
                    .await;
                assert_eq!(reply, Message::Text(expected.to_string().into()));
            }
        }
    }

    #[test]
    fn remote_wire_hello_keeps_legacy_and_confirms_negotiated_encoding() {
        let hello = |encoding: Encoding| {
            let Message::Text(text) = encoding.hello(
                "1.2.9",
                &crate::web::Permissions::from([("codex", "manual")]),
            ) else {
                panic!("expected text hello")
            };
            serde_json::from_str::<serde_json::Value>(text.as_str()).unwrap()
        };
        assert_eq!(
            hello(Encoding::negotiate(None, Some("gzip"))),
            json!({"type":"hello","version":"1.2.9","desktopPermissions":{"codex":"manual"}})
        );
        assert_eq!(
            hello(Encoding::negotiate(Some("2"), None))["encoding"],
            "identity"
        );
        assert_eq!(
            hello(Encoding::negotiate(Some("2"), Some("gzip"))),
            json!({"type":"hello","version":"1.2.9","protocol":2,"encoding":"gzip","desktopPermissions":{"codex":"manual"}})
        );
    }

    #[tokio::test]
    async fn remote_wire_only_compresses_negotiated_large_history_responses() {
        let original =
            json!({"type":"response","payload":"中文与 emoji 🐾".repeat(2000)}).to_string();
        let Message::Binary(bytes) = Encoding::Gzip
            .response("load_session_page", original.clone())
            .await
        else {
            panic!("expected compressed history");
        };
        assert!(bytes.len() < original.len());
        let mut decoded = String::new();
        GzDecoder::new(bytes.as_ref())
            .read_to_string(&mut decoded)
            .unwrap();
        assert_eq!(decoded, original);
        assert!(matches!(
            Encoding::Gzip.response("load_all_session_messages", original.clone()).await,
            Message::Binary(compressed) if compressed.len() < original.len()
        ));
        for (encoding, command, text) in [
            (Encoding::Legacy, "load_session_page", original.clone()),
            (Encoding::Gzip, "list_sessions", original),
            (Encoding::Gzip, "load_remote_session_page", "{}".to_owned()),
        ] {
            assert!(
                matches!(encoding.response(command, text.clone()).await, Message::Text(actual) if actual.as_str() == text)
            );
        }
    }
}
