use super::{authorize_remote, AssetBytes, AssetContent, AssetError, MAX_ASSET_BYTES};
use axum::http::StatusCode;
use reqwest::Url;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
static HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .build()
        .expect("asset HTTP client builds from static config")
});

pub(super) async fn read(
    state_path: &Path,
    id: &str,
    url: &Url,
) -> Result<AssetContent, AssetError> {
    tokio::time::timeout(
        REQUEST_TIMEOUT,
        read_remote_at(state_path, id, url, &HTTP_CLIENT),
    )
    .await
    .map_err(|_| AssetError::Timeout)?
}

fn network_error(error: reqwest::Error) -> AssetError {
    if error.is_timeout() {
        AssetError::Timeout
    } else {
        AssetError::BadGateway
    }
}

async fn read_remote_at(
    state_path: &Path,
    id: &str,
    url: &Url,
    client: &reqwest::Client,
) -> Result<AssetContent, AssetError> {
    authorize_remote(state_path, id, url)?;
    let mut response = client
        .get(url.clone())
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(network_error)?;
    let status = response.status();
    if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or(AssetError::BadGateway)?;
        let target = url.join(location).map_err(|_| AssetError::BadGateway)?;
        authorize_remote(state_path, id, &target)?;
        // The protocol layer rewrites Location back through this proxy. Letting
        // the browser follow that URL also fixes the base for relative
        // dependencies of the redirected resource.
        return Ok(AssetContent::Redirect(target));
    }
    if status == StatusCode::NOT_FOUND {
        return Err(AssetError::NotFound);
    }
    if !status.is_success() {
        return Err(AssetError::BadGateway);
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_ASSET_BYTES as u64)
    {
        return Err(AssetError::TooLarge);
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let mut body = Vec::with_capacity(
        response
            .content_length()
            .unwrap_or(0)
            .min(MAX_ASSET_BYTES as u64) as usize,
    );
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if chunk.len() > MAX_ASSET_BYTES - body.len() {
            return Err(AssetError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    authorize_remote(state_path, id, url)?;
    Ok(AssetContent::Bytes(AssetBytes {
        body,
        mime,
        bundle: false,
    }))
}

#[cfg(test)]
mod tests;
