//! Local storage for downloaded favicons and user-supplied service icons.

use super::identify::Identification;
use crate::dashboard_api::ApiError;
use crate::{config::Config, web::AppState};
use axum::{
    body::Bytes,
    extract::{rejection::BytesRejection, DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    io::{Cursor, Write},
    net::Ipv4Addr,
    path::{Path as FsPath, PathBuf},
    time::Duration,
};
use wakezilla_common::{
    is_custom_service_icon_url, service_favicon_url, ServiceProtocol, UploadedServiceIcon,
    MAX_SERVICE_ICON_BYTES, SERVICE_ICON_SIZE,
};

pub(crate) const MAX_ICON_BYTES: usize = 64 * 1024;

static CACHE_IO: once_cell::sync::Lazy<std::sync::Arc<tokio::sync::Semaphore>> =
    once_cell::sync::Lazy::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(4)));

async fn cache_io<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let permit = CACHE_IO.clone().acquire_owned().await.ok()?;
    // Cancellation stops waiting, but an already-started atomic write may finish.
    // Its permit stays with the blocking task, so pending disk work remains bounded.
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .ok()
}

pub(crate) fn directory(config: &Config) -> PathBuf {
    PathBuf::from(&config.storage.machines_db_path).with_extension("service-icons")
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/service-icons/:id", get(serve))
        .route(
            "/api/service-icons",
            post(upload).layer(DefaultBodyLimit::max(MAX_SERVICE_ICON_BYTES)),
        )
}

fn valid_key(key: &str) -> bool {
    if is_custom_service_icon_url(&format!("/api/service-icons/{key}")) {
        return true;
    }
    let parts = key.split('-').collect::<Vec<_>>();
    let [scheme, ip, port] = parts.as_slice() else {
        return false;
    };
    let protocol = match *scheme {
        "http" => ServiceProtocol::Http,
        "https" => ServiceProtocol::Https,
        _ => return false,
    };
    if ip.len() != 8 || port.len() != 4 {
        return false;
    }
    let (Ok(ip), Ok(port)) = (u32::from_str_radix(ip, 16), u16::from_str_radix(port, 16)) else {
        return false;
    };
    service_favicon_url(&Ipv4Addr::from(ip).to_string(), protocol, port)
        .is_some_and(|url| url.rsplit('/').next() == Some(key))
}

fn content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24 {
        let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
        let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
        return ((1..=4096).contains(&width) && (1..=4096).contains(&height))
            .then_some("image/png");
    }
    if bytes.starts_with(&[0, 0, 1, 0]) && bytes.len() >= 6 {
        return Some("image/x-icon");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let mut options = gif::DecodeOptions::new();
        options.set_memory_limit(gif::MemoryLimit::Bytes(std::num::NonZeroU64::new(
            4 * 1024 * 1024,
        )?));
        options.check_frame_consistency(true);
        let mut reader = options.read_info(Cursor::new(bytes)).ok()?;
        if !(1..=4096).contains(&reader.width()) || !(1..=4096).contains(&reader.height()) {
            return None;
        }
        let mut frames = 0;
        while reader.read_next_frame().ok()?.is_some() {
            frames += 1;
            if frames > 256 {
                return None;
            }
        }
        return (frames > 0).then_some("image/gif");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let lower = text.to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<!entity") {
        return None;
    }
    let mut text = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        if text.starts_with("<?xml") {
            text = text.split_once("?>")?.1.trim_start();
        } else if text.starts_with("<!--") {
            text = text.split_once("-->")?.1.trim_start();
        } else {
            break;
        }
    }
    text.strip_prefix("<svg")
        .filter(|s| s.starts_with('>') || s.starts_with('/') || s.starts_with(char::is_whitespace))
        .map(|_| "image/svg+xml")
}

fn read(directory: &FsPath, key: &str) -> Option<(Vec<u8>, &'static str)> {
    if !valid_key(key) {
        return None;
    }
    let path = directory.join(format!("{key}.icon"));
    let length = std::fs::metadata(&path).ok()?.len();
    let custom = key.starts_with("custom-");
    let max_bytes = if custom {
        MAX_SERVICE_ICON_BYTES
    } else {
        MAX_ICON_BYTES
    };
    if length == 0 || length > max_bytes as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let mime = content_type(&bytes)?;
    if custom && mime != "image/png" {
        return None;
    }
    Some((bytes, mime))
}

fn save(directory: &FsPath, key: &str, bytes: &[u8]) -> std::io::Result<()> {
    save_file(directory, &format!("{key}.icon"), bytes)
}

fn validate_upload(bytes: &[u8]) -> Result<(), ApiError> {
    let invalid = || ApiError::new(StatusCode::BAD_REQUEST, "Choose a valid PNG service icon.");
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(bytes),
        png::Limits {
            bytes: 2 * 1024 * 1024,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let mut reader = decoder.read_info().map_err(|_| invalid())?;
    let info = reader.info();
    if !(1..=SERVICE_ICON_SIZE).contains(&info.width)
        || !(1..=SERVICE_ICON_SIZE).contains(&info.height)
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "Service icons must be 256 by 256 pixels or smaller.",
        ));
    }
    let size = reader
        .output_buffer_size()
        .filter(|size| *size <= MAX_SERVICE_ICON_BYTES)
        .ok_or_else(invalid)?;
    reader
        .next_frame(&mut vec![0; size])
        .map_err(|_| invalid())?;
    reader.finish().map_err(|_| invalid())?;
    Ok(())
}

async fn upload(
    State(state): State<AppState>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<UploadedServiceIcon>), ApiError> {
    let bytes = body.map_err(|error| {
        ApiError::new(
            error.status(),
            "The service icon must be 512 KB or smaller.",
        )
    })?;
    let directory = directory(&state.config);
    let icon_url = tokio::task::spawn_blocking(move || {
        validate_upload(&bytes)?;
        let key = format!("custom-{:x}", Sha256::digest(&bytes));
        save(&directory, &key, &bytes).map_err(ApiError::storage)?;
        Ok::<_, ApiError>(format!("/api/service-icons/{key}"))
    })
    .await
    .map_err(ApiError::storage)??;
    Ok((StatusCode::CREATED, Json(UploadedServiceIcon { icon_url })))
}

fn save_file(directory: &FsPath, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(directory.join(name))
        .map_err(|e| e.error)?;
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(crate) struct PageMetadata {
    pub description: Option<String>,
}

pub(crate) async fn save_metadata(directory: &FsPath, key: &str, description: Option<&str>) {
    if !valid_key(key) {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec(&PageMetadata {
        description: description.map(str::to_owned),
    }) {
        let directory = directory.to_owned();
        let name = format!("{key}.metadata.json");
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            cache_io(move || {
                if let Err(error) = save_file(&directory, &name, &bytes) {
                    tracing::debug!("Could not cache service metadata: {error}");
                }
            }),
        )
        .await;
    }
}

pub(crate) fn read_metadata(
    directory: &FsPath,
    ip: &str,
    protocol: ServiceProtocol,
    port: u16,
) -> Option<PageMetadata> {
    let url = service_favicon_url(ip, protocol, port)?;
    let key = url.rsplit('/').next()?;
    let path = directory.join(format!("{key}.metadata.json"));
    if std::fs::metadata(&path).ok()?.len() > 16 * 1024 {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn same_target(url: &Url, page: &Url, allowed: &HashSet<u16>) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str() == page.host_str()
        && url
            .port_or_known_default()
            .is_some_and(|p| allowed.contains(&p))
        && url.username().is_empty()
        && url.password().is_none()
}

async fn fetch(
    client: &Client,
    mut url: Url,
    page: &Url,
    allowed: &HashSet<u16>,
    redirects: usize,
) -> Option<Vec<u8>> {
    for redirect in 0..=redirects {
        if !same_target(&url, page, allowed) {
            return None;
        }
        let mut response = client.get(url.clone()).send().await.ok()?;
        if response.status().is_redirection() && redirect < redirects {
            url = url
                .join(response.headers().get(header::LOCATION)?.to_str().ok()?)
                .ok()?;
            continue;
        }
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|n| n > MAX_ICON_BYTES as u64)
        {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > MAX_ICON_BYTES {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        content_type(&bytes)?;
        return Some(bytes);
    }
    None
}

pub(crate) async fn download(
    client: &Client,
    page: &Url,
    metadata: &Identification,
    allowed: &HashSet<u16>,
    redirects: usize,
    directory: &FsPath,
    key: &str,
) -> bool {
    let base = metadata
        .base
        .as_ref()
        .and_then(|base| page.join(base).ok())
        .unwrap_or_else(|| page.clone());
    let mut candidates = metadata
        .icons
        .iter()
        .filter_map(|href| base.join(href).ok())
        .filter(|url| same_target(url, page, allowed))
        .take(4)
        .collect::<Vec<_>>();
    if let Ok(fallback) = page.join("/favicon.ico") {
        candidates.push(fallback);
    }
    let mut seen = HashSet::new();
    let downloaded = tokio::time::timeout(Duration::from_secs(2), async {
        for mut url in candidates {
            url.set_fragment(None);
            if !seen.insert(url.to_string()) {
                continue;
            }
            if let Some(bytes) = fetch(client, url, page, allowed, redirects).await {
                let directory = directory.to_owned();
                let key = key.to_owned();
                match cache_io(move || save(&directory, &key, &bytes)).await {
                    Some(Ok(())) => return true,
                    Some(Err(error)) => tracing::debug!(%error,"Could not cache a service favicon"),
                    None => return false,
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    if downloaded {
        return true;
    }
    let directory = directory.to_owned();
    let key = key.to_owned();
    tokio::time::timeout(
        Duration::from_secs(2),
        cache_io(move || read(&directory, &key).is_some()),
    )
    .await
    .ok()
    .flatten()
    .unwrap_or(false)
}

async fn serve(
    State(state): State<AppState>,
    Path(key): Path<String>,
    request: HeaderMap,
) -> Response {
    let Some((bytes, mime)) = read(&directory(&state.config), &key) else {
        return (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response();
    };
    let etag = format!("\"{:x}\"", Sha256::digest(&bytes));
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if key.starts_with("custom-") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // SVGs are image resources; the sandbox also protects direct URL navigation.
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    if request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|value| value == "*" || value.strip_prefix("W/").unwrap_or(value) == etag)
    {
        (StatusCode::NOT_MODIFIED, headers).into_response()
    } else {
        (headers, bytes).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gif_headers_require_complete_decodable_frames() {
        for invalid in [
            &b"GIF89a"[..],
            &b"GIF87a"[..],
            &b"GIF89a\x01\x00\x01\x00\x80\x00\x00"[..],
        ] {
            assert_eq!(content_type(invalid), None);
        }
        let mut bytes = Vec::new();
        {
            let mut encoder =
                gif::Encoder::new(&mut bytes, 1, 1, &[0, 0, 0, 255, 255, 255]).unwrap();
            encoder
                .write_frame(&gif::Frame {
                    width: 1,
                    height: 1,
                    buffer: std::borrow::Cow::Owned(vec![0]),
                    ..Default::default()
                })
                .unwrap();
        }
        assert_eq!(content_type(&bytes), Some("image/gif"));
        bytes.truncate(15);
        assert_eq!(content_type(&bytes), None);
    }

    #[test]
    fn cache_keys_are_canonical_and_cannot_escape_the_directory() {
        assert!(valid_key("http-7f000001-0050"));
        for key in [
            "../file",
            "http-7f000001-0000",
            "file-7f000001-0050",
            "http-7F000001-0050",
            "http-7f000001-0050/../../file",
        ] {
            assert!(!valid_key(key));
        }
    }
    #[test]
    fn html_and_xml_entities_are_not_favicons() {
        assert_eq!(content_type(b"<html><svg></svg></html>"), None);
        assert_eq!(
            content_type(b"<!DOCTYPE svg [<!ENTITY x 'bad'>]><svg/>"),
            None
        );
        assert_eq!(
            content_type(br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg"></svg>"#),
            Some("image/svg+xml")
        );
    }
}
