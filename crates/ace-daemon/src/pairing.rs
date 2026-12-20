use crate::{
    chats::{Error, err, internal},
    state::AppState,
};
use ace_core::auth::{generate_token, hash_token};
use ace_protocol::PairedDevice;
use axum::{
    Json,
    extract::{ConnectInfo, Path, Request, State},
    http::{StatusCode, header},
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
    if path == "/api/health" {
        let mut res = next.run(req).await;
        res.headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "null".parse().unwrap());
        return res;
    }
    if !path.starts_with("/api/") && path != "/ws" {
        return next.run(req).await;
    }
    let headers = req.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let local = peer.ip().is_loopback();
    let local_host = host.parse::<axum::http::uri::Authority>().is_ok_and(|a| {
        a.host() == "localhost"
            || a.host()
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if (local && !local_host)
        || headers
            .get(header::ORIGIN)
            .is_some_and(|v| *v != format!("http://{host}"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !local
        && (path == "/api/pair"
            || path.starts_with("/api/devices")
            || path.starts_with("/api/internet"))
    {
        return err(StatusCode::FORBIDDEN, "Manage pairing from localhost").into_response();
    }
    let mut credential = None;
    if !local && path != "/api/pair/redeem" {
        let hash = headers
            .get(header::COOKIE)
            .and_then(|h| h.to_str().ok())
            .and_then(|v| {
                v.split(';')
                    .find_map(|c| c.trim().strip_prefix("ace_device="))
            })
            .map(hash_token);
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
    Json(invite): Json<Invitation>,
) -> Result<impl IntoResponse, Error> {
    let token = generate_token();
    let label = invite.label.chars().take(64).collect::<String>();
    if !s
        .store
        .redeem(&hash_token(&invite.token), &hash_token(&token), &label)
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
            format!("ace_device={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=31536000"),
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
