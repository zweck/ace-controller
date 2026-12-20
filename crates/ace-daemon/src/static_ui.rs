use axum::{
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../web/"]
struct WebAssets;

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
    let raw = uri.path().trim_start_matches('/');
    let path = if raw.is_empty() { "index.html" } else { raw };

    if let Some(asset) = WebAssets::get(path) {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        return (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, mime.as_ref().to_string()),
                (header::CACHE_CONTROL, "no-cache".to_string()),
            ],
            asset.data,
        )
            .into_response();
    }

    // SPA fallback to index.html for client-side routes
    if let Some(index) = WebAssets::get("index.html") {
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            index.data,
        )
            .into_response();
    }

    (StatusCode::NOT_FOUND, "ACE Prism UI assets not found").into_response()
}
