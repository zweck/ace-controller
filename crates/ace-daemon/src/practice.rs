//! Chat-only router for the standalone practice binary. Never mounted by the daemon.
use crate::{server, state::AppState, static_ui::serve_static};
use ace_protocol::ServerEvent;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{
        MatchedPath, Request, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::{Notify, watch};
use uuid::Uuid;

pub fn router(
    state: Arc<AppState>,
    addr: SocketAddr,
    ticket: Uuid,
    connections: watch::Sender<usize>,
    finish: Arc<Notify>,
) -> Router {
    let cookie = format!("ace_practice={}", Uuid::new_v4());
    let session = Arc::new(parking_lot::Mutex::new(Some(format!(
        "{cookie}; Path=/; HttpOnly; SameSite=Strict"
    ))));
    let host = addr.to_string();
    let origin = format!("http://{addr}");
    // Use the actual chat handlers and web app, without admin, pairing, file,
    // terminal, voice, schedule or loop controls. Filter by matched route so a
    // new endpoint never silently becomes part of the practice session.
    let app = server::user_routes()
        .route_layer(middleware::from_fn(chat_only))
        .route("/api/session", get(|| async { StatusCode::NO_CONTENT }))
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade, State(state)| async move {
                ws.on_upgrade(move |socket| events(socket, state, connections))
            }),
        )
        .route(
            "/finish",
            post(|| async move {
                finish.notify_one();
                StatusCode::NO_CONTENT
            }),
        )
        .route("/", get(index))
        .route("/index.html", get(index))
        .fallback(get(serve_static))
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let allowed = req
                .headers()
                .get(header::COOKIE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|s| s.split(';').any(|pair| pair.trim() == cookie));
            async move {
                if !allowed {
                    return StatusCode::FORBIDDEN.into_response();
                }
                next.run(req).await
            }
        }));
    app.route(
        &format!("/start/{ticket}"),
        get(move || async move {
            // Chromium can expose its startup URL in the window ID. Only the
            // first navigation can redeem it, even while the window is open.
            let Some(session) = session.lock().take() else {
                return StatusCode::GONE.into_response();
            };
            ([(header::SET_COOKIE, session)], Redirect::to("/")).into_response()
        }),
    )
    .layer(middleware::from_fn(move |req: Request, next: Next| {
        let allowed = req
            .headers()
            .get(header::HOST)
            .is_some_and(|v| v == host.as_str())
            && (req.method() == Method::GET && req.uri().path() != "/ws"
                || req
                    .headers()
                    .get(header::ORIGIN)
                    .is_some_and(|v| v == origin.as_str()));
        async move {
            if !allowed {
                return StatusCode::FORBIDDEN.into_response();
            }
            let mut response = next.run(req).await;
            response
                .headers_mut()
                .insert(header::REFERRER_POLICY, "same-origin".parse().unwrap());
            response
                .headers_mut()
                .insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
            response
        }
    }))
    .with_state(state)
}

async fn chat_only(path: MatchedPath, mut req: Request, next: Next) -> Response {
    match (req.method(), path.as_str()) {
        (
            &Method::GET,
            "/api/catalog"
            | "/api/workspaces"
            | "/api/chats"
            | "/api/chats/{id}"
            | "/api/chats/{id}/messages"
            | "/api/chats/{id}/tasks"
            | "/api/chats/permission-contexts"
            | "/api/chats/assumed-intent-default"
            | "/api/metrics"
            | "/api/terminals"
            | "/api/loops"
            | "/api/loop-configs"
            | "/api/schedules"
            | "/api/memory"
            | "/api/voice/config"
            | "/api/uploads/stats"
            | "/api/activity"
            | "/api/providers/{provider}/models",
        ) => {}
        (&Method::POST, "/api/chats/{id}/read" | "/api/chats/{id}/stop") => {}
        (&Method::POST, "/api/chats" | "/api/chats/{id}/messages") => {
            let Ok(body) = to_bytes(std::mem::take(req.body_mut()), 256 * 1024).await else {
                return StatusCode::PAYLOAD_TOO_LARGE.into_response();
            };
            let Ok(input) = serde_json::from_slice::<serde_json::Value>(&body) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if input["provider"] != "custom"
                || input["launcher"] != "practice"
                || !input["workspace_id"].is_i64()
                || !input["loop_config"].is_null()
                || !input["subagent_target"].is_null()
                || !input["workspace_path"].is_null()
            {
                return StatusCode::FORBIDDEN.into_response();
            }
            *req.body_mut() = Body::from(body);
        }
        _ => return StatusCode::FORBIDDEN.into_response(),
    }
    next.run(req).await
}

// This socket only sends chat events. In particular it cannot dispatch voice commands.
async fn events(mut socket: WebSocket, state: Arc<AppState>, connections: watch::Sender<usize>) {
    connections.send_modify(|n| *n += 1);
    let mut events = state.events.subscribe();
    let mut ticker = tokio::time::interval(Duration::from_secs(2));
    loop {
        let event = tokio::select! {
            _ = ticker.tick() => ServerEvent::Telemetry(state.telemetry()),
            event = events.recv() => event.unwrap_or(ServerEvent::ChatCatalogChanged),
            incoming = socket.recv() => match incoming {
                None | Some(Err(_) | Ok(Message::Close(_))) => break,
                _ => continue,
            }
        };
        if let Ok(text) = serde_json::to_string(&event)
            && socket.send(Message::Text(text.into())).await.is_err()
        {
            break;
        }
    }
    connections.send_modify(|n| *n -= 1);
}

async fn index() -> Html<String> {
    Html(
        include_str!("../../../web/index.html")
            .replace("ACE — Agent Control Environment", "ACE Practice")
            .replace(r#"<link rel="manifest" href="/manifest.json" />"#, "")
            .replace(
                "</head>",
                concat!(
                    "<style>",
                    include_str!("practice/practice.css"),
                    "</style></head>"
                ),
            )
            .replace(
                "</body>",
                concat!(include_str!("practice/controls.html"), "</body>"),
            ),
    )
}
