//! Fast zero-base64 custom Tauri URI scheme protocol (`hygger-img`) for local image serving.
//!
//! On Windows WebView2, Tauri v2 maps custom scheme `hygger-img` to origin:
//!   `http://hygger-img.localhost/...`
//!
//! Supported routes:
//! - `/app-icon`                         → 32×32 PNG of `icon.ico` for the custom TitleBar
//! - `/cover/<md5>[?url=<encoded>]`      → cached cover `%APPDATA%\HyggerPresence\covers\cache\<md5>.img`
//!                                         (fetches via 4-worker CoverDownloader on miss if `url` is given)
//! - `/thumb/<md5>[?path=...&w=..&h=..]` → cached screenshot thumb `%LOCALAPPDATA%\HyggerPresence\thumbs\<md5>.png`
//!                                         (generates on miss if `path` is given)
//! - `/shot?path=<encoded>`              → full local screenshot image file directly from disk

use crate::screenshot;
use crate::tray;
use crate::vndb::{self, CoverDownloader};
use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tauri::http::{header, Response, StatusCode};
use tauri::UriSchemeResponder;

pub const PROTOCOL_SCHEME: &str = "hygger-img";

/// Validate a 32-character lowercase/uppercase hex MD5 digest (prevents path traversal).
pub fn is_valid_md5(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Detect image MIME type from raw magic bytes (with path extension fallback).
pub fn sniff_image_mime(bytes: &[u8], path: Option<&Path>) -> &'static str {
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        return "image/png";
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return "image/jpeg";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        return "image/gif";
    }
    if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        return "image/bmp";
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"\x00\x00\x01\x00" {
        return "image/x-icon";
    }
    if let Some(ext) = path
        .and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
    {
        return match ext.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "bmp" => "image/bmp",
            "ico" => "image/x-icon",
            _ => "application/octet-stream",
        };
    }
    "application/octet-stream"
}

fn is_allowed_image_extension(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "img")
    )
}

fn parse_query(query: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(q) = query else {
        return map;
    };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let dk = urlencoding::decode(k)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| k.to_string());
        let dv = urlencoding::decode(v)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| v.to_string());
        map.insert(dk, dv);
    }
    map
}

fn build_response(
    status: StatusCode,
    content_type: &'static str,
    cache_control: &'static str,
    body: Vec<u8>,
) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .body(body)
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn error_response(status: StatusCode, msg: &str) -> Response<Vec<u8>> {
    build_response(
        status,
        "text/plain; charset=utf-8",
        "no-store",
        msg.as_bytes().to_vec(),
    )
}

fn app_icon_png_bytes() -> &'static [u8] {
    static PNG: OnceLock<Vec<u8>> = OnceLock::new();
    PNG.get_or_init(|| {
        let (rgba, w, h) = tray::decode_ico_rgba(32);
        let mut buf = Cursor::new(Vec::new());
        if let Some(img) = image::RgbaImage::from_raw(w, h, rgba) {
            let dyn_img = image::DynamicImage::ImageRgba8(img);
            if dyn_img.write_to(&mut buf, image::ImageFormat::Png).is_ok() {
                return buf.into_inner();
            }
        }
        tray::load_icon_ico_bytes()
    })
}

/// Core synchronous resolver for a `hygger-img` URI path + optional query string.
pub fn resolve_image_request(path_str: &str, query_str: Option<&str>) -> Response<Vec<u8>> {
    resolve_image_request_in(
        &vndb::cover_cache_dir(),
        &screenshot::thumb_cache_dir(),
        path_str,
        query_str,
    )
}

/// Core synchronous resolver parameterized by cache directories (enables isolated testing
/// without touching `%APPDATA%` or `%LOCALAPPDATA%`).
pub fn resolve_image_request_in(
    cover_dir: &Path,
    thumb_dir: &Path,
    path_str: &str,
    query_str: Option<&str>,
) -> Response<Vec<u8>> {
    let trimmed = path_str.trim_start_matches('/');
    let query = std::cell::LazyCell::new(|| parse_query(query_str));

    if trimmed == "app-icon" {
        let bytes = app_icon_png_bytes().to_vec();
        let mime = sniff_image_mime(&bytes, None);
        return build_response(StatusCode::OK, mime, "public, max-age=86400", bytes);
    }

    if let Some(rest) = trimmed.strip_prefix("cover/") {
        let digest = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
        if !is_valid_md5(&digest) {
            return error_response(StatusCode::BAD_REQUEST, "invalid cover md5");
        }
        let cache_file = cover_dir.join(format!("{digest}.img"));
        if let Ok(bytes) = fs::read(&cache_file) {
            let mime = sniff_image_mime(&bytes, Some(&cache_file));
            return build_response(
                StatusCode::OK,
                mime,
                "public, max-age=31536000, immutable",
                bytes,
            );
        }
        if let Some(url) = query.get("url").filter(|u| !u.trim().is_empty()) {
            let url_md5 = format!("{:x}", md5::compute(url.trim().as_bytes()));
            if url_md5 == digest {
                if let Ok(fetched_path) = CoverDownloader::default_instance().get_or_fetch_path(url)
                {
                    if let Ok(bytes) = fs::read(&fetched_path) {
                        let mime = sniff_image_mime(&bytes, Some(&fetched_path));
                        return build_response(
                            StatusCode::OK,
                            mime,
                            "public, max-age=31536000, immutable",
                            bytes,
                        );
                    }
                }
            }
        }
        return error_response(StatusCode::NOT_FOUND, "cover not found");
    }

    if let Some(rest) = trimmed.strip_prefix("thumb/") {
        let digest = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
        if !is_valid_md5(&digest) {
            return error_response(StatusCode::BAD_REQUEST, "invalid thumb md5");
        }
        let thumb_file = thumb_dir.join(format!("{digest}.png"));
        if let Ok(bytes) = fs::read(&thumb_file) {
            return build_response(
                StatusCode::OK,
                "image/png",
                "public, max-age=31536000, immutable",
                bytes,
            );
        }
        if let Some(src_path) = query.get("path").filter(|p| !p.trim().is_empty()) {
            let w = query
                .get("w")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(320)
                .clamp(16, 1600);
            let h = query
                .get("h")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(180)
                .clamp(16, 1600);
            let p = PathBuf::from(src_path);
            if p.is_file() && is_allowed_image_extension(&p) {
                if let Ok(generated) = screenshot::cached_thumb_in(thumb_dir, &p, w, h) {
                    if let Ok(bytes) = fs::read(&generated) {
                        return build_response(
                            StatusCode::OK,
                            "image/png",
                            "public, max-age=31536000, immutable",
                            bytes,
                        );
                    }
                }
            }
        }
        return error_response(StatusCode::NOT_FOUND, "thumbnail not found");
    }

    if trimmed == "local-cover" || trimmed.starts_with("local-cover/") {
        let raw_path = query
            .get("path")
            .cloned()
            .or_else(|| {
                trimmed
                    .strip_prefix("local-cover/")
                    .and_then(|p| urlencoding::decode(p).ok().map(|c| c.into_owned()))
            })
            .unwrap_or_default();
        if raw_path.is_empty() {
            return error_response(StatusCode::BAD_REQUEST, "missing local cover path");
        }
        let p = PathBuf::from(&raw_path);
        if !p.is_file() || !is_allowed_image_extension(&p) {
            return error_response(StatusCode::NOT_FOUND, "local cover not found");
        }
        if let Ok(bytes) = fs::read(&p) {
            let mime = sniff_image_mime(&bytes, Some(&p));
            return build_response(StatusCode::OK, mime, "no-store", bytes);
        }
        return error_response(StatusCode::NOT_FOUND, "failed to read local cover");
    }

    if trimmed == "shot" || trimmed.starts_with("shot/") {
        let raw_path = query
            .get("path")
            .cloned()
            .or_else(|| {
                trimmed
                    .strip_prefix("shot/")
                    .and_then(|p| urlencoding::decode(p).ok().map(|c| c.into_owned()))
            })
            .unwrap_or_default();
        if raw_path.is_empty() {
            return error_response(StatusCode::BAD_REQUEST, "missing shot path");
        }
        let p = PathBuf::from(&raw_path);
        if !p.is_file() || !is_allowed_image_extension(&p) {
            return error_response(StatusCode::NOT_FOUND, "screenshot not found");
        }
        if let Ok(bytes) = fs::read(&p) {
            let mime = sniff_image_mime(&bytes, Some(&p));
            return build_response(StatusCode::OK, mime, "public, max-age=3600", bytes);
        }
        return error_response(StatusCode::NOT_FOUND, "failed to read screenshot");
    }

    error_response(StatusCode::NOT_FOUND, "unknown image route")
}

/// Asynchronous Tauri URI scheme handler registered on `hygger-img`.
/// Disk/network work runs off the main thread so WebView2 rendering never stalls.
pub fn handle_protocol_async(
    request: tauri::http::Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let path_str = request.uri().path().to_string();
    let query_str = request.uri().query().map(str::to_string);

    // Fast path for /app-icon (already cached in memory)
    if path_str.trim_start_matches('/') == "app-icon" {
        responder.respond(resolve_image_request(&path_str, query_str.as_deref()));
        return;
    }

    tauri::async_runtime::spawn_blocking(move || {
        let resp = resolve_image_request(&path_str, query_str.as_deref());
        responder.respond(resp);
    });
}
