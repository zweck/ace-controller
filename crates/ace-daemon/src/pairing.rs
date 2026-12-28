use crate::{
    chats::{Error, err, internal},
    pwa::Origin,
    state::AppState,
};
use ace_core::auth::{generate_token, hash_token};
use ace_protocol::PairedDevice;
use axum::{
    Extension, Json,
    extract::{ConnectInfo, Path, Request, State},
    http::{Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Clone)]
pub struct Access(pub Option<String>);

/// Trust the actual loopback peer, never an address supplied in a forwarding header.
/// Static assets and the Android reachability probe are needed before pairing.
pub async fn authorize(
    State(s): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    let https = req.extensions().get::<Origin>();
    let headers = req.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if let Some(origin) = https {
        let needs_origin = path == "/ws" || !matches!(*req.method(), Method::GET | Method::HEAD);
        if origin.0.strip_prefix("https://") != Some(host)
            || (needs_origin && !headers.contains_key(header::ORIGIN))
            || headers
                .get_all(header::ORIGIN)
                .iter()
                .any(|v| v != origin.0.as_str())
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    if https.is_none() && path == "/api/health" {
        let mut res = next.run(req).await;
        res.headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "null".parse().unwrap());
        return res;
    }
    if !path.starts_with("/api/") && path != "/ws" {
        let secure = https.is_some();
        let preview = path == "/preview-runner.html";
        let mut response = next.run(req).await;
        // Protect the dashboard including setup URLs and SPA fallbacks.
        // Only the fixed sandboxed preview shell may be framed.
        let policy = if preview {
            "frame-ancestors 'self'; sandbox allow-scripts"
        } else if secure {
            "frame-ancestors 'none'; base-uri 'none'; object-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'"
        } else {
            "frame-ancestors 'none'"
        };
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_SECURITY_POLICY, policy.parse().unwrap());
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
        if !preview {
            headers.insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
        }
        return response;
    }
    // Even a loopback HTTPS connection is a device, never the admin dashboard.
    let local = https.is_none() && peer.ip().is_loopback();
    let local_host = host.parse::<axum::http::uri::Authority>().is_ok_and(|a| {
        a.host() == "localhost"
            || a.host()
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if (local && !local_host)
        || (https.is_none()
            && headers
                .get(header::ORIGIN)
                .is_some_and(|v| *v != format!("http://{host}")))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !local
        && (path == "/api/pair"
            || path.starts_with("/api/pwa")
            || path.starts_with("/api/devices")
            || path.starts_with("/api/internet")
            || path == "/api/handoff/config"
            || path == "/api/handoff/cancel")
    {
        return err(StatusCode::FORBIDDEN, "Manage host settings from localhost").into_response();
    }
    let mut credential = None;
    if !local && path != "/api/pair/redeem" {
        let prefix = if https.is_some() {
            "__Host-ace_device="
        } else {
            "ace_device="
        };
        let hash = headers
            .get(header::COOKIE)
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.split(';').find_map(|c| c.trim().strip_prefix(prefix)))
            .map(|v| https.map_or_else(|| hash_token(v), |origin| origin.device(v)));
        let Some(hash) = hash.filter(|h| s.store.device_valid(h)) else {
            return err(
                StatusCode::UNAUTHORIZED,
                "Pair this device from ACE on your computer",
            )
            .into_response();
        };
        credential = Some(hash);
    }
    req.extensions_mut().insert(Access(credential));
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

#[derive(Deserialize)]
pub struct Invitation {
    token: String,
    label: String,
}
pub async fn redeem(
    State(s): State<Arc<AppState>>,
    https: Option<Extension<Origin>>,
    Json(invite): Json<Invitation>,
) -> Result<impl IntoResponse, Error> {
    let token = generate_token();
    let label = invite.label.chars().take(64).collect::<String>();
    let (invitation, device, cookie) = match https {
        Some(Extension(origin)) => (
            origin.invite(&invite.token),
            origin.device(&token),
            format!("__Host-ace_device={token}; Secure"),
        ),
        None => (
            hash_token(&invite.token),
            hash_token(&token),
            format!("ace_device={token}"),
        ),
    };
    if !s
        .store
        .redeem(&invitation, &device, &label)
        .map_err(internal)?
    {
        return Err(err(
            StatusCode::UNAUTHORIZED,
            "Pairing link expired or already used. Generate another on your computer.",
        ));
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(
            header::SET_COOKIE,
            format!("{cookie}; HttpOnly; SameSite=Strict; Path=/; Max-Age=31536000"),
        )],
    ))
}
pub async fn devices(State(s): State<Arc<AppState>>) -> Result<Json<Vec<PairedDevice>>, Error> {
    Ok(Json(s.store.devices().map_err(internal)?))
}
pub async fn revoke(
    State(s): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, Error> {
    s.store.revoke(id).map_err(internal)?;
    s.device_changes.send_modify(|v| *v = v.wrapping_add(1));
    Ok(StatusCode::NO_CONTENT)
}
