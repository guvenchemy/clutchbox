use axum::{
    body::Body,
    extract::{Path as AxumPath, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use clutchbox_viewer_core::library::resolve_clip_path;
use std::{
    fs,
    io::SeekFrom,
    path::{Component, Path, PathBuf},
    sync::{Arc, RwLock},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    net::TcpListener,
};
use tokio_util::io::ReaderStream;
use tracing::{error, info, warn};

const STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone)]
struct MediaServerState {
    clips_dir: Arc<RwLock<PathBuf>>,
    cache_dir: PathBuf,
    auth_token: Arc<str>,
}

fn generate_launch_token() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut h1 = RandomState::new().build_hasher();
    let mut h2 = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = u64::from(std::process::id());
    h1.write_u128(nanos);
    h1.write_u64(pid);
    h2.write_u64(pid.rotate_left(17));
    h2.write_u128(nanos ^ 0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c834);
    format!("{:016x}{:016x}", h1.finish(), h2.finish())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Binds a localhost-only HTTP streaming server on an ephemeral port (`127.0.0.1:0`),
/// spawns it onto the active Tokio runtime, and returns its tokenized base URL
/// (`http://127.0.0.1:{port}/m/{token}`).
pub async fn start_media_server(
    clips_dir: Arc<RwLock<PathBuf>>,
    cache_dir: PathBuf,
) -> std::io::Result<String> {
    if !cache_dir.exists() {
        fs::create_dir_all(&cache_dir)?;
    }

    let token = generate_launch_token();
    let state = MediaServerState {
        clips_dir,
        cache_dir,
        auth_token: Arc::from(token.as_str()),
    };

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let base_url = format!("http://127.0.0.1:{port}/m/{token}");

    let app = Router::new()
        .route("/m/{token}/clip/{*clip_id}", get(serve_clip))
        .route("/m/{token}/preview/{filename}", get(serve_preview))
        .layer(middleware::from_fn(cors_middleware))
        .with_state(state);

    tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            error!(?err, "Local media streaming server terminated with error");
        }
    });

    info!(port, "Local media streaming server listening");
    Ok(base_url)
}

fn is_allowed_origin(origin: &str) -> bool {
    if matches!(
        origin,
        "http://tauri.localhost"
            | "https://tauri.localhost"
            | "tauri://localhost"
            | "http://localhost"
            | "http://127.0.0.1"
    ) {
        return true;
    }
    if let Some(port) = origin
        .strip_prefix("http://localhost:")
        .or_else(|| origin.strip_prefix("http://127.0.0.1:"))
    {
        return !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

async fn cors_middleware(request: Request, next: Next) -> Response {
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    if request.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(resp.headers_mut(), origin.as_deref());
        return resp;
    }

    let mut response = next.run(request).await;
    apply_cors_headers(response.headers_mut(), origin.as_deref());
    response
}

fn apply_cors_headers(headers: &mut HeaderMap, origin: Option<&str>) {
    if let Some(origin_str) = origin.filter(|o| is_allowed_origin(o)) {
        if let Ok(val) = HeaderValue::from_str(origin_str) {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
            headers.insert(header::VARY, HeaderValue::from_static("Origin"));
        }
    }
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, HEAD, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("Range, Content-Type"),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Content-Range, Content-Length, Accept-Ranges"),
    );
}

async fn serve_clip(
    State(state): State<MediaServerState>,
    AxumPath((token, clip_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !constant_time_eq(token.as_bytes(), state.auth_token.as_bytes()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let clips_dir = state
        .clips_dir
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();

    let clean_id = clip_id.trim_start_matches('/');
    let resolved = match resolve_clip_path(&clips_dir, clean_id) {
        Ok(path) => path,
        Err(err) => {
            warn!(?err, clip_id = %clip_id, "Failed to resolve clip path");
            return StatusCode::NOT_FOUND.into_response();
        }
    };

    serve_file_with_range(&resolved, "video/mp4", &headers).await
}

async fn serve_preview(
    State(state): State<MediaServerState>,
    AxumPath((token, filename)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !constant_time_eq(token.as_bytes(), state.auth_token.as_bytes()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let resolved = match resolve_preview_path(&state.cache_dir, &filename) {
        Ok(path) => path,
        Err(status) => return status.into_response(),
    };

    serve_file_with_range(&resolved, "audio/mp4", &headers).await
}

fn validate_preview_filename(filename: &str) -> bool {
    if filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || filename.contains('\0')
        || filename == "."
    {
        return false;
    }

    let mut components = Path::new(filename).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn resolve_preview_path(cache_dir: &Path, filename: &str) -> Result<PathBuf, StatusCode> {
    if !validate_preview_filename(filename) {
        warn!(filename = %filename, "Rejected unsafe preview audio filename");
        return Err(StatusCode::BAD_REQUEST);
    }

    let canon_cache = fs::canonicalize(cache_dir).map_err(|_| StatusCode::NOT_FOUND)?;
    let candidate = canon_cache.join(filename);
    let canon_target = fs::canonicalize(&candidate).map_err(|_| StatusCode::NOT_FOUND)?;

    if !canon_target.starts_with(&canon_cache) || !canon_target.is_file() {
        warn!(filename = %filename, "Preview path escaped cache_dir or is not a file");
        return Err(StatusCode::NOT_FOUND);
    }

    Ok(canon_target)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeParseResult {
    Satisfiable { start: u64, end: u64 },
    Unsatisfiable,
    Ignore,
}

fn parse_byte_range(raw: &str, total_len: u64) -> RangeParseResult {
    let trimmed = raw.trim();
    let Some(rest) = trimmed
        .strip_prefix("bytes=")
        .or_else(|| trimmed.strip_prefix("BYTES="))
    else {
        return RangeParseResult::Ignore;
    };

    // Multi-range requests (comma-separated) fall back to full 200 OK per RFC 9110.
    if rest.contains(',') {
        return RangeParseResult::Ignore;
    }

    let Some((start_str, end_str)) = rest.split_once('-') else {
        return RangeParseResult::Ignore;
    };

    if total_len == 0 {
        return RangeParseResult::Unsatisfiable;
    }

    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        // Suffix range: bytes=-<suffix_len>
        let Ok(suffix) = end_str.parse::<u64>() else {
            return RangeParseResult::Ignore;
        };
        if suffix == 0 {
            return RangeParseResult::Unsatisfiable;
        }
        let start = total_len.saturating_sub(suffix);
        return RangeParseResult::Satisfiable {
            start,
            end: total_len - 1,
        };
    }

    let Ok(start) = start_str.parse::<u64>() else {
        return RangeParseResult::Ignore;
    };
    if start >= total_len {
        return RangeParseResult::Unsatisfiable;
    }

    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        let Ok(parsed_end) = end_str.parse::<u64>() else {
            return RangeParseResult::Ignore;
        };
        if parsed_end < start {
            return RangeParseResult::Unsatisfiable;
        }
        parsed_end.min(total_len - 1)
    };

    RangeParseResult::Satisfiable { start, end }
}

async fn serve_file_with_range(
    path: &Path,
    content_type: &'static str,
    headers: &HeaderMap,
) -> Response {
    let mut file = match tokio::fs::File::open(path).await {
        Ok(file) => file,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };

    let meta = match file.metadata().await {
        Ok(meta) => meta,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let total_len = meta.len();

    if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        match parse_byte_range(range_val, total_len) {
            RangeParseResult::Satisfiable { start, end } => {
                if file.seek(SeekFrom::Start(start)).await.is_err() {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
                let content_len = end - start + 1;
                let stream = ReaderStream::with_capacity(file.take(content_len), STREAM_CHUNK_BYTES);
                return Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CACHE_CONTROL, "no-store")
                    .header(header::CONTENT_TYPE, content_type)
                    .header(header::CONTENT_LENGTH, content_len.to_string())
                    .header(
                        header::CONTENT_RANGE,
                        format!("bytes {start}-{end}/{total_len}"),
                    )
                    .body(Body::from_stream(stream))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            RangeParseResult::Unsatisfiable => {
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CACHE_CONTROL, "no-store")
                    .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
                    .body(Body::empty())
                    .unwrap_or_else(|_| StatusCode::RANGE_NOT_SATISFIABLE.into_response());
            }
            RangeParseResult::Ignore => {}
        }
    }

    let stream = ReaderStream::with_capacity(file, STREAM_CHUNK_BYTES);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, total_len.to_string())
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_byte_ranges() {
        assert_eq!(
            parse_byte_range("bytes=0-0", 1000),
            RangeParseResult::Satisfiable { start: 0, end: 0 }
        );
        assert_eq!(
            parse_byte_range("bytes=100-", 1000),
            RangeParseResult::Satisfiable {
                start: 100,
                end: 999
            }
        );
        assert_eq!(
            parse_byte_range("bytes=500-5000", 1000),
            RangeParseResult::Satisfiable {
                start: 500,
                end: 999
            }
        );
        assert_eq!(
            parse_byte_range("bytes=-250", 1000),
            RangeParseResult::Satisfiable {
                start: 750,
                end: 999
            }
        );
        assert_eq!(
            parse_byte_range("bytes=1000-", 1000),
            RangeParseResult::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range("bytes=500-200", 1000),
            RangeParseResult::Unsatisfiable
        );
        assert_eq!(
            parse_byte_range("bytes=-0", 1000),
            RangeParseResult::Unsatisfiable
        );
    }

    #[test]
    fn rejects_unsafe_preview_filenames() {
        assert!(validate_preview_filename("abcd1234_track_0.m4a"));
        assert!(!validate_preview_filename(""));
        assert!(!validate_preview_filename("."));
        assert!(!validate_preview_filename(".."));
        assert!(!validate_preview_filename("../secret.m4a"));
        assert!(!validate_preview_filename("sub/track.m4a"));
        assert!(!validate_preview_filename("sub\\track.m4a"));
        assert!(!validate_preview_filename("foo..bar.m4a"));
    }

    #[test]
    fn validates_allowed_cors_origins_only() {
        assert!(is_allowed_origin("http://tauri.localhost"));
        assert!(is_allowed_origin("https://tauri.localhost"));
        assert!(is_allowed_origin("tauri://localhost"));
        assert!(is_allowed_origin("http://localhost:1420"));
        assert!(is_allowed_origin("http://127.0.0.1:8080"));
        assert!(!is_allowed_origin("https://evil.example"));
        assert!(!is_allowed_origin("http://localhost:abc"));
        assert!(!is_allowed_origin("*"));
    }

    #[test]
    fn generates_hex_token_and_compares_constant_time() {
        let tok = generate_launch_token();
        assert_eq!(tok.len(), 32);
        assert!(tok.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(constant_time_eq(tok.as_bytes(), tok.as_bytes()));
        assert!(!constant_time_eq(tok.as_bytes(), b"wrong"));
    }
}
