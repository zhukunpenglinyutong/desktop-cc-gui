use std::io::Write;
use std::sync::Arc;

use axum::extract::ws::Message;
use flate2::{write::GzEncoder, Compression};
use serde_json::json;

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

    pub(super) fn hello(self, version: &str) -> Message {
        let mut hello = json!({"type": "hello", "version": version});
        let encoding = match self {
            Self::Legacy => return Message::Text(hello.to_string().into()),
            Self::Json => "identity",
            Self::Gzip => "gzip",
        };
        hello["protocol"] = json!(2);
        hello["encoding"] = json!(encoding);
        Message::Text(hello.to_string().into())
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

    #[test]
    fn remote_wire_hello_keeps_legacy_and_confirms_negotiated_encoding() {
        let hello = |encoding: Encoding| {
            let Message::Text(text) = encoding.hello("1.2.9") else {
                panic!("expected text hello")
            };
            serde_json::from_str::<serde_json::Value>(text.as_str()).unwrap()
        };
        assert_eq!(
            hello(Encoding::negotiate(None, Some("gzip"))),
            json!({"type":"hello","version":"1.2.9"})
        );
        assert_eq!(
            hello(Encoding::negotiate(Some("2"), None))["encoding"],
            "identity"
        );
        assert_eq!(
            hello(Encoding::negotiate(Some("2"), Some("gzip"))),
            json!({"type":"hello","version":"1.2.9","protocol":2,"encoding":"gzip"})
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
