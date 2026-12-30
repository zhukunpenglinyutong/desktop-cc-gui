use super::*;

// ==================== Device gate ====================

/// Cookie carrying the device id. `HttpOnly`: it is the whole credential for an
/// approved device, and no script on any surface reads it. Lax rather than
/// `Secure`: the phone arrives by tapping a link, and the bridge is plain http
/// on the LAN, so `Secure` would never be sent at all.
const DEVICE_COOKIE: &str = "ccgui_device";
/// A device that keeps polling must not write to sqlite on every asset hit.
const TOUCH_INTERVAL_MS: i64 = 60_000;

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn cookie_value(headers: &axum::http::HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name == DEVICE_COOKIE && !value.is_empty()).then(|| value.to_string())
    })
}

fn user_agent(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .chars()
        .take(200)
        .collect()
}

/// Did this request actually come through the relay? The desktop's relay
/// client is the only thing that dials the bridge on loopback and tags the hop
/// — so both have to hold. Trusting the header alone let any LAN browser claim
/// to be tunneled and skip the token, and the LAN is supposed to stay on
/// upstream's token-only model.
pub(super) fn relayed(headers: &axum::http::HeaderMap, peer: SocketAddr) -> bool {
    peer.ip().is_loopback()
        && headers
            .get(crate::relay::VIA_HEADER)
            .is_some_and(|value| value == "relay")
}

/// Is the `?token=` still needed? On the LAN it always is (upstream's model) —
/// the token is what keeps a stranger on the same Wi-Fi out. Through the relay
/// the device approval is the credential and the phone URL deliberately carries
/// no token, so the token has no part to play there at all.
pub(super) fn token_required(headers: &axum::http::HeaderMap, peer: SocketAddr) -> bool {
    !relayed(headers, peer)
}

/// Does this request have to pair first? The relay path answers to the device
/// list, not to the switch: an approved device walks straight in, and one that
/// is not approved gets the pairing page. The switch only decides whether that
/// page can lead anywhere — with it off there is nothing to pair with, and
/// `unlock_handler` says so.
pub(super) fn needs_unlock(relayed: bool, device: Option<&WebDevice>) -> bool {
    relayed && !device.is_some_and(|d| d.approved_at.is_some())
}

/// What the request may do.
pub(super) enum Gate {
    /// Device approved: serve normally, carrying its id for the WS tick.
    Allowed(String),
    /// Unknown or unapproved: this page instead of the app.
    Waiting(Response),
}

/// Every entry point asks this before doing work. On the LAN the token URL is
/// the whole story (upstream's model). Through the relay the device list is:
/// an approved device is served, an unknown one gets the pairing page.
pub(super) fn gate(ctx: &WebCtx, headers: &axum::http::HeaderMap, peer: SocketAddr) -> Gate {
    let db = ctx.app.state::<crate::AppState>().db.clone();
    let relayed = relayed(headers, peer);
    let now = now_ms();
    let device = cookie_value(headers).and_then(|id| db.web_device_get(&id).ok().flatten());

    if !needs_unlock(relayed, device.as_ref()) {
        if let Some(device) = device.as_ref() {
            if now - device.last_seen_at >= TOUCH_INTERVAL_MS {
                let _ = db.web_device_touch(&device.id, "", now);
            }
        }
        return Gate::Allowed(device.map(|d| d.id).unwrap_or_default());
    }

    // A cookie that no longer resolves (revoked, or a fresh browser): mint a
    // new one so the unlock can name the device it approves.
    let (id, first_seen, stale) = match &device {
        Some(device) => (
            device.id.clone(),
            false,
            now - device.last_seen_at >= TOUCH_INTERVAL_MS,
        ),
        None => (Uuid::new_v4().simple().to_string(), true, false),
    };
    if stale {
        let _ = db.web_device_touch(&id, "", now);
    }
    // A row only exists once this browser submitted a correct key, so its
    // presence means "paired, waiting for the desktop to approve" — showing
    // the key form again would read as the pairing having failed.
    let html = match device {
        Some(_) => waiting_page(),
        None => unlock_page(None),
    };
    Gate::Waiting(unlock_response(html, &id, first_seen))
}

/// Key page: entered once per browser, then that browser is remembered.
fn unlock_page(error: Option<&str>) -> String {
    let message = match error {
        Some(text) => format!("<p class=\"err\">{text}</p>"),
        None => String::new(),
    };
    format!(
        r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>CC GUI 需要配对密钥</title>
<style>
:root{{color-scheme:dark}}
*{{box-sizing:border-box}}
body{{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;
background:#141414;color:#ebebeb;font:15px/1.6 -apple-system,system-ui,"Segoe UI",sans-serif}}
.card{{width:320px;padding:26px 24px;border:1px solid #2c2c2c;border-radius:16px;background:#1b1b1b}}
h1{{margin:0 0 14px;font-size:17px;font-weight:600}}
code{{display:inline-block;margin:6px 0 2px;padding:4px 10px;border-radius:8px;
background:#242424;color:#a7e05f;font:600 16px/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.08em}}
p{{margin:10px 0 0;color:#a3a3a3;font-size:13.5px}}
.err{{color:#ff7b72}}
input{{width:100%;margin:14px 0 10px;padding:10px 12px;border-radius:10px;border:1px solid #333;
background:#101010;color:#ebebeb;font:600 18px/1.3 ui-monospace,SFMono-Regular,Menlo,monospace;
letter-spacing:.16em;text-transform:uppercase;outline:none}}
input:focus{{border-color:#4b5563}}
button{{width:100%;padding:10px;border:0;border-radius:10px;background:#3b82f6;color:#fff;font-weight:600;font-size:15px}}
</style></head>
<body><div class="card">
<h1>输入配对密钥</h1>
<form method="post" action="/unlock">
<input name="key" autocomplete="off" autocapitalize="characters" spellcheck="false" placeholder="8 位密钥" autofocus>
<button type="submit">配对</button>
</form>
{message}
<p>密钥在电脑上的「设置 → 远程访问」里显示：每串密钥只能配对一台设备，配对成功后自动更换。配对后还需在电脑上点一次「授权」，本设备才能进入。</p>
</div>
</body></html>"#
    )
}

/// Page shown after a correct pairing key, until the desktop approves the
/// device. It reloads itself, so the approval lands without the user doing
/// anything on the phone — and it must reload `/`, not the current URL: this
/// document is the answer to `POST /unlock`, so a bare refresh would ask for
/// that path again and drop the phone into the SPA's fallback.
fn waiting_page() -> String {
    r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="refresh" content="2; url=/">
<title>CC GUI 等待授权</title>
<style>
:root{color-scheme:dark}
*{box-sizing:border-box}
body{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;
background:#141414;color:#ebebeb;font:15px/1.6 -apple-system,system-ui,"Segoe UI",sans-serif}
.card{width:320px;padding:26px 24px;border:1px solid #2c2c2c;border-radius:16px;background:#1b1b1b}
h1{margin:0 0 10px;font-size:17px;font-weight:600}
p{margin:10px 0 0;color:#a3a3a3;font-size:13.5px}
.dot{display:inline-block;width:8px;height:8px;margin-right:8px;border-radius:50%;
background:#a7e05f;animation:pulse 1.2s ease-in-out infinite}
@keyframes pulse{0%,100%{opacity:.35}50%{opacity:1}}
</style></head>
<body><div class="card">
<h1><span class="dot"></span>等待电脑端授权</h1>
<p>密钥已提交。请在电脑的「设置 → 远程访问 → 授权访问」里找到这台设备，点「授权」。</p>
<p>授权后本页会自动进入，无需操作。</p>
</div>
</body></html>"#
        .to_string()
}

/// Page + cookie for a device that still has to unlock.
fn unlock_response(html: String, device: &str, set_cookie: bool) -> Response {
    let cookie =
        format!("{DEVICE_COOKIE}={device}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly");
    let mut builder = Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8");
    if set_cookie && !device.is_empty() {
        builder = builder.header(header::SET_COOKIE, cookie);
    }
    builder
        .body(axum::body::Body::from(html))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// `POST /unlock`: spend the pairing key on this device and file a request the
/// desktop still has to approve.
pub(super) async fn unlock_handler(
    AxumState(ctx): AxumState<WebCtx>,
    headers: axum::http::HeaderMap,
    body: String,
) -> Response {
    let db = ctx.app.state::<crate::AppState>().db.clone();
    let device = match cookie_value(&headers) {
        Some(id) => id,
        None => {
            return unlock_response(
                unlock_page(Some("浏览器没有拿到设备标识，请重新打开链接")),
                "",
                true,
            )
        }
    };
    let submitted = form_field(&body, "key").unwrap_or_default().to_uppercase();
    // Compare and rotate in one locked step, straight off disk: a cached read
    // is a second old at worst, and a second is long enough for two devices to
    // spend the same code. The switch being off (nothing to pair with) and a
    // wrong key are the same answer here — a caller that could tell them apart
    // would learn whether pairing is even possible.
    match crate::settings::consume_web_auth_key(&ctx.app, &submitted) {
        Ok(true) => {}
        Ok(false) => return unlock_response(unlock_page(Some("密钥不正确")), &device, false),
        Err(_) => {
            return unlock_response(
                unlock_page(Some("无法读取本机设置，请重试")),
                &device,
                false,
            )
        }
    }

    // The device is remembered but NOT approved — only the desktop's 授权 does
    // that, which is the whole point of the switch: holding the key alone never
    // lets a browser in.
    let _ = db.web_device_touch(&device, &user_agent(&headers), now_ms());
    notify_devices(&ctx.app);
    unlock_response(waiting_page(), &device, false)
}

/// `application/x-www-form-urlencoded` field lookup.
pub(super) fn form_field(body: &str, name: &str) -> Option<String> {
    body.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| url_decode(value))
    })
}

fn url_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(byte) = u8::from_str_radix(&value[i + 1..i + 3], 16) {
                    out.push(byte as char);
                    i += 3;
                } else {
                    out.push('%');
                    i += 1;
                }
            }
            other => {
                out.push(other as char);
                i += 1;
            }
        }
    }
    out
}
