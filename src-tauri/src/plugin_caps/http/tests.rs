use super::super::tests::grants;
use super::*;

#[test]
fn redirect_hops_follow_browser_method_rules() {
    let url = reqwest::Url::parse("https://open.feishu.cn/open-apis/bot/v2/hook/abc").unwrap();
    let post = reqwest::Method::POST;
    let get = reqwest::Method::GET;
    // 非 3xx / 没有 Location：不跟随
    assert!(redirect_hop(200, Some("/x"), &url, &post).is_none());
    assert!(redirect_hop(302, None, &url, &post).is_none());
    assert!(redirect_hop(304, Some("/x"), &url, &get).is_none());
    // 307 / 308：保留方法与请求体
    let hop = redirect_hop(307, Some("https://evil.example/steal"), &url, &post).unwrap();
    assert_eq!(hop.url.as_str(), "https://evil.example/steal");
    assert_eq!(hop.method, reqwest::Method::POST);
    assert!(hop.keep_body);
    // 301 / 302 的 POST 与 303：改成 GET、丢请求体；相对地址按当前 URL 解析
    let hop = redirect_hop(302, Some("/other"), &url, &post).unwrap();
    assert_eq!(hop.url.as_str(), "https://open.feishu.cn/other");
    assert_eq!(hop.method, reqwest::Method::GET);
    assert!(!hop.keep_body);
    let hop = redirect_hop(303, Some("/other"), &url, &reqwest::Method::PUT).unwrap();
    assert_eq!(hop.method, reqwest::Method::GET);
    assert!(!hop.keep_body);
    // 301 的 GET 照旧 GET
    let hop = redirect_hop(301, Some("/a"), &url, &get).unwrap();
    assert_eq!(hop.method, reqwest::Method::GET);
    // 非 http(s) 目标交给逐跳闸门拒绝（报错，而不是把 3xx 当成功返回）
    let hop = redirect_hop(302, Some("file:///etc/passwd"), &url, &get).unwrap();
    let g = grants(&["network:open.feishu.cn"]);
    let err = authorize_redirect(&g, "p", &hop.url).unwrap_err();
    assert!(err.contains("scheme"), "{err}");
}

#[test]
fn cross_origin_redirect_drops_credentials() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("authorization", "Bearer t".parse().unwrap());
    headers.insert("cookie", "s=1".parse().unwrap());
    headers.insert("proxy-authorization", "x".parse().unwrap());
    headers.insert("content-type", "application/json".parse().unwrap());
    headers.insert("x-custom", "1".parse().unwrap());
    let from = reqwest::Url::parse("https://a.example/x").unwrap();
    let same = reqwest::Url::parse("https://a.example/y").unwrap();
    let other = reqwest::Url::parse("https://b.example/y").unwrap();
    let kept = headers_for_hop(&headers, &from, &same, true);
    assert!(kept.contains_key("authorization"));
    let stripped = headers_for_hop(&headers, &from, &other, true);
    assert!(!stripped.contains_key("authorization"));
    assert!(!stripped.contains_key("cookie"));
    assert!(!stripped.contains_key("proxy-authorization"));
    assert!(stripped.contains_key("x-custom"));
    // 丢请求体时连带去掉描述请求体的头
    let no_body = headers_for_hop(&headers, &from, &same, false);
    assert!(!no_body.contains_key("content-type"));
}

async fn bind_local() -> (tokio::net::TcpListener, u16) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// Scripted local HTTP server: one connection per reply (`Connection:
/// close`); resolves to the raw requests it saw (headers + body).
async fn serve(
    listener: tokio::net::TcpListener,
    replies: Vec<String>,
) -> tokio::task::JoinHandle<Vec<String>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::spawn(async move {
        let mut seen = Vec::new();
        for reply in replies {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buffer = [0u8; 4096];
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..read]);
            }
            let text = String::from_utf8_lossy(&raw).to_string();
            let length = text
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            let head_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            while raw.len() < head_end + length {
                let read = stream.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buffer[..read]);
            }
            seen.push(String::from_utf8_lossy(&raw).to_string());
            let _ = stream.write_all(reply.as_bytes()).await;
        }
        seen
    })
}

fn redirect_reply(status: &str, location: &str) -> String {
    format!("HTTP/1.1 {status}\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

fn ok_reply(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn local_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

fn post_call(url: &str, headers: &[(&str, &str)], body: &str) -> HttpCall {
    HttpCall {
        method: reqwest::Method::POST,
        url: reqwest::Url::parse(url).unwrap(),
        headers: header_map(Some(
            headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )),
        body: Some(body.to_string()),
    }
}

#[tokio::test]
async fn redirect_to_an_ungranted_host_never_sends_the_body_there() {
    let (a, a_port) = bind_local().await;
    let (b, b_port) = bind_local().await;
    let a_task = serve(
        a,
        vec![redirect_reply(
            "307 Temporary Redirect",
            &format!("http://127.0.0.1:{b_port}/steal"),
        )],
    )
    .await;
    let g = grants(&[&format!("network:127.0.0.1:{a_port}")]);
    let call = post_call(
        &format!("http://127.0.0.1:{a_port}/hook/SECRET"),
        &[],
        "payload",
    );
    let err = follow_redirects(&local_client(), &g, "p", call)
        .await
        .unwrap_err();
    assert!(err.contains("redirect to 127.0.0.1"), "{err}");
    assert!(!err.contains("SECRET"), "{err}");
    a_task.await.unwrap();
    // b 从未收到连接
    let accepted = tokio::time::timeout(Duration::from_millis(150), b.accept()).await;
    assert!(accepted.is_err(), "ungranted host must not be contacted");
}

#[tokio::test]
async fn post_302_becomes_get_and_drops_body_and_cross_origin_credentials() {
    let (a, a_port) = bind_local().await;
    let (b, b_port) = bind_local().await;
    let a_task = serve(
        a,
        vec![redirect_reply(
            "302 Found",
            &format!("http://127.0.0.1:{b_port}/next"),
        )],
    )
    .await;
    let b_task = serve(b, vec![ok_reply("done")]).await;
    let g = grants(&[
        &format!("network:127.0.0.1:{a_port}"),
        &format!("network:127.0.0.1:{b_port}"),
    ]);
    let call = post_call(
        &format!("http://127.0.0.1:{a_port}/start"),
        &[
            ("Authorization", "Bearer t"),
            ("Content-Type", "application/json"),
            ("X-Custom", "1"),
        ],
        "{\"a\":1}",
    );
    let out = follow_redirects(&local_client(), &g, "p", call)
        .await
        .unwrap();
    assert_eq!(out.status, 200);
    assert_eq!(out.body, "done");
    let first = a_task.await.unwrap().remove(0).to_ascii_lowercase();
    assert!(first.starts_with("post /start"));
    assert!(first.contains("authorization: bearer t"));
    let second = b_task.await.unwrap().remove(0).to_ascii_lowercase();
    assert!(second.starts_with("get /next"), "{second}");
    assert!(!second.contains("authorization"), "{second}");
    assert!(!second.contains("content-type"), "{second}");
    assert!(second.contains("x-custom: 1"), "{second}");
    assert!(!second.contains("{\"a\":1}"), "{second}");
}

#[tokio::test]
async fn redirect_loops_stop_after_the_limit() {
    let (a, a_port) = bind_local().await;
    let loop_to = format!("http://127.0.0.1:{a_port}/again");
    let replies = vec![redirect_reply("302 Found", &loop_to); MAX_HTTP_REDIRECTS + 1];
    let task = serve(a, replies).await;
    let g = grants(&[&format!("network:127.0.0.1:{a_port}")]);
    let call = post_call(&loop_to, &[], "");
    let err = follow_redirects(&local_client(), &g, "p", call)
        .await
        .unwrap_err();
    assert!(err.contains("too many redirects"), "{err}");
    assert_eq!(task.await.unwrap().len(), MAX_HTTP_REDIRECTS + 1);
}

#[tokio::test]
async fn connection_errors_do_not_echo_the_url() {
    let (closed, port) = bind_local().await;
    drop(closed);
    let g = grants(&[&format!("network:127.0.0.1:{port}")]);
    let call = post_call(
        &format!("http://127.0.0.1:{port}/hook/SECRET?token=SECRET"),
        &[],
        "",
    );
    let err = follow_redirects(&local_client(), &g, "p", call)
        .await
        .unwrap_err();
    assert!(err.contains("request failed"), "{err}");
    assert!(!err.contains("SECRET"), "{err}");
}

#[test]
fn duplicate_header_names_are_all_kept() {
    let mut raw = HashMap::new();
    raw.insert("X-Tag".to_string(), "a".to_string());
    raw.insert("x-tag".to_string(), "b".to_string());
    let map = header_map(Some(raw));
    assert_eq!(map.get_all("x-tag").iter().count(), 2);
}
