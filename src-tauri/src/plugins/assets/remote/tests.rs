use super::super::tests::fixture;
use super::*;
use crate::plugins::{state, test_support::Scratch};

fn network_permission(path: &Path, grants: &[String]) {
    let mut state = state::read_state(path).unwrap();
    state.plugins.get_mut("vendor.one").unwrap().permissions = grants.to_vec();
    state::write_state(path, &state).unwrap();
}

#[test]
fn remote_grants_match_exact_domains_ports_and_reject_credentials() {
    let scratch = Scratch::new();
    let path = fixture(&scratch);
    network_permission(&path, &["network:Example.COM:8443".into()]);
    assert!(authorize_remote(
        &path,
        "vendor.one",
        &Url::parse("https://example.com:8443/a").unwrap()
    )
    .is_ok());
    for target in [
        "https://sub.example.com:8443/a",
        "https://example.com/a",
        "https://example.com.evil:8443/a",
        "https://user:pass@example.com:8443/a",
        "file:///tmp/a",
    ] {
        assert!(
            authorize_remote(&path, "vendor.one", &Url::parse(target).unwrap()).is_err(),
            "accepted {target}"
        );
    }
}

async fn serve_once(reply: Vec<u8>) -> (Url, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!(
        "http://{}/model.json",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut buffer).await.unwrap();
            assert!(read > 0 && request.len() < 8192);
            request.extend_from_slice(&buffer[..read]);
        }
        // A cap rejection may close before all bytes have been written.
        let _ = stream.write_all(&reply).await;
    });
    (url, task)
}

fn test_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[tokio::test]
async fn remote_binary_is_lossless_and_chunked_response_has_a_hard_cap() {
    let scratch = Scratch::new();
    let path = fixture(&scratch);
    let mut reply = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n".to_vec();
    reply.extend_from_slice(&[0, 255, 254, 128]);
    let (url, server) = serve_once(reply).await;
    network_permission(
        &path,
        &[format!("network:127.0.0.1:{}", url.port().unwrap())],
    );
    let AssetContent::Bytes(bytes) = read_remote_at(&path, "vendor.one", &url, &test_client())
        .await
        .unwrap()
    else {
        panic!("expected bytes")
    };
    assert_eq!(bytes.body, [0, 255, 254, 128]);
    server.await.unwrap();

    let mut reply = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
        MAX_ASSET_BYTES + 1
    )
    .into_bytes();
    reply.resize(reply.len() + MAX_ASSET_BYTES + 1, 0xff);
    reply.extend_from_slice(b"\r\n0\r\n\r\n");
    let (url, server) = serve_once(reply).await;
    network_permission(
        &path,
        &[format!("network:127.0.0.1:{}", url.port().unwrap())],
    );
    assert_eq!(
        read_remote_at(&path, "vendor.one", &url, &test_client())
            .await
            .unwrap_err()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    server.await.unwrap();
}

#[tokio::test]
async fn redirects_cannot_contact_an_ungranted_port_or_hide_the_final_base() {
    let scratch = Scratch::new();
    let path = fixture(&scratch);
    let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = Url::parse(&format!(
        "http://{}/moved/model.json",
        target_listener.local_addr().unwrap()
    ))
    .unwrap();
    let redirect = || {
        format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
    };
    let (url, server) = serve_once(redirect()).await;
    network_permission(
        &path,
        &[format!("network:127.0.0.1:{}", url.port().unwrap())],
    );
    assert_eq!(
        read_remote_at(&path, "vendor.one", &url, &test_client())
            .await
            .unwrap_err()
            .status(),
        StatusCode::FORBIDDEN
    );
    server.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), target_listener.accept())
            .await
            .is_err()
    );

    let (url, server) = serve_once(redirect()).await;
    network_permission(&path, &["network:127.0.0.1".into()]);
    let AssetContent::Redirect(actual) = read_remote_at(&path, "vendor.one", &url, &test_client())
        .await
        .unwrap()
    else {
        panic!("expected proxy redirect")
    };
    assert_eq!(actual, target);
    server.await.unwrap();
    // Following is deliberately left to the browser via the rewritten
    // proxy URL; otherwise relative dependencies would use /model.json.
    assert!(
        tokio::time::timeout(Duration::from_millis(50), target_listener.accept())
            .await
            .is_err()
    );
}
