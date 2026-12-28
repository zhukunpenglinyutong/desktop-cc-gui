use super::*;

// ==================== Static frontend ====================

/// Static files resolve through Tauri's own embedded frontendDist (the same
/// bytes the webview loads), so dist/ is not duplicated in the binary by a
/// second embed. Dev builds fall back to reading dist/ from disk inside
/// Tauri, keeping the embedded copy from going stale across `pnpm build` runs.
fn load_static(app: &tauri::AppHandle, rel: &str) -> Option<(Vec<u8>, String)> {
    if rel.split('/').any(|seg| seg == "..") {
        return None;
    }
    let asset = app.asset_resolver().get(rel.to_string())?;
    Some((asset.bytes, asset.mime_type))
}

pub(super) async fn static_handler(
    AxumState(ctx): AxumState<WebCtx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    uri: Uri,
) -> Response {
    if let Gate::Waiting(page) = gate(&ctx, &headers, peer) {
        return page;
    }
    let rel = uri.path().trim_start_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    // SPA fallback: unknown paths still get the app shell.
    match load_static(&ctx.app, rel).or_else(|| load_static(&ctx.app, "index.html")) {
        Some((bytes, mime)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            "frontend not built — run `pnpm build` first",
        )
            .into_response(),
    }
}

pub(crate) fn content_type(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "pdf" => "application/pdf",
        "txt" | "md" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => media_type(&ext),
    }
}

fn media_type(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

// ==================== /file (authorized preview images) ====================

#[derive(Deserialize)]
pub(super) struct FileQuery {
    path: String,
    /// Optional for the same reason as `TokenQuery`: relayed requests carry no
    /// token, and a missing field here would 400 an image the phone is loading
    /// before the gate below could allow it.
    #[serde(default)]
    token: Option<String>,
}

pub(super) async fn file_handler(
    AxumState(ctx): AxumState<WebCtx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    Query(q): Query<FileQuery>,
) -> Response {
    if let Gate::Waiting(page) = gate(&ctx, &headers, peer) {
        return page;
    }
    let supplied = q.token.as_deref().unwrap_or_default();
    if token_required(&headers, peer) && supplied != &*ctx.token {
        return StatusCode::FORBIDDEN.into_response();
    }
    let db = ctx.app.state::<crate::AppState>().db.clone();
    // The read touches the database and the disk; keep it off the async workers.
    let read = tokio::task::spawn_blocking(move || read_scoped_file(Path::new(&q.path), &db))
        .await
        .ok()
        .flatten();
    let Some((bytes, mime)) = read else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .body(axum::body::Body::from(bytes))
        .expect("image response");
    // Same headers as the desktop protocol: `nosniff`, `no-store` and, for
    // SVG, the CSP that blocks script when the URL is opened directly.
    for (name, value) in crate::files::image_response_headers(mime) {
        response.headers_mut().insert(
            axum::http::HeaderName::from_static(name),
            axum::http::HeaderValue::from_static(value),
        );
    }
    response
}

pub(super) async fn plugin_asset_handler(
    AxumState(ctx): AxumState<WebCtx>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: axum::http::HeaderMap,
    method: axum::http::Method,
    uri: Uri,
) -> Response {
    if let Gate::Waiting(page) = gate(&ctx, &headers, peer) {
        return page;
    }
    // Do not use Path: axum decodes that extractor, and a second decode in
    // the shared protocol would turn literal percent sequences into traversal.
    let Some((credential, asset_path)) = uri
        .path()
        .strip_prefix("/plugin-asset/")
        .and_then(|path| path.split_once('/'))
    else {
        return crate::plugins::asset_protocol::rejection(StatusCode::BAD_REQUEST)
            .map(axum::body::Body::from);
    };
    if token_required(&headers, peer) && credential != &*ctx.token {
        return crate::plugins::asset_protocol::rejection(StatusCode::FORBIDDEN)
            .map(axum::body::Body::from);
    }
    let prefix = format!("/plugin-asset/{credential}");
    let path = format!("/{asset_path}");
    crate::plugins::asset_protocol::handle(&method, &path, uri.query(), &prefix)
        .await
        .map(axum::body::Body::from)
}

/// Preview images for the Markdown surface — the same reader the desktop
/// `ccgui-asset` protocol uses, so a file is served or refused identically in
/// both modes. `files::read_scoped_image` canonicalizes the request and the
/// boundary roots, denies first, re-reads the grants on every call, and answers
/// only for image types: nothing here can hand a page (or any other document)
/// to a browser sitting on the web app's own origin.
pub(super) fn read_scoped_file(path: &Path, db: &crate::db::Db) -> Option<(Vec<u8>, &'static str)> {
    crate::files::read_scoped_image(path, db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_content_types_and_unknown_fallback_match_the_desktop_protocol() {
        for (ext, expected) in [
            ("html", "text/html; charset=utf-8"),
            ("js", "text/javascript; charset=utf-8"),
            ("mjs", "text/javascript; charset=utf-8"),
            ("css", "text/css; charset=utf-8"),
            ("json", "application/json"),
            ("map", "application/json"),
            ("png", "image/png"),
            ("jpg", "image/jpeg"),
            ("jpeg", "image/jpeg"),
            ("gif", "image/gif"),
            ("svg", "image/svg+xml"),
            ("webp", "image/webp"),
            ("avif", "image/avif"),
            ("ico", "image/x-icon"),
            ("woff", "font/woff"),
            ("woff2", "font/woff2"),
            ("ttf", "font/ttf"),
            ("pdf", "application/pdf"),
            ("txt", "text/plain; charset=utf-8"),
            ("md", "text/plain; charset=utf-8"),
            ("wasm", "application/wasm"),
            ("mp3", "audio/mpeg"),
            ("wav", "audio/wav"),
            ("ogg", "audio/ogg"),
            ("m4a", "audio/mp4"),
            ("mp4", "video/mp4"),
            ("webm", "video/webm"),
            ("unknown", "application/octet-stream"),
        ] {
            for name in [
                format!("assets/app.{ext}"),
                format!("v.1/asset.{}", ext.to_uppercase()),
            ] {
                assert_eq!(content_type(&name), expected, "{name}");
            }
        }
        assert_eq!(content_type("no-extension"), "application/octet-stream");
    }
}
