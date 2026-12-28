use axum::{
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

#[derive(RustEmbed)]
#[folder = "../../web/"]
struct WebAssets;

#[derive(RustEmbed)]
#[folder = "../../assets/whisper/"]
struct WhisperAssets;

pub const WHISPER_MODEL_FILE: &str = "ggml-tiny.en-q5_1.bin";
pub const WHISPER_MODEL_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug)]
pub struct WhisperModelMeta {
    pub name: &'static str,
    pub size: usize,
    pub sha256: String,
}

static WHISPER_META: LazyLock<Option<WhisperModelMeta>> = LazyLock::new(|| {
    let asset = WhisperAssets::get(WHISPER_MODEL_FILE)?;
    Some(WhisperModelMeta {
        name: WHISPER_MODEL_FILE,
        size: asset.data.len(),
        sha256: hex::encode(asset.metadata.sha256_hash()),
    })
});

pub fn whisper_model_meta() -> Option<WhisperModelMeta> {
    WHISPER_META.clone()
}

pub fn whisper_model_bytes() -> Option<std::borrow::Cow<'static, [u8]>> {
    WhisperAssets::get(WHISPER_MODEL_FILE).map(|asset| asset.data)
}

// Releases can share a package version. Bind the navigation (including a
// service worker's offline copy) to the actual UI that served it.
pub(crate) static UI_REVISION: LazyLock<String> = LazyLock::new(|| {
    let mut paths: Vec<_> = WebAssets::iter().collect();
    paths.sort_unstable();
    let mut digest = Sha256::new();
    for path in paths {
        if let Some(asset) = WebAssets::get(&path) {
            digest.update(path.as_bytes());
            digest.update([0]);
            digest.update(asset.metadata.sha256_hash());
        }
    }
    hex::encode(digest.finalize())
});

pub fn cached_icon_path() -> Option<std::path::PathBuf> {
    let asset = WebAssets::get("icon.png")?;
    let path = ace_core::ace_home().join("icon.png");
    let up_to_date = std::fs::metadata(&path)
        .map(|m| m.len() == asset.data.len() as u64)
        .unwrap_or(false);
    if !up_to_date {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&path, asset.data.as_ref()).ok()?;
    }
    Some(path)
}

pub async fn serve_static(uri: Uri) -> Response {
    asset_response(uri)
}

/// The HTTPS origin has a fixed, small surface. Never fall through to WebAssets.
pub(crate) async fn launcher(uri: Uri) -> Response {
    let (content, mime) = match uri.path() {
        "/" => (
            include_str!("../../../launcher/index.html"),
            "text/html; charset=utf-8",
        ),
        "/boot.js" => (include_str!("../../../launcher/boot.js"), "text/javascript"),
        "/web-link.js" => (include_str!("../../../web/web-link.js"), "text/javascript"),
        "/peer.js" => (include_str!("../../../web/peer.js"), "text/javascript"),
        "/sw.js" => (
            include_str!(concat!(env!("OUT_DIR"), "/worker.js")),
            "text/javascript",
        ),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        content,
    )
        .into_response()
}

/// Mounted only on the authenticated WebRTC user router, never HTTP.
pub(crate) async fn web_ui() -> &'static [u8] {
    include_bytes!(concat!(env!("OUT_DIR"), "/web-ui.json"))
}

fn asset_response(uri: Uri) -> Response {
    let raw = uri.path().trim_start_matches('/');
    let path = if raw.is_empty() { "index.html" } else { raw };

    if let Some(sub) = path.strip_prefix("whisper/") {
        if sub == "meta.json" {
            let body = match whisper_model_meta() {
                Some(meta) => serde_json::json!({
                    "available": true,
                    "name": meta.name,
                    "size": meta.size,
                    "sha256": meta.sha256,
                    "url": format!("/whisper/{}", meta.name),
                    "chunk_bytes": WHISPER_MODEL_CHUNK_BYTES,
                }),
                None => serde_json::json!({
                    "available": false,
                    "name": WHISPER_MODEL_FILE,
                }),
            };
            return (
                [
                    (header::CONTENT_TYPE, "application/json"),
                    (header::CACHE_CONTROL, "no-cache"),
                ],
                body.to_string(),
            )
                .into_response();
        }
        if sub == WHISPER_MODEL_FILE
            && let (Some(data), Some(meta)) = (whisper_model_bytes(), whisper_model_meta())
        {
            let etag = format!("\"{}\"", meta.sha256);
            return (
                [
                    (header::CONTENT_TYPE, "application/octet-stream".to_string()),
                    (
                        header::CACHE_CONTROL,
                        "public, max-age=31536000, immutable".to_string(),
                    ),
                    (header::ETAG, etag),
                ],
                data,
            )
                .into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    }

    let (path, asset) = match WebAssets::get(path) {
        Some(asset) => (path, asset),
        // Old clients must not see a successful save for a retired API.
        None if path.starts_with("api/") => {
            return StatusCode::NOT_FOUND.into_response();
        }
        None => match WebAssets::get("index.html") {
            Some(index) => ("index.html", index),
            None => {
                return (StatusCode::NOT_FOUND, "ACE Prism UI assets not found").into_response();
            }
        },
    };
    let content = if path == "index.html" {
        let meta = format!(r#"<meta name="ace-ui" content="{}" />"#, *UI_REVISION);
        String::from_utf8_lossy(&asset.data)
            .replacen("<head>", &format!("<head>\n    {meta}"), 1)
            .into_bytes()
            .into()
    } else if path == "sw.js" {
        // A stale page must still install the current host's shell. Changing
        // the script bytes at a stable URL also triggers browser update checks.
        let mut worker = format!("self.ACE_UI_REVISION = \"{}\";\n", *UI_REVISION).into_bytes();
        worker.extend_from_slice(&asset.data);
        worker.into()
    } else {
        asset.data
    };
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    (
        [
            (
                header::CONTENT_TYPE,
                if path == "manifest.json" {
                    "application/manifest+json"
                } else if path.ends_with(".wasm") {
                    "application/wasm"
                } else {
                    mime.as_ref()
                },
            ),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        content,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn whisper_routes_and_wasm_mime() {
        let wasm_res = asset_response("/vendor/whisper-wasm.wasm".parse().unwrap());
        assert_eq!(wasm_res.status(), StatusCode::OK);
        assert_eq!(
            wasm_res
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/wasm")
        );

        let missing = asset_response("/whisper/does-not-exist.bin".parse().unwrap());
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let meta_res = asset_response("/whisper/meta.json".parse().unwrap());
        assert_eq!(meta_res.status(), StatusCode::OK);
        let body = to_bytes(meta_res.into_body(), 16 * 1024).await.unwrap();
        let meta: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(meta["name"], WHISPER_MODEL_FILE);
        if meta["available"].as_bool() == Some(true) {
            let model_res =
                asset_response(format!("/whisper/{WHISPER_MODEL_FILE}").parse().unwrap());
            assert_eq!(model_res.status(), StatusCode::OK);
            assert_eq!(
                model_res
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                Some("application/octet-stream")
            );
            assert!(model_res.headers().contains_key(header::ETAG));
        }
    }
}
