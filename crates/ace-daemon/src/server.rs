use crate::state::AppState;
use crate::static_ui::serve_static;
use crate::{chats, pairing, pwa};
use ace_core::ace_home;
use ace_core::auth::render_terminal_qr;
use ace_protocol::{
    ClientEvent, MemoryEntry, PerpetualLoopConfig, PrismState, ServerEvent, SpawnAgentRequest,
    VoiceCommandRequest, VoiceConfig,
};
use anyhow::{Context, Result};
use axum::{Extension, middleware, routing::delete};
use axum::{
    Json, Router,
    extract::{
        Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post, put},
};
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tracing::info;
use uuid::Uuid;

pub struct DaemonOptions {
    pub host: String,
    pub pwa: pwa::PwaOptions,
    pub address: Option<std::net::IpAddr>,
    pub internet: Option<String>,
    pub internet_bind: Option<SocketAddr>,
    pub port: u16,
    pub workspace: String,
    pub print_qr: bool,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    backend: String,
    rss_mb: f64,
    uptime_secs: u64,
}

#[derive(Deserialize)]
struct MemoryQuery {
    workspace: Option<String>,
}

#[derive(Deserialize)]
struct CreateMemoryRequest {
    workspace_path: Option<String>,
    category: String,
    title: String,
    lesson: String,
}

// Only authenticated user operations. Pairing, administration and the HTTP
// fallback never enter the remote data channel.
pub(crate) fn user_routes() -> Router<Arc<AppState>> {
    chats::routes()
        .merge(crate::terminals::routes())
        .merge(crate::media::routes())
        .route("/api/hardware", get(get_hardware))
        .route("/api/metrics", get(get_metrics))
        .route("/api/providers", get(get_providers))
        .route("/api/logs", get(get_logs))
        .route("/api/agents", get(list_agents).post(spawn_agent))
        .route("/api/agents/{id}/stop", post(stop_agent))
        .route("/api/loops", get(list_loops).post(start_loop))
        .route("/api/loops/{id}/iteration-timeout", put(set_loop_timeout))
        .route("/api/loops/{id}/pause", post(pause_loop))
        .route("/api/loops/{id}/resume", post(resume_loop))
        .route("/api/loops/{id}/stop", post(stop_loop))
        .route("/api/loops/{id}/iterations", get(list_loop_iterations))
        .route("/api/memory", get(list_memory).post(add_memory))
        .route("/api/voice/config", get(get_voice_config))
        .route("/api/voice/config", put(update_voice_config))
        .route("/api/voice/voices", get(get_voice_voices))
        .route("/api/voice/command", post(post_voice_command))
        .route("/api/voice/speak", post(post_voice_speak))
        .merge(transcription_routes())
        .route("/api/voice/discover", post(post_voice_discover))
        .route("/api/voice/whisper-model", get(get_voice_whisper_model))
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let routes = user_routes().merge(crate::handoff::admin_routes());
    // The demo requires an actual loopback connection and a paired HTTPS
    // viewer. Never expose the claim endpoint via transport RPC.
    #[cfg(unix)]
    let routes = routes.merge(chats::browser::routes(&state));
    routes
        .route("/api/peer", post(crate::peer::offer))
        .route("/api/session", get(|| async { StatusCode::NO_CONTENT }))
        .route("/api/pair/redeem", post(pairing::redeem))
        .route("/api/devices", get(pairing::devices))
        .route("/api/devices/{id}", delete(pairing::revoke))
        .route("/api/health", get(get_health))
        .route("/api/pair", get(get_pair))
        .route(
            "/api/pwa/link",
            get(crate::link::status)
                .post(crate::link::invite)
                .delete(crate::link::cancel),
        )
        .route("/api/pwa", get(pwa::status))
        .route("/api/pwa/pair", get(pwa::pair))
        .route(
            "/api/internet",
            get(crate::internet::status).post(crate::internet::setup),
        )
        .route("/api/internet/pair", get(crate::internet::pair))
        .route("/ws", get(ws_handler))
        .fallback(serve_static)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            pairing::authorize,
        ))
        .with_state(state)
}

pub async fn run_daemon(opts: DaemonOptions) -> Result<()> {
    let addr = SocketAddr::new(opts.host.parse()?, opts.port);
    anyhow::ensure!(opts.port != 0, "Choose a TCP port between 1 and 65535");
    if let Some(ip) = opts.address {
        anyhow::ensure!(
            addr.ip().is_loopback()
                && !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast(),
            "Use --address with a LAN or VPN address and the default localhost binding"
        );
    }
    let web_origin = crate::link::configured_origin(addr)?;
    // Recovery marks unfinished replies interrupted. Own both the endpoint
    // and the data directory before opening SQLite or starting any workers.
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("Could not bind ACE at {addr}"))?;
    let https = pwa::Https::bind(opts.pwa, addr).await?;
    let home = ace_home();
    let _host_lock = ace_core::lock_data_dir(&home)?;
    let db_path = home.join("ace.db");
    let pairing_address = opts
        .address
        .or_else(|| (!addr.ip().is_loopback()).then_some(addr.ip()));
    let state = AppState::initialize(&db_path, opts.port, opts.workspace, pairing_address)?;
    let pwa_status = pwa::Https::status(https.as_ref());
    #[cfg(unix)]
    chats::browser::enable(&state, &pwa_status)?;
    let _ = state.voice.auto_discover_if_unset().await;
    tokio::task::spawn_blocking(crate::uploads::run_scheduled_cleanup);

    let scheduler = Arc::clone(&state);
    tokio::spawn(async move {
        loop {
            chats::schedules::tick(&scheduler).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });

    // Background telemetry + idle ML weight eviction + periodic upload expiry loop
    let bg_state = Arc::clone(&state);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(2));
        let mut cleanup_ticks: u32 = 0;
        loop {
            interval.tick().await;
            bg_state.voice.evict_if_idle();
            chats::retry_pending_finishes(&bg_state);
            chats::process_due_clarifications(&bg_state).await;
            chats::expire_subagent_approvals(&bg_state);
            bg_state.handoff.expire_due(&bg_state);
            cleanup_ticks = cleanup_ticks.wrapping_add(1);
            if cleanup_ticks.is_multiple_of(900) {
                tokio::task::spawn_blocking(crate::uploads::run_scheduled_cleanup);
            }
            let tel = bg_state.telemetry();
            let _ = bg_state.events.send(ServerEvent::Telemetry(tel));
        }
    });

    crate::internet::init(
        state.clone(),
        opts.internet,
        opts.internet_bind,
        addr.ip().is_loopback(),
    )
    .await?;
    info!(
        "ACE Daemon listening on http://{} (RSS: {:.1} MB, backend: {})",
        addr,
        state.telemetry().rss_mb,
        state.hardware.selected_backend
    );

    if opts.print_qr && addr.ip().is_loopback() {
        println!(
            "Open http://{addr} for chat or http://{addr}/?setup=phone for guided Android setup. Use --address <private-ip> for private web access."
        );
    }
    if opts.print_qr && pairing_address.is_some() {
        let pair = state.pairing_info()?;
        println!("\n╔══════════════════════════════════════════════════════════╗");
        println!("║  ACE — Agent Control Environment                         ║");
        println!("╚══════════════════════════════════════════════════════════╝");
        println!(
            "  Backend   : {} ({:?} memory tier)",
            state.hardware.selected_backend, state.hardware.memory_tier
        );
        println!("  Voice TTS : {}", state.hardware.recommended_tts);
        println!("  Voice STT : {}", state.hardware.recommended_stt);
        println!("  Daemon RSS: {:.1} MB", state.telemetry().rss_mb);
        println!("  Local UI  : http://127.0.0.1:{}", opts.port);
        for url in &pair.lan_urls {
            println!("  LAN URL   : {}", url);
        }
        if let Some(ts) = &pair.tailscale_url {
            println!("  Tailscale : {}", ts);
        }
        println!("\n  Scan from phone or tablet to pair instantly:\n");
        println!("{}", render_terminal_qr(&pair.pair_url));
    }

    let link = crate::link::start(state.clone(), web_origin)?;
    let app = build_router(state.clone())
        .layer(Extension(pwa_status))
        .layer(Extension(link));
    if let Some(listener) = https {
        if opts.print_qr {
            println!(
                "Open http://{addr}/?setup=iphone or run ace pair --pwa for the iPhone web app."
            );
        }
        tokio::spawn(listener.serve(app.clone()));
    }
    // Keep loopback available even if a private interface comes up after login.
    if let Some(host) = opts.address {
        let mesh = SocketAddr::new(host, opts.port);
        if addr.ip().is_loopback() && mesh != addr {
            let remote = app.clone();
            tokio::spawn(async move {
                loop {
                    match tokio::net::TcpListener::bind(mesh).await {
                        Ok(socket) => {
                            info!("ACE pairing endpoint listening on {mesh}");
                            let _ = axum::serve(
                                socket,
                                remote
                                    .clone()
                                    .into_make_service_with_connect_info::<SocketAddr>(),
                            )
                            .await;
                        }
                        Err(e) => tracing::warn!("Waiting for network address {mesh}: {e}"),
                    }
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            });
        }
    }
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        state.handoff.shutdown(&state);
        #[cfg(unix)]
        chats::browser::shutdown(&state);
        state.terminals.close_all();
        if let Some(task) = state.internet_task.lock().await.take() {
            task.abort();
            let _ = task.await;
            // Allow pending gateway lease deletion to leave before the runtime stops.
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    info!("ACE Daemon shutting down cleanly");
}

async fn get_health(State(state): State<Arc<AppState>>) -> Json<HealthResponse> {
    let tel = state.telemetry();
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        backend: state.hardware.selected_backend.to_string(),
        rss_mb: tel.rss_mb,
        uptime_secs: tel.uptime_secs,
    })
}

async fn get_hardware(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.hardware.clone())
}

async fn get_metrics(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    (
        [("x-ace-ui", crate::static_ui::UI_REVISION.as_str())],
        Json(state.telemetry()),
    )
}

async fn get_providers(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.providers.lock().clone())
}

async fn get_pair(State(state): State<Arc<AppState>>) -> Result<impl IntoResponse, chats::Error> {
    if state.pairing_address.is_none() {
        return Err(chats::bad(
            "Local access only. Start ACE with --address and this computer’s private LAN or VPN IP to pair.",
        ));
    }
    Ok(Json(state.pairing_info().map_err(chats::internal)?))
}

async fn get_logs(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.recent_logs(120))
}

async fn list_agents(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.agents.list())
}

async fn spawn_agent(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<SpawnAgentRequest>,
) -> Result<impl IntoResponse, chats::Error> {
    crate::loop_configs::validate_target(
        &state,
        &ace_protocol::ChatTarget::from_mode(req.provider.clone(), req.mode.clone()),
    )?;
    if req.workspace_path.trim().is_empty() {
        req.workspace_path = state.default_workspace.clone();
    }
    let (on_log, on_upd, on_watch) = state.agent_callbacks();
    let session = state.agents.spawn(req, None, on_log, on_upd, on_watch);
    Ok((StatusCode::CREATED, Json(session)))
}

async fn stop_agent(State(state): State<Arc<AppState>>, Path(id): Path<Uuid>) -> impl IntoResponse {
    let (_, on_upd, _) = state.agent_callbacks();
    match state.agents.stop(id, &on_upd) {
        Some(s) => (StatusCode::OK, Json(serde_json::to_value(s).unwrap())),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "agent not found" })),
        ),
    }
}

async fn list_loops(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.loops.list())
}

pub(crate) async fn start_loop(
    State(state): State<Arc<AppState>>,
    Json(mut cfg): Json<PerpetualLoopConfig>,
) -> Result<impl IntoResponse, chats::Error> {
    crate::loop_configs::validate_target(&state, &cfg.target)?;
    if cfg.workspace_path.trim().is_empty() {
        cfg.workspace_path = state.default_workspace.clone();
    }
    let (on_upd, on_log, on_mem) = state.loop_callbacks();
    let lp = state
        .loops
        .start_loop(Uuid::new_v4(), cfg, on_upd, on_log, on_mem);
    state.set_prism_state(PrismState::Looping, [0.45; 16], 0.4);
    Ok((StatusCode::CREATED, Json(lp)))
}

async fn set_loop_timeout(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(req): Json<ace_protocol::SetLoopTimeoutRequest>,
) -> Result<Json<ace_protocol::PerpetualLoop>, chats::Error> {
    let (on_update, _, _) = state.loop_callbacks();
    state
        .loops
        .set_iteration_timeout(id, req.iteration_timeout_minutes, &on_update)
        .map_err(chats::internal)?
        .map(Json)
        .ok_or_else(|| {
            chats::err(
                StatusCode::CONFLICT,
                "Pause this loop before changing its time limit.",
            )
        })
}

async fn pause_loop(State(state): State<Arc<AppState>>, Path(id): Path<Uuid>) -> impl IntoResponse {
    let (on_upd, _, _) = state.loop_callbacks();
    match state.loops.pause(id, &on_upd) {
        Some(lp) => (StatusCode::OK, Json(serde_json::to_value(lp).unwrap())),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "loop not found" })),
        ),
    }
}

async fn resume_loop(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    let (on_upd, on_log, on_mem) = state.loop_callbacks();
    match state.loops.resume(id, on_upd, on_log, on_mem) {
        Some(lp) => (StatusCode::OK, Json(serde_json::to_value(lp).unwrap())),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "loop not found" })),
        ),
    }
}

async fn stop_loop(State(state): State<Arc<AppState>>, Path(id): Path<Uuid>) -> impl IntoResponse {
    let (on_upd, _, _) = state.loop_callbacks();
    match state.loops.stop(id, &on_upd) {
        Some(lp) => (StatusCode::OK, Json(serde_json::to_value(lp).unwrap())),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "loop not found" })),
        ),
    }
}

async fn list_loop_iterations(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    let items = state.store.list_iterations(id).unwrap_or_default();
    Json(items)
}

async fn list_memory(
    State(state): State<Arc<AppState>>,
    Query(q): Query<MemoryQuery>,
) -> Result<Json<Vec<MemoryEntry>>, chats::Error> {
    let items = state
        .store
        .list_memory(q.workspace.as_deref())
        .map_err(chats::internal)?;
    Ok(Json(items))
}

async fn add_memory(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateMemoryRequest>,
) -> Result<impl IntoResponse, chats::Error> {
    let entry = MemoryEntry {
        id: Uuid::new_v4(),
        workspace_path: req
            .workspace_path
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| state.default_workspace.clone()),
        category: req.category,
        title: req.title,
        lesson: req.lesson,
        source_loop_id: None,
        created_at: Utc::now(),
    };
    state.store.add_memory(&entry).map_err(chats::internal)?;
    let _ = state.events.send(ServerEvent::MemoryAdded(entry.clone()));
    Ok((StatusCode::CREATED, Json(entry)))
}

async fn get_voice_config(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.voice.config())
}

async fn update_voice_config(
    State(state): State<Arc<AppState>>,
    Json(cfg): Json<VoiceConfig>,
) -> impl IntoResponse {
    state.voice.update_config(cfg);
    let voice = state.voice.config();
    let _ = state.events.send(ServerEvent::VoiceConfigUpdated {
        voice: voice.clone(),
    });
    Json(voice)
}

async fn post_voice_command(
    State(state): State<Arc<AppState>>,
    Json(req): Json<VoiceCommandRequest>,
) -> impl IntoResponse {
    let resp = state
        .handle_voice_command(&req.transcript, req.workspace_path)
        .await;
    Json(resp)
}

#[derive(Serialize)]
struct VoicesResponse {
    voices: Vec<String>,
    active: String,
    speed: f32,
}

async fn get_voice_voices(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.voice.config();
    let voices = state.voice.available_voices().await;
    Json(VoicesResponse {
        voices,
        active: cfg.tts_voice,
        speed: cfg.tts_speed,
    })
}

#[derive(Deserialize)]
struct SpeakRequest {
    text: String,
}

#[derive(Serialize)]
struct SpeakResponse {
    audio_wav_base64: Option<String>,
    engine: Option<String>,
}

async fn post_voice_speak(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SpeakRequest>,
) -> impl IntoResponse {
    let (audio_wav_base64, engine) = state.synthesize_speech_base64(&req.text).await;
    Json(SpeakResponse {
        audio_wav_base64,
        engine,
    })
}

pub(crate) fn transcription_routes() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/voice/transcribe",
        get(get_voice_stt)
            .post(post_voice_transcribe)
            .layer(axum::extract::DefaultBodyLimit::max(512 * 1024)),
    )
}

async fn get_voice_stt(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let stt = &state.voice.stt;
    Json(serde_json::json!({ "available": stt.available(), "cold_start": !stt.loaded() }))
}

#[derive(Deserialize)]
struct TranscribeRequest {
    pcm16: String,
}

async fn post_voice_transcribe(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TranscribeRequest>,
) -> Result<impl IntoResponse, chats::Error> {
    use base64::Engine as _;
    let pcm = base64::engine::general_purpose::STANDARD
        .decode(req.pcm16)
        .map_err(|_| chats::bad("Expected base64 PCM16"))?;
    if pcm.is_empty() || !pcm.len().is_multiple_of(2) || pcm.len() > ace_voice::stt::MAX_PCM_BYTES {
        return Err(chats::bad("Expected up to 12 seconds of mono 16 kHz PCM16"));
    }
    let text = state.voice.stt.transcribe(&pcm).await.map_err(|_| {
        chats::err(
            StatusCode::SERVICE_UNAVAILABLE,
            "Host recognition unavailable",
        )
    })?;
    Ok(Json(serde_json::json!({ "text": text })))
}

#[derive(Deserialize, Default)]
struct DiscoverTtsRequest {
    #[serde(default)]
    apply: bool,
}

#[derive(Serialize)]
struct DiscoverTtsResponse {
    detected: Vec<ace_voice::DiscoveredTts>,
    config: VoiceConfig,
}

async fn post_voice_discover(
    State(state): State<Arc<AppState>>,
    body: Option<Json<DiscoverTtsRequest>>,
) -> impl IntoResponse {
    let apply = body.is_some_and(|b| b.apply);
    let detected = ace_voice::discover_local_tts().await;
    let current = state.voice.config();
    let config = if apply
        && let Some(preferred) = ace_voice::engine::preferred_tts(&detected, &current.tts_voice)
    {
        let voice = state.voice.apply_discovered(preferred);
        let _ = state.events.send(ServerEvent::VoiceConfigUpdated {
            voice: voice.clone(),
        });
        voice
    } else {
        current
    };
    Json(DiscoverTtsResponse { detected, config })
}

#[derive(Deserialize)]
struct WhisperModelQuery {
    meta: Option<u8>,
    offset: Option<usize>,
    length: Option<usize>,
}

async fn get_voice_whisper_model(
    Query(query): Query<WhisperModelQuery>,
) -> Result<impl IntoResponse, chats::Error> {
    let Some(meta) = crate::static_ui::whisper_model_meta() else {
        if query.meta == Some(1) || query.offset.is_none() {
            return Ok(Json(serde_json::json!({
                "available": false,
                "name": crate::static_ui::WHISPER_MODEL_FILE,
            })));
        }
        return Err(chats::err(
            StatusCode::NOT_FOUND,
            "Bundled Whisper model is not available on this host",
        ));
    };

    if query.meta == Some(1) || query.offset.is_none() {
        return Ok(Json(serde_json::json!({
            "available": true,
            "name": meta.name,
            "size": meta.size,
            "sha256": meta.sha256,
            "chunk_bytes": crate::static_ui::WHISPER_MODEL_CHUNK_BYTES,
        })));
    }

    let Some(bytes) = crate::static_ui::whisper_model_bytes() else {
        return Err(chats::err(
            StatusCode::NOT_FOUND,
            "Bundled Whisper model is not available on this host",
        ));
    };

    let offset = query.offset.unwrap_or(0);
    if offset > bytes.len() {
        return Err(chats::bad("Whisper model offset out of range"));
    }
    let requested = query
        .length
        .unwrap_or(crate::static_ui::WHISPER_MODEL_CHUNK_BYTES)
        .clamp(1, crate::static_ui::WHISPER_MODEL_CHUNK_BYTES);
    let end = offset.saturating_add(requested).min(bytes.len());
    let slice = &bytes[offset..end];

    use base64::Engine as _;
    let data_base64 = base64::engine::general_purpose::STANDARD.encode(slice);
    Ok(Json(serde_json::json!({
        "name": meta.name,
        "offset": offset,
        "length": slice.len(),
        "total": bytes.len(),
        "sha256": meta.sha256,
        "data_base64": data_base64,
    })))
}

#[derive(Deserialize)]
struct SocketOptions {
    control: Option<u8>,
}
async fn ws_handler(
    Query(opts): Query<SocketOptions>,
    ws: WebSocketUpgrade,
    Extension(access): Extension<pairing::Access>,
    State(state): State<Arc<AppState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, state, access, opts.control == Some(1)))
}

async fn handle_ws(
    socket: WebSocket,
    state: Arc<AppState>,
    access: pairing::Access,
    control: bool,
) {
    let mut changes = state.device_changes.subscribe();
    let valid = || {
        access
            .0
            .as_ref()
            .is_none_or(|h| state.store.device_valid(h))
    };
    if !valid() {
        return;
    }
    let (mut sender, mut receiver) = socket.split();
    let mut rx = state.events.subscribe();

    let hello = ServerEvent::Hello {
        version: env!("CARGO_PKG_VERSION").into(),
        hardware: state.hardware.clone(),
        voice: state.voice.config(),
        transport_controls: true,
    };
    if let Ok(txt) = serde_json::to_string(&hello) {
        let _ = sender.send(Message::Text(txt.into())).await;
    }

    let mut send_task = tokio::spawn(async move {
        loop {
            let evt = match rx.recv().await {
                Ok(evt) => evt,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::debug!("WebSocket event stream lagged by {skipped} events; resyncing");
                    ServerEvent::ChatCatalogChanged
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            if control && crate::peer::is_chat(&evt) {
                continue;
            }
            if let Ok(txt) = serde_json::to_string(&evt)
                && sender.send(Message::Text(txt.into())).await.is_err()
            {
                break;
            }
        }
    });

    loop {
        let msg = tokio::select! {
            biased;
            _=&mut send_task=>return,
            _=changes.changed()=>{if !valid(){break}continue},
            msg=receiver.next()=>match msg{Some(Ok(m))=>m,_=>break}
        };
        match msg {
            Message::Text(txt) => {
                if let Ok(client_evt) = serde_json::from_str::<ClientEvent>(&txt) {
                    match client_evt {
                        ClientEvent::Ping => {}
                        ClientEvent::VoiceBargeIn => {
                            state.set_prism_state(PrismState::Listening, [0.25; 16], 0.2);
                        }
                        ClientEvent::SetPrismState { state: ps } => {
                            state.set_prism_state(ps, [0.18; 16], 0.15);
                        }
                        ClientEvent::VoiceTranscript {
                            text,
                            workspace_path,
                        } => {
                            let s = Arc::clone(&state);
                            tokio::spawn(async move {
                                let _ = s.handle_voice_command(&text, workspace_path).await;
                            });
                        }
                        ClientEvent::ApproveAction { id, approved } => {
                            state.push_log(
                                "approval",
                                "info",
                                format!(
                                    "Action {} {}",
                                    id,
                                    if approved { "approved" } else { "rejected" }
                                ),
                            );
                        }
                    }
                }
            }
            Message::Binary(pcm_bytes) => {
                // Zero-allocation DSP + 16-band spectrum extraction on incoming phone/desktop mic PCM16
                let metrics = state.voice.analyze_uplink_pcm16(&pcm_bytes);
                let ps = if metrics.speech_detected {
                    PrismState::Listening
                } else {
                    *state.prism_state.lock()
                };
                let _ = state.events.send(ServerEvent::Prism {
                    state: ps,
                    spectrum: metrics.spectrum,
                    rms: metrics.rms,
                });
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    send_task.abort();
}
