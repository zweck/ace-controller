use super::{App, Error, err};
use crate::{pairing::Access, state::AppState};
use ace_agents::chat::permissions::Request;
use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/chats/permissions", get(list))
        .route("/api/chats/permission-contexts", get(pending_contexts))
        .route("/api/chats/permissions/{id}", post(decide))
}

// Reconstruct the same non-sensitive indicators as ChatPermissionsChanged
// after reconnect. Request details and decisions still require pairing.
async fn pending_contexts(State(state): App) -> Json<Vec<Uuid>> {
    Json(
        state
            .permissions
            .list()
            .iter()
            .filter_map(|r| r.source.chat_id())
            .collect(),
    )
}

// Localhost is trusted by the ordinary CLI, including agent subprocesses.
// Do not expose the review queue or accept decisions on that basis.
fn paired(state: &AppState, access: &Access) -> Result<(), Error> {
    if !access
        .0
        .as_ref()
        .is_some_and(|key| state.store.device_valid(key))
    {
        return Err(err(
            StatusCode::FORBIDDEN,
            "Review permissions on a paired device",
        ));
    }
    Ok(())
}

fn fingerprint(r: &Request) -> String {
    ace_core::auth::hash_token(
        &serde_json::json!([
            r.source.chat_id(),
            r.workspace,
            r.action,
            r.target,
            r.tool_digest
        ])
        .to_string(),
    )
}

#[derive(serde::Serialize)]
struct Item {
    #[serde(flatten)]
    request: Request,
    recommendation: Option<(&'static str, usize)>,
}

async fn list(
    State(state): App,
    Extension(access): Extension<Access>,
) -> Result<Json<Vec<Item>>, Error> {
    paired(&state, &access)?;
    Ok(Json(
        state
            .permissions
            .list()
            .into_iter()
            .map(|request| {
                let recommendation = request
                    .source
                    .chat_id()
                    .and_then(|chat| {
                        state
                            .store
                            .acp_preference(chat, &fingerprint(&request))
                            .ok()
                            .flatten()
                    })
                    .map(|(allow, times)| (if allow { "allow_once" } else { "deny" }, times));
                Item {
                    request,
                    recommendation,
                }
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    AllowOnce,
    Deny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    decision: Decision,
}

async fn decide(
    State(state): App,
    Extension(access): Extension<Access>,
    Path(id): Path<Uuid>,
    Json(answer): Json<Answer>,
) -> Result<StatusCode, Error> {
    paired(&state, &access)?;
    let allow = matches!(answer.decision, Decision::AllowOnce);
    let Some(request) = state.permissions.decide(id, allow) else {
        return Err(err(
            StatusCode::CONFLICT,
            "This request is no longer pending",
        ));
    };
    if let Some(chat) = request.source.chat_id() {
        // Learning is best effort. A delivery must never be retried on a storage error.
        let _ = state
            .store
            .remember_acp_choice(chat, &fingerprint(&request), allow);
    }
    Ok(StatusCode::NO_CONTENT)
}
