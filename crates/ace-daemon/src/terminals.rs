use crate::chats::{App, Error, bad, err, internal};
use crate::state::AppState;
use ace_agents::terminal::{
    SpawnTerminalSpec, TerminalCloseCb, TerminalOutputCb, TerminalUpdateCb, build_reauth_command,
    default_shell,
};
use ace_protocol::{AgentProviderKind, ServerEvent, TerminalKind};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use uuid::Uuid;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/terminals", get(list_terminals).post(create_terminal))
        .route("/api/terminals/run", post(run_bash))
        .route("/api/terminals/{id}", get(get_terminal))
        .route("/api/terminals/{id}/input", post(send_input))
        .route("/api/terminals/{id}/resize", post(resize_terminal))
        .route("/api/terminals/{id}/close", post(close_terminal))
        .route("/api/providers/reauth", post(reauth_provider))
}

#[derive(Deserialize)]
struct ListQuery {
    workspace_id: Option<i64>,
}

#[derive(Deserialize)]
struct CreateTerminalRequest {
    workspace_id: Option<i64>,
    workspace_path: Option<String>,
    title: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
}

#[derive(Deserialize)]
struct RunBashRequest {
    workspace_id: i64,
    script: String,
    cols: Option<u16>,
    rows: Option<u16>,
}

#[derive(Deserialize)]
struct InputRequest {
    data: String,
}

#[derive(Deserialize)]
struct ResizeRequest {
    cols: u16,
    rows: u16,
}

fn default_close_remove() -> bool {
    true
}

#[derive(Deserialize)]
struct CloseRequest {
    #[serde(default = "default_close_remove")]
    remove: bool,
}

#[derive(Deserialize)]
struct ReauthRequest {
    provider: AgentProviderKind,
    launcher: Option<String>,
    workspace_id: Option<i64>,
    cols: Option<u16>,
    rows: Option<u16>,
}

fn callbacks(state: &Arc<AppState>) -> (TerminalOutputCb, TerminalUpdateCb, TerminalCloseCb) {
    let s1 = Arc::clone(state);
    let on_output: TerminalOutputCb = Arc::new(move |id, seq, data| {
        let _ = s1
            .events
            .send(ServerEvent::TerminalOutput { id, seq, data });
    });

    let s2 = Arc::clone(state);
    let on_update: TerminalUpdateCb = Arc::new(move |session| {
        let _ = s2.events.send(ServerEvent::TerminalUpdated(session));
    });

    let s3 = Arc::clone(state);
    let on_close: TerminalCloseCb = Arc::new(move |id, exit_code, kind| {
        let _ = s3
            .events
            .send(ServerEvent::TerminalClosed { id, exit_code });
        if kind == TerminalKind::Reauth {
            let providers = ace_agents::providers::discover_providers_fast();
            *s3.providers.lock() = providers;
            let _ = s3.events.send(ServerEvent::ChatCatalogChanged);
        }
    });

    (on_output, on_update, on_close)
}

fn resolve_workspace(
    state: &AppState,
    workspace_id: Option<i64>,
    workspace_path: Option<&str>,
) -> Result<(Option<i64>, String, String), Error> {
    if let Some(id) = workspace_id {
        let ws = state
            .store
            .workspaces()
            .map_err(internal)?
            .into_iter()
            .find(|w| w.id == id)
            .ok_or_else(|| bad("Workspace not found"))?;
        return Ok((Some(ws.id), ws.path, ws.name));
    }
    if let Some(raw) = workspace_path.map(str::trim).filter(|s| !s.is_empty()) {
        let canonical = std::fs::canonicalize(raw)
            .ok()
            .filter(|p| p.is_dir())
            .ok_or_else(|| bad("Workspace folder not found"))?;
        let name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Terminal")
            .to_string();
        return Ok((None, canonical.display().to_string(), name));
    }
    let default_path = PathBuf::from(&state.default_workspace);
    let ws = state
        .store
        .workspaces()
        .map_err(internal)?
        .into_iter()
        .find(|w| w.path == state.default_workspace);
    let name = ws
        .as_ref()
        .map(|w| w.name.clone())
        .or_else(|| {
            default_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(String::from)
        })
        .unwrap_or_else(|| "Workspace".into());
    Ok((ws.map(|w| w.id), state.default_workspace.clone(), name))
}

async fn list_terminals(State(s): App, Query(q): Query<ListQuery>) -> Result<Json<Value>, Error> {
    Ok(Json(json!(s.terminals.list(q.workspace_id))))
}

async fn create_terminal(
    State(s): App,
    Json(req): Json<CreateTerminalRequest>,
) -> Result<(StatusCode, Json<Value>), Error> {
    spawn_shell(&s, req, default_shell())
}

async fn run_bash(
    State(s): App,
    Json(req): Json<RunBashRequest>,
) -> Result<(StatusCode, Json<Value>), Error> {
    if req.script.trim().is_empty() || req.script.contains('\0') {
        return Err(bad("Expected a non-empty Bash script without NUL bytes"));
    }
    if req.script.len() > 64 * 1024 {
        return Err(bad("Bash scripts are limited to 64 KiB"));
    }
    // Keep stdin available for prompts. Pass the entire block as one argument,
    // independent of the user's login shell and its interactive line editor.
    spawn_shell(
        &s,
        CreateTerminalRequest {
            workspace_id: Some(req.workspace_id),
            workspace_path: None,
            title: Some("Bash script".into()),
            cols: req.cols,
            rows: req.rows,
        },
        (
            "/bin/bash".into(),
            vec!["-c".into(), "--".into(), req.script],
        ),
    )
}

fn spawn_shell(
    s: &Arc<AppState>,
    req: CreateTerminalRequest,
    (program, args): (String, Vec<String>),
) -> Result<(StatusCode, Json<Value>), Error> {
    let (workspace_id, workspace_path, ws_name) =
        resolve_workspace(s, req.workspace_id, req.workspace_path.as_deref())?;
    let title = req
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && t.chars().count() <= 64)
        .unwrap_or(ws_name);

    let (on_out, on_upd, on_close) = callbacks(s);
    let session = s
        .terminals
        .spawn(
            SpawnTerminalSpec {
                title,
                workspace_id,
                workspace_path,
                kind: TerminalKind::Shell,
                provider: None,
                launcher: None,
                program,
                args,
                env: BTreeMap::new(),
                cols: req.cols.unwrap_or(80),
                rows: req.rows.unwrap_or(24),
            },
            on_out,
            on_upd,
            on_close,
        )
        .map_err(bad)?;

    Ok((StatusCode::CREATED, Json(json!(session))))
}

async fn get_terminal(State(s): App, Path(id): Path<Uuid>) -> Result<Json<Value>, Error> {
    let (session, buffer, seq) = s
        .terminals
        .snapshot(id)
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Terminal not found"))?;
    Ok(Json(json!({
        "session": session,
        "buffer": buffer,
        "seq": seq,
    })))
}

async fn send_input(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<InputRequest>,
) -> Result<StatusCode, Error> {
    s.terminals.write_input(id, &req.data).map_err(bad)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn resize_terminal(
    State(s): App,
    Path(id): Path<Uuid>,
    Json(req): Json<ResizeRequest>,
) -> Result<Json<Value>, Error> {
    let session = s.terminals.resize(id, req.cols, req.rows).map_err(bad)?;
    Ok(Json(json!(session)))
}

async fn close_terminal(
    State(s): App,
    Path(id): Path<Uuid>,
    req: Option<Json<CloseRequest>>,
) -> Result<Json<Value>, Error> {
    let remove = req.map(|Json(r)| r.remove).unwrap_or(true);
    let session = s
        .terminals
        .close(id, remove)
        .map_err(bad)?
        .ok_or_else(|| err(StatusCode::NOT_FOUND, "Terminal not found"))?;
    if remove {
        let _ = s.events.send(ServerEvent::TerminalRemoved { id });
    }
    Ok(Json(json!(session)))
}

async fn reauth_provider(
    State(s): App,
    Json(req): Json<ReauthRequest>,
) -> Result<(StatusCode, Json<Value>), Error> {
    let launcher = match req.launcher.as_deref() {
        Some(id) => {
            let guard = s.launchers.lock();
            let l = guard
                .get(id)
                .filter(|l| l.provider == req.provider)
                .cloned()
                .ok_or_else(|| bad("Unknown provider launcher"))?;
            Some(l)
        }
        None => None,
    };

    let (program, args, env) =
        build_reauth_command(&req.provider, launcher.as_ref()).map_err(bad)?;
    let (workspace_id, workspace_path, _) = resolve_workspace(&s, req.workspace_id, None)?;

    let label = launcher
        .as_ref()
        .map(|l| l.label.clone())
        .or_else(|| {
            s.providers
                .lock()
                .iter()
                .find(|p| p.kind == req.provider)
                .map(|p| p.display_name.clone())
        })
        .unwrap_or_else(|| req.provider.to_string());

    let (on_out, on_upd, on_close) = callbacks(&s);
    let session = s
        .terminals
        .spawn(
            SpawnTerminalSpec {
                title: format!("Re-auth · {label}"),
                workspace_id,
                workspace_path,
                kind: TerminalKind::Reauth,
                provider: Some(req.provider),
                launcher: req.launcher,
                program,
                args,
                env,
                cols: req.cols.unwrap_or(80),
                rows: req.rows.unwrap_or(24),
            },
            on_out,
            on_upd,
            on_close,
        )
        .map_err(bad)?;

    Ok((StatusCode::CREATED, Json(json!(session))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_request_defaults_to_remove_true_and_honors_explicit_false() {
        let empty: CloseRequest = serde_json::from_str("{}").unwrap();
        assert!(empty.remove);
        let remove_true: CloseRequest = serde_json::from_str(r#"{"remove":true}"#).unwrap();
        assert!(remove_true.remove);
        let remove_false: CloseRequest = serde_json::from_str(r#"{"remove":false}"#).unwrap();
        assert!(!remove_false.remove);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn close_terminal_defaults_to_remove_and_broadcasts_terminal_removed() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let dir = std::env::temp_dir().join(format!("ace-term-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("ace.db");
        let state = AppState::initialize(&db, 0, dir.display().to_string(), None).unwrap();
        let app = routes().with_state(Arc::clone(&state));
        let mut events = state.events.subscribe();

        // Spawn a running shell terminal.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/terminals")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Shell 1"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let created: Value = serde_json::from_slice(&body).unwrap();
        let id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
        assert_eq!(state.terminals.list(None).len(), 1);

        // Close with empty JSON object (matching legacy clients): must remove and emit TerminalRemoved.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/terminals/{id}/close"))
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(state.terminals.list(None).is_empty());

        let mut saw_removed = false;
        while let Ok(evt) = events.try_recv() {
            if matches!(evt, ServerEvent::TerminalRemoved { id: rid } if rid == id) {
                saw_removed = true;
            }
        }
        assert!(
            saw_removed,
            "close_terminal must emit ServerEvent::TerminalRemoved"
        );

        // Closing again returns 404.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/terminals/{id}/close"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"remove":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        // Explicit remove:false retains the session and does not emit TerminalRemoved.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/terminals")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Shell 2"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let created2: Value = serde_json::from_slice(&body).unwrap();
        let id2 = Uuid::parse_str(created2["id"].as_str().unwrap()).unwrap();
        while events.try_recv().is_ok() {}

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/terminals/{id2}/close"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"remove":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(state.terminals.list(None).len(), 1);
        while let Ok(evt) = events.try_recv() {
            assert!(!matches!(evt, ServerEvent::TerminalRemoved { id: rid } if rid == id2));
        }

        // Subsequent default close (no body) removes the retained terminal and emits TerminalRemoved.
        let res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/terminals/{id2}/close"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(state.terminals.list(None).is_empty());
        let mut saw_removed2 = false;
        while let Ok(evt) = events.try_recv() {
            if matches!(evt, ServerEvent::TerminalRemoved { id: rid } if rid == id2) {
                saw_removed2 = true;
            }
        }
        assert!(saw_removed2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
