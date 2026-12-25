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
