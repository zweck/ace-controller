//! Scoped, magic-byte-verified local media endpoint for Markdown rendering.
//! Serves allowlisted images, audio, and video over raw HTTP (with Range support)
//! or bounded base64 JSON for Android Direct TLS and WebRTC P2P channels.

#[cfg(unix)]
mod links;

use crate::chats::{App, Error, bad, err, internal};
use crate::state::AppState;
use axum::{
    Json, Router,
    body::Body,
    extract::Query,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

const MAX_HTTP_BYTES: u64 = 64 * 1024 * 1024;
const MAX_P2P_BYTES: u64 = 10 * 1024 * 1024;
const MAX_RANGE_CHUNK: u64 = 4 * 1024 * 1024;

pub fn routes() -> Router<Arc<AppState>> {
    let routes = Router::new().route("/api/media", get(serve_media));
    #[cfg(unix)]
    let routes = routes
        .route(
            "/api/chats/{id}/linked-file",
            axum::routing::post(links::read),
        )
        .route(
            "/api/chats/{id}/linked-file/pdf",
            axum::routing::post(links::pdf_page),
        )
        .route(
            "/api/chats/{id}/linked-file/asset",
            axum::routing::post(links::html_asset),
        );
    routes
}

#[derive(Deserialize)]
struct MediaQuery {
    path: String,
    workspace_id: Option<i64>,
    encoding: Option<String>,
}

async fn serve_media(
    state: App,
    headers: HeaderMap,
    Query(query): Query<MediaQuery>,
) -> Result<Response, Error> {
    let raw_path = query.path.trim().to_string();
    if raw_path.is_empty() || raw_path.len() > 2048 || raw_path.contains('\0') {
        return Err(bad("Invalid media path"));
    }

    let workspaces = state.store.workspaces().map_err(internal)?;
    let base_dir = if let Some(id) = query.workspace_id {
        workspaces
            .iter()
            .find(|w| w.id == id)
            .map(|w| PathBuf::from(&w.path))
    } else {
        None
    }
    .unwrap_or_else(|| PathBuf::from(&state.default_workspace));

    let mut allowed_roots: Vec<PathBuf> = Vec::new();
    for w in &workspaces {
        push_canonical_dir(&mut allowed_roots, Path::new(&w.path));
        if w.root != w.path {
            push_canonical_dir(&mut allowed_roots, Path::new(&w.root));
        }
    }
    push_canonical_dir(&mut allowed_roots, Path::new(&state.default_workspace));
    push_canonical_dir(&mut allowed_roots, &crate::uploads::uploads_root());
    let home = home_dir().and_then(|h| std::fs::canonicalize(h).ok());
    if let Some(ref h) = home {
        allowed_roots.push(h.clone());
    }
    push_canonical_dir(&mut allowed_roots, Path::new("/tmp"));
    push_canonical_dir(&mut allowed_roots, &std::env::temp_dir());

    let want_base64 = query
        .encoding
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case("base64"));
    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    tokio::task::spawn_blocking(move || {
        load_media_response(
            &raw_path,
            &base_dir,
            &allowed_roots,
            home.as_deref(),
            want_base64,
            range_hdr.as_deref(),
        )
    })
    .await
    .map_err(|_| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Media worker interrupted",
        )
    })?
}

fn load_media_response(
    raw_path: &str,
    base_dir: &Path,
    allowed_roots: &[PathBuf],
    home: Option<&Path>,
    want_base64: bool,
    range_hdr: Option<&str>,
) -> Result<Response, Error> {
    let candidate = resolve_candidate_path(raw_path, base_dir, home)
        .ok_or_else(|| bad("Invalid or unsupported media path"))?;
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|_| err(StatusCode::NOT_FOUND, "Media file not found"))?;
    let meta = std::fs::metadata(&canonical)
        .map_err(|_| err(StatusCode::NOT_FOUND, "Media file not found"))?;
    if !meta.is_file() {
        return Err(bad("Path is not a file"));
    }

    if !is_allowed_scope(&canonical, allowed_roots, home) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "Media path is outside allowed folders",
        ));
    }

    let size = meta.len();
    if size == 0 {
        return Err(bad("Media file is empty"));
    }
    let limit = if want_base64 {
        MAX_P2P_BYTES
    } else {
        MAX_HTTP_BYTES
    };
    if size > limit {
        let mb = size as f64 / (1024.0 * 1024.0);
        let cap = limit / (1024 * 1024);
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("Media file is {mb:.1} MB (limit {cap} MB)"),
        ));
    }

    let mut file = std::fs::File::open(&canonical)
        .map_err(|_| err(StatusCode::NOT_FOUND, "Unable to open media file"))?;
    let mut header_buf = [0u8; 512];
    let n = file
        .read(&mut header_buf)
        .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read media"))?;
    let mime = detect_media_mime(&canonical, &header_buf[..n]).ok_or_else(|| {
        err(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "File is not a supported image, video, or audio format",
        )
    })?;

    let filename = canonical
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("media")
        .to_string();

    if want_base64 {
        file.seek(SeekFrom::Start(0))
            .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read media"))?;
        let mut bytes = Vec::with_capacity(size as usize);
        file.read_to_end(&mut bytes)
            .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read media"))?;
        return Ok(Json(json!({
            "mime": mime,
            "name": filename,
            "size": bytes.len(),
            "data": encode_base64(&bytes),
        }))
        .into_response());
    }

    // Raw HTTP delivery (supports HTTP Range requests for smooth video/audio seeking)
    if let Some(raw_range) = range_hdr {
        let Some((start, end)) = parse_byte_range(raw_range, size) else {
            return Ok((
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response());
        };
        let clamped_end = end
            .min(start.saturating_add(MAX_RANGE_CHUNK - 1))
            .min(size - 1);
        let len = (clamped_end - start + 1) as usize;
        file.seek(SeekFrom::Start(start))
            .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to seek media"))?;
        let mut chunk = vec![0u8; len];
        file.read_exact(&mut chunk)
            .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read media"))?;

        let mut resp = Response::new(Body::from(chunk));
        *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
        set_media_headers(resp.headers_mut(), mime, len as u64);
        if let Ok(val) = HeaderValue::from_str(&format!("bytes {start}-{clamped_end}/{size}")) {
            resp.headers_mut().insert(header::CONTENT_RANGE, val);
        }
        return Ok(resp);
    }

    file.seek(SeekFrom::Start(0))
        .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read media"))?;
    let mut bytes = Vec::with_capacity(size as usize);
    file.read_to_end(&mut bytes)
        .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read media"))?;

    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    set_media_headers(resp.headers_mut(), mime, size);
    Ok(resp)
}

fn set_media_headers(headers: &mut HeaderMap, mime: &'static str, content_len: u64) {
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&content_len.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("0")),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=60"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn push_canonical_dir(roots: &mut Vec<PathBuf>, p: &Path) {
    if let Ok(c) = std::fs::canonicalize(p)
        && c.is_dir()
        && !roots.contains(&c)
    {
        roots.push(c);
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn resolve_candidate_path(raw: &str, base_dir: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let stripped = if let Some(rest) = raw
        .strip_prefix("file://localhost/")
        .or_else(|| raw.strip_prefix("FILE://localhost/"))
    {
        format!("/{}", percent_decode(rest))
    } else if let Some(rest) = raw
        .strip_prefix("file://")
        .or_else(|| raw.strip_prefix("FILE://"))
    {
        percent_decode(rest)
    } else if raw.contains("://") {
        // Never allow remote http(s):// or custom schemes
        return None;
    } else {
        percent_decode(raw)
    };

    let build = |s: &str| -> Option<PathBuf> {
        if let Some(rest) = s.strip_prefix("~/") {
            Some(home?.join(rest))
        } else if s == "~" {
            None
        } else {
            let p = Path::new(s);
            if p.is_absolute() {
                Some(p.to_path_buf())
            } else {
                Some(base_dir.join(p))
            }
        }
    };

    let direct = build(&stripped)?;
    if direct.exists() {
        return Some(direct);
    }
    // Strip trailing #fragment or ?query if present on a markdown path
    if let Some((before, _)) = stripped.split_once('#')
        && let Some(p) = build(before)
        && p.exists()
    {
        return Some(p);
    }
    if let Some((before, _)) = stripped.split_once('?')
        && let Some(p) = build(before)
        && p.exists()
    {
        return Some(p);
    }
    Some(direct)
}

const SENSITIVE_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".kube",
    ".pki",
    ".password-store",
    ".mozilla",
    ".thunderbird",
    ".git",
    "keyrings",
];

fn is_allowed_scope(canonical: &Path, allowed_roots: &[PathBuf], home: Option<&Path>) -> bool {
    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return false;
    }

    for comp in canonical.components() {
        if let Component::Normal(name) = comp
            && let Some(s) = name.to_str()
            && SENSITIVE_DIRS.contains(&s)
        {
            return false;
        }
    }

    // Inside $HOME, also disallow hidden top-level config/secret dirs other than explicit safe dirs
    if let Some(h) = home
        && let Ok(rel) = canonical.strip_prefix(h)
        && let Some(Component::Normal(first)) = rel.components().next()
        && let Some(s) = first.to_str()
        && s.starts_with('.')
        && !matches!(s, ".ace" | ".gemini" | ".cache")
    {
        // Still allow if the file lives inside a saved workspace explicitly rooted there
        let in_non_home_root = allowed_roots
            .iter()
            .any(|r| r != h && canonical.starts_with(r));
        if !in_non_home_root {
            return false;
        }
    }

    true
}

fn detect_media_mime(path: &Path, head: &[u8]) -> Option<&'static str> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" if head.len() >= 8 && head.starts_with(b"\x89PNG\r\n\x1a\n") => Some("image/png"),
        "jpg" | "jpeg"
            if head.len() >= 3 && head[0] == 0xff && head[1] == 0xd8 && head[2] == 0xff =>
        {
            Some("image/jpeg")
        }
        "webp" if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" => {
            Some("image/webp")
        }
        "gif"
            if head.len() >= 6 && (head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a")) =>
        {
            Some("image/gif")
        }
        "bmp" if head.len() >= 2 && head.starts_with(b"BM") => Some("image/bmp"),
        "ico" if head.len() >= 4 && head.starts_with(b"\x00\x00\x01\x00") => Some("image/x-icon"),
        "avif" if is_isobmff_brand(head, &[b"avif", b"avis", b"mif1"]) => Some("image/avif"),
        "svg" if looks_like_svg(head) => Some("image/svg+xml"),
        "mp4" | "m4v" if head.len() >= 8 && &head[4..8] == b"ftyp" => Some("video/mp4"),
        "mov"
            if head.len() >= 8
                && matches!(&head[4..8], b"ftyp" | b"moov" | b"wide" | b"mdat" | b"free") =>
        {
            Some("video/quicktime")
        }
        "webm" if head.len() >= 4 && head.starts_with(b"\x1a\x45\xdf\xa3") => Some("video/webm"),
        "ogv" if head.len() >= 4 && head.starts_with(b"OggS") => Some("video/ogg"),
        "mp3"
            if (head.len() >= 3 && head.starts_with(b"ID3"))
                || (head.len() >= 2 && head[0] == 0xff && (head[1] & 0xe0) == 0xe0) =>
        {
            Some("audio/mpeg")
        }
        "wav" if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" => {
            Some("audio/wav")
        }
        "ogg" | "opus" if head.len() >= 4 && head.starts_with(b"OggS") => Some("audio/ogg"),
        "weba" if head.len() >= 4 && head.starts_with(b"\x1a\x45\xdf\xa3") => Some("audio/webm"),
        "m4a" | "m4b" if head.len() >= 8 && &head[4..8] == b"ftyp" => Some("audio/mp4"),
        "flac" if head.len() >= 4 && head.starts_with(b"fLaC") => Some("audio/flac"),
        "aac" if head.len() >= 2 && head[0] == 0xff && (head[1] & 0xf6) == 0xf0 => {
            Some("audio/aac")
        }
        _ => None,
    }
}

fn is_isobmff_brand(head: &[u8], brands: &[&[u8; 4]]) -> bool {
    if head.len() < 12 || &head[4..8] != b"ftyp" {
        return false;
    }
    let major = &head[8..12];
    if brands.iter().any(|b| b.as_slice() == major) {
        return true;
    }
    head[12..]
        .as_chunks::<4>()
        .0
        .iter()
        .any(|c| brands.iter().any(|b| b.as_slice() == c))
}

fn looks_like_svg(head: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(head) else {
        return false;
    };
    let lower = s.trim_start_matches('\u{feff}').to_ascii_lowercase();
    lower.contains("<svg")
}

fn parse_byte_range(raw: &str, total: u64) -> Option<(u64, u64)> {
    let spec = raw.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || total == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    if a.is_empty() {
        let suffix: u64 = b.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = a.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if b.is_empty() {
        total - 1
    } else {
        b.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("ace-media-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&p).unwrap();
            Self(fs::canonicalize(p).unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D',
        b'R',
    ];

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn rejects_spoofed_text_with_png_extension() {
        let dir = TempDir::new();
        let fake = dir.0.join("secret.png");
        fs::write(&fake, b"API_KEY=super-secret-token").unwrap();
        assert_eq!(
            detect_media_mime(&fake, b"API_KEY=super-secret-token"),
            None
        );
    }

    #[test]
    fn detects_valid_media_magic_bytes() {
        assert_eq!(
            detect_media_mime(Path::new("shot.PNG"), TINY_PNG),
            Some("image/png")
        );
        assert_eq!(
            detect_media_mime(Path::new("photo.jpg"), b"\xff\xd8\xff\xe0hello"),
            Some("image/jpeg")
        );
        assert_eq!(
            detect_media_mime(Path::new("clip.mp4"), b"\x00\x00\x00\x18ftypisom"),
            Some("video/mp4")
        );
        assert_eq!(
            detect_media_mime(Path::new("tone.wav"), b"RIFF\x24\x00\x00\x00WAVEfmt "),
            Some("audio/wav")
        );
        assert_eq!(
            detect_media_mime(Path::new("voice.weba"), b"\x1a\x45\xdf\xa3\x9f"),
            Some("audio/webm")
        );
        assert_eq!(
            detect_media_mime(Path::new("book.m4b"), b"\x00\x00\x00\x18ftypM4B "),
            Some("audio/mp4")
        );
        assert_eq!(
            detect_media_mime(
                Path::new("chart.svg"),
                b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"
            ),
            Some("image/svg+xml")
        );
    }

    #[test]
    fn resolves_file_urls_percent_encoding_and_rejects_remote() {
        let dir = TempDir::new();
        let file = dir.0.join("my shot.png");
        fs::write(&file, TINY_PNG).unwrap();

        let uri = format!("file://{}/my%20shot.png", dir.0.display());
        let resolved = resolve_candidate_path(&uri, &dir.0, None).unwrap();
        assert_eq!(fs::canonicalize(resolved).unwrap(), file);

        let rel = resolve_candidate_path("./my shot.png", &dir.0, None).unwrap();
        assert_eq!(fs::canonicalize(rel).unwrap(), file);

        assert!(resolve_candidate_path("https://example.com/a.png", &dir.0, None).is_none());
    }

    #[test]
    fn enforces_scope_and_blocks_sensitive_directories() {
        let dir = TempDir::new();
        let ok = dir.0.join("ok.png");
        fs::write(&ok, TINY_PNG).unwrap();
        assert!(is_allowed_scope(&ok, std::slice::from_ref(&dir.0), None));

        let git_dir = dir.0.join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        let in_git = git_dir.join("leak.png");
        fs::write(&in_git, TINY_PNG).unwrap();
        assert!(!is_allowed_scope(
            &in_git,
            std::slice::from_ref(&dir.0),
            None
        ));

        let fake_home = dir.0.join("home");
        let ssh = fake_home.join(".ssh");
        fs::create_dir_all(&ssh).unwrap();
        let in_ssh = ssh.join("key.png");
        fs::write(&in_ssh, TINY_PNG).unwrap();
        assert!(!is_allowed_scope(
            &in_ssh,
            std::slice::from_ref(&fake_home),
            Some(&fake_home)
        ));

        let hidden_cfg = fake_home.join(".config");
        fs::create_dir_all(&hidden_cfg).unwrap();
        let in_cfg = hidden_cfg.join("shot.png");
        fs::write(&in_cfg, TINY_PNG).unwrap();
        assert!(!is_allowed_scope(
            &in_cfg,
            std::slice::from_ref(&fake_home),
            Some(&fake_home)
        ));

        let pictures = fake_home.join("Pictures");
        fs::create_dir_all(&pictures).unwrap();
        let pic = pictures.join("demo.png");
        fs::write(&pic, TINY_PNG).unwrap();
        assert!(is_allowed_scope(
            &pic,
            std::slice::from_ref(&fake_home),
            Some(&fake_home)
        ));
    }

    #[test]
    fn parses_http_byte_ranges() {
        assert_eq!(parse_byte_range("bytes=0-99", 500), Some((0, 99)));
        assert_eq!(parse_byte_range("bytes=100-", 500), Some((100, 499)));
        assert_eq!(parse_byte_range("bytes=-50", 500), Some((450, 499)));
        assert_eq!(parse_byte_range("bytes=500-600", 500), None);
        assert_eq!(parse_byte_range("bytes=200-100", 500), None);
        assert_eq!(parse_byte_range("bytes=0-10, 20-30", 500), None);
    }

    #[test]
    fn serves_raw_and_base64_media_end_to_end() {
        let dir = TempDir::new();
        let file = dir.0.join("demo.png");
        fs::write(&file, TINY_PNG).unwrap();

        let resp_raw = load_media_response(
            "./demo.png",
            &dir.0,
            std::slice::from_ref(&dir.0),
            None,
            false,
            None,
        )
        .unwrap();
        assert_eq!(resp_raw.status(), StatusCode::OK);
        assert_eq!(
            resp_raw.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );

        let resp_range = load_media_response(
            "./demo.png",
            &dir.0,
            std::slice::from_ref(&dir.0),
            None,
            false,
            Some("bytes=0-7"),
        )
        .unwrap();
        assert_eq!(resp_range.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            resp_range.headers().get(header::CONTENT_RANGE).unwrap(),
            "bytes 0-7/16"
        );

        let resp_b64 = load_media_response(
            "./demo.png",
            &dir.0,
            std::slice::from_ref(&dir.0),
            None,
            true,
            None,
        )
        .unwrap();
        assert_eq!(resp_b64.status(), StatusCode::OK);
    }
}
